'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const crypto = require('node:crypto');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { Cdp, until } = require('../native-smoke.cjs');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

function confinedPath(directory, candidate) {
  assert(path.isAbsolute(candidate), 'Download path must be absolute');
  const relative = path.relative(path.resolve(directory), path.resolve(candidate));
  assert(relative && !relative.startsWith('..' + path.sep) && relative !== '..' && !path.isAbsolute(relative), 'Download path escaped the owned QA folder');
  return path.resolve(candidate);
}
function hashFile(filename) { return crypto.createHash('sha256').update(fs.readFileSync(filename)).digest('hex'); }
async function reservePorts() {
  for (let attempt = 0; attempt < 40; attempt++) {
    const base = 20000 + Math.floor(Math.random() * 30000), servers = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer(); servers.push(server);
        await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); });
      }
      return [base, base + 1];
    } catch { /* Retry a free pair; never attach to an existing endpoint. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(() => resolve())))); }
  }
  throw new Error('No free loopback CDP port pair');
}
async function targets(ports) {
  const lists = await Promise.all(ports.map(async port => {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(700) });
      const data = await response.json();
      return Array.isArray(data) ? data.filter(item => item.type === 'page' && item.webSocketDebuggerUrl) : [];
    } catch { return []; }
  }));
  return [...new Map(lists.flat().map(item => [item.webSocketDebuggerUrl, item])).values()];
}

async function runAdvanced(args, createFixture) {
  assert(process.platform === 'win32', 'Native advanced QA requires Windows');
  assert(Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function', 'Node 22+ fetch/WebSocket required');
  let project = process.cwd(), app, timeout = 20000;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--project' && args[i + 1]) project = path.resolve(args[++i]);
    else if (args[i] === '--app' && args[i + 1]) app = path.resolve(args[++i]);
    else if (args[i] === '--timeout-ms' && args[i + 1]) timeout = Number(args[++i]);
    else throw new Error(`Unknown/incomplete --run argument: ${args[i]}`);
  }
  app ||= path.join(project, 'target', 'debug', 'naru-browser.exe');
  assert(path.basename(path.dirname(app)).toLowerCase() === 'debug', 'A debug executable is required');
  assert(fs.statSync(app).isFile(), `Missing executable: ${app}`);
  assert(timeout >= 5000 && timeout <= 45000, 'timeout-ms must be 5000..45000');
  const id = `${new Date().toISOString().replace(/[:.]/g, '-')}-${process.pid}`;
  const artifacts = path.join(project, 'artifacts', `advanced-smoke-${id}`);
  const profile = path.join(project, 'artifacts', `qa-advanced-profile-${id}`);
  fs.mkdirSync(artifacts, { recursive: true }); fs.mkdirSync(profile);
  const downloads = path.join(profile, 'downloads'); fs.mkdirSync(downloads);
  const canary = path.join(downloads, 'naru-qa-small.txt'), canaryBytes = Buffer.from('Existing QA file: must not be overwritten.\n');
  fs.writeFileSync(canary, canaryBytes, { flag: 'wx' });
  const report = { started: new Date().toISOString(), project, app, profile, checks: [], passed: false,
    coverage: { authentication: 'not performed; login/status UI only', modelResponse: 'not performed; no account or model call', nativeOsKeys: 'separate manual QA' } };
  const log = message => { console.log(message); fs.appendFileSync(path.join(artifacts, 'runner.log'), `${new Date().toISOString()} ${message}\n`); };
  const fixture = createFixture({ onEvent: event => fs.appendFileSync(path.join(artifacts, 'transfers.jsonl'), JSON.stringify(event) + '\n') });
  const sockets = new Set();
  let child, shell, ports, interrupted = false;
  const deadline = Date.now() + 120000;
  const interrupt = () => { interrupted = true; };
  process.once('SIGINT', interrupt); process.once('SIGTERM', interrupt);
  const check = () => { if (interrupted || Date.now() > deadline || (child && (child.exited || child.exitCode !== null))) throw Object.assign(new Error('QA interrupted, time budget exceeded, or owned app exited'), { fatal: true }); };
  const wait = (name, predicate) => until(name, async () => { check(); return predicate(); }, Math.min(timeout, Math.max(1, deadline - Date.now())));
  async function step(name, action) {
    log(`START ${name}`); const started = Date.now();
    try { check(); const detail = await action(); report.checks.push({ name, passed: true, durationMs: Date.now() - started, detail }); log(`PASS ${name}`); }
    catch (error) { report.checks.push({ name, passed: false, error: error.stack }); throw error; }
  }
  async function attach(target) { const socket = await Cdp.connect(target, ports); sockets.add(socket); return socket; }
  async function page(url) {
    return wait(`content page ${url}`, async () => {
      const target = (await targets(ports)).find(item => item.url === url);
      if (!target) return false;
      const socket = await attach(target);
      if (await socket.evaluate(`location.href === ${JSON.stringify(url)} && document.readyState === 'complete'`)) return socket;
      socket.close(); sockets.delete(socket); return false;
    });
  }
  async function panel(name) {
    const panelVisible = `!document.getElementById(${JSON.stringify(name + '-panel')}).hidden`;
    const settingsVisible = name === 'ai' ? '' : ` && !document.getElementById('settings-rail').hidden && document.getElementById(${JSON.stringify('settings-' + name)}).getAttribute('aria-current')==='page'`;
    const visible = () => shell.evaluate(panelVisible + settingsVisible);
    if (!(await visible())) await shell.click('#feature-' + name);
    await wait(`panel ${name}`, visible);
  }
  async function navigate(url) {
    await shell.closeSettings();
    await shell.address(url);
    const socket = await page(url);
    // DOM complete can precede WebView2's native navigation-completed event.
    // Match the app's own readiness before clicking a user-triggered extractor.
    await wait('native navigation completed and shell URL synchronized', () => shell.evaluate(`document.getElementById('address').value === ${JSON.stringify(url)} && document.querySelector('.toolbar').getAttribute('data-loading') === 'false'`));
    return socket;
  }
  const contextVisible = () => shell.evaluate(`!document.getElementById('ai-context').hidden`);
  // 0.7 keeps running transfers in #download-list and every saved record,
  // including finished ones, in #downloads-history-list. Read both.
  async function downloadRows() {
    return shell.evaluate(`(() => {
      const text = (e, s) => e.querySelector(s)?.textContent ?? '';
      const active = [...document.querySelectorAll('#download-list .download-item')].map(e => ({
        id: Number(e.dataset.id), filename: text(e, 'h3'), state: text(e, '.download-state'),
        path: text(e, '.selectable-url'), url: e.querySelector('.selectable-url')?.title ?? '',
        received: Number(e.querySelector('progress')?.getAttribute('value') ?? 0), error: text(e, '.feature-error'), source: 'active' }));
      const saved = [...document.querySelectorAll('#downloads-history-list .download-item')].map(e => {
        const urls = e.querySelectorAll('.selectable-url');
        return { id: Number(e.dataset.id), filename: text(e, '.download-history-checkbox span'), state: text(e, '.download-state'),
          path: urls[0]?.textContent ?? '', url: urls[1]?.textContent ?? '', received: null, error: text(e, '.feature-error'), source: 'history' };
      });
      return active.concat(saved);
    })()`);
  }
  async function nextDownload(content, selector, url, expected) {
    const before = new Set((await downloadRows()).map(item => item.id));
    await shell.closeSettings();
    await content.click(selector);
    await panel('downloads');
    const states = [].concat(expected);
    return wait(`download ${states.join('/')}: ${url}`, async () => (await downloadRows()).find(item => !before.has(item.id) && item.url === url && states.includes(item.state)));
  }
  function ownedFile(row) {
    const filename = confinedPath(downloads, row.path);
    if (fs.existsSync(filename)) confinedPath(fs.realpathSync(downloads), fs.realpathSync(filename));
    return filename;
  }
  async function stop() {
    for (const socket of sockets) socket.close(); sockets.clear();
    if (!child || child.exitCode !== null || child.exited) return;
    if (report.remainingOwnedPid) throw new Error(`Owned app ${report.remainingOwnedPid} remains for manual closure`);
    const closer = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `$p=Get-Process -Id ${child.pid} -ErrorAction SilentlyContinue; if($p){$null=$p.CloseMainWindow()}`], { windowsHide: true, stdio: 'ignore' });
    try { await Promise.race([once(closer, 'exit'), delay(4000).then(() => { closer.unref(); if (closer.exitCode === null) report.remainingCloseHelperPid = closer.pid; })]); }
    catch (error) { report.closeHelperError = error.message; }
    await Promise.race([child.exited ? Promise.resolve() : once(child, 'exit'), delay(8000)]);
    if (!child.exited && child.exitCode === null) { report.remainingOwnedPid = child.pid; child.unref(); throw new Error(`Graceful close failed; app pid=${child.pid} preserved. No forced termination used.`); }
  }
  try {
    const origin = await fixture.listen(0); report.fixtureOrigin = origin;
    await step('debug app / unique profile / real shell UI', async () => {
      ports = await reservePorts();
      const stdout = fs.openSync(path.join(artifacts, 'app.stdout.log'), 'w'), stderr = fs.openSync(path.join(artifacts, 'app.stderr.log'), 'w');
      try { child = spawn(app, ['--profile', profile], { cwd: project, windowsHide: true, env: { ...process.env, NARU_TEST_CDP_PORT: String(ports[0]) }, stdio: ['ignore', stdout, stderr] }); }
      finally { fs.closeSync(stdout); fs.closeSync(stderr); }
      report.pid = child.pid; report.ports = ports;
      child.once('exit', code => { child.exited = true; report.exitCode = code; });
      child.once('error', error => { child.exited = true; report.spawnError = error.message; });
      shell = await wait('shell with enabled feature UI', async () => {
        for (const target of await targets(ports)) {
          const candidate = await attach(target);
          if (await candidate.evaluate(`!!document.getElementById('feature-ai') && !document.getElementById('feature-ai').disabled`)) return candidate;
          candidate.close(); sockets.delete(candidate);
        }
        return false;
      });
    });
    const contextUrl = `${origin}/context-page.html`;
    await step('AI login/status UI only; no authentication claimed', async () => {
      await shell.openSettings('models');
      await wait('provider status resolved', () => shell.evaluate(`!document.getElementById('ai-openai-status').textContent.includes('확인 전') && !document.getElementById('ai-claude-status').textContent.includes('확인 전')`));
      const status = await shell.evaluate(`({openai:document.getElementById('ai-openai-status').textContent,claude:document.getElementById('ai-claude-status').textContent,sendDisabled:document.getElementById('ai-send').disabled,apiPasswordFields:document.querySelectorAll('#ai-panel input[type=password], #settings-ai input[type=password]').length,loginVisible:document.getElementById('ai-connect').getClientRects().length>0})`);
      assert(status.sendDisabled); assert.equal(status.apiPasswordFields, 0); assert(status.loginVisible, 'Fresh QA profile must expose subscription login rather than claim connection');
      await shell.closeSettings();
      return status;
    });
    await step('explicit page read excludes hidden/form/editable content', async () => {
      const content = await navigate(contextUrl); assert.equal(await content.evaluate('typeof window.ipc'), 'undefined');
      await panel('ai');
      assert.equal(await contextVisible(), false, 'Context must not collect automatically');
      await shell.click('#ai-add-toggle');
      await shell.click('#ai-read-page'); await wait('context available after explicit read', contextVisible);
      const text = await shell.evaluate(`document.getElementById('ai-context-text').textContent`);
      assert(text.includes('CONTEXT_VISIBLE_HEADING') && text.includes('CONTEXT_VISIBLE_BODY'));
      const leakedMarkers = text.match(/CONTEXT_SECRET_[A-Z_]+/g) || [];
      assert.deepEqual(leakedMarkers, [], 'Excluded fixture markers leaked into the visible-page extract');
      assert([...text].length <= 24000);
      assert.equal(await shell.evaluate(`document.getElementById('ai-context-url').textContent`), contextUrl);
    });
    await step('tab navigation invalidates the previous page attachment', async () => {
      await shell.click('#new-tab'); await navigate(`${origin}/page-b.html`);
      await wait('stale context removed after active-tab change', async () => !(await contextVisible()));
      await shell.click('#tabs .tab-row.is-active .tab-close'); await page(contextUrl);
      assert.equal(await contextVisible(), false);
    });
    await step('extension inspect and explicit install', async () => {
      await panel('extensions');
      await shell.fill('#extension-path', path.join(project, 'tests', 'fixtures', 'extension-demo'));
      await shell.click('#extension-inspect');
      await wait('manifest permission preview', () => shell.evaluate(`!document.getElementById('extension-preview').hidden && document.getElementById('extension-preview-name').textContent === 'Naru Extension Demo' && !document.getElementById('extension-install').disabled`));
      assert((await shell.evaluate(`document.getElementById('extension-preview-permissions').textContent`)).includes('storage'));
      assert.equal(await shell.evaluate(`document.querySelectorAll('.extension-item').length`), 0);
      await shell.click('#extension-install'); await wait('extension installed and enabled', () => shell.evaluate(`document.querySelectorAll('.extension-item').length===1 && document.querySelector('.extension-item input[type=checkbox]').checked`));
    });
    await step('real extension content script and popup background storage', async () => {
      const content = await navigate(`${contextUrl}?extension=enabled`);
      await wait('content script marker', () => content.evaluate(`document.getElementById('naru-extension-demo-marker')?.dataset.storageReady === 'true'`));
      await panel('extensions');
      const tabsBeforePopup = await shell.evaluate(`document.querySelectorAll('#tabs .tab-row').length`);
      await shell.click('.extension-item .item-actions > button.small-button');
      // Extension actions use a separate unprivileged native window. They never
      // enter ordinary tab/session state or the trusted shell address field.
      const popupUrl = await wait('chrome-extension popup URL', async () => {
        const target = (await targets(ports)).find(item => /^chrome-extension:\/\/[a-p]{32}\/popup\.html$/.test(item.url));
        return target && target.url;
      });
      const popup = await page(popupUrl); await wait('popup real storage API', () => popup.evaluate(`document.getElementById('storage')?.dataset.ready === 'true'`));
      assert.equal(await popup.evaluate('typeof window.ipc'), 'undefined');
      assert.equal(await shell.evaluate(`document.querySelectorAll('#tabs .tab-row').length`), tabsBeforePopup);
      // WebView2 can destroy the target before returning the script result.
      await popup.evaluate('window.close()').catch(() => {});
      await wait('extension popup closed without closing browser', async () => !(await targets(ports)).some(item => item.url === popupUrl));
      assert.equal(await shell.evaluate(`document.querySelectorAll('#tabs .tab-row').length`), tabsBeforePopup);
      return { popupUrl };
    });
    await step('extension disable / enable / remove affect fresh documents', async () => {
      await shell.click('.extension-item input[type=checkbox]'); await wait('extension disabled', () => shell.evaluate(`!document.querySelector('.extension-item input[type=checkbox]').checked`));
      const disabledPage = await navigate(`${contextUrl}?extension=disabled`); await delay(800);
      assert.equal(await disabledPage.evaluate(`!!document.getElementById('naru-extension-demo-marker')`), false);
      await panel('extensions');
      assert(await shell.evaluate(`document.querySelector('.extension-item .small-button').disabled`));
      await shell.click('.extension-item input[type=checkbox]'); await wait('extension re-enabled', () => shell.evaluate(`document.querySelector('.extension-item input[type=checkbox]').checked`));
      const enabledPage = await navigate(`${contextUrl}?extension=reenabled`); await wait('re-enabled content marker', () => enabledPage.evaluate(`!!document.getElementById('naru-extension-demo-marker')`));
      await panel('extensions');
      await shell.click('.extension-item .item-actions > button.text-button'); await wait('extension removed', () => shell.evaluate(`document.querySelectorAll('.extension-item').length===0`));
      const removedPage = await navigate(`${contextUrl}?extension=removed`); await delay(800);
      assert.equal(await removedPage.evaluate(`!!document.getElementById('naru-extension-demo-marker')`), false);
    });
    const downloadUrl = `${origin}/download-index.html`;
    await step('real completed downloads match SHA-256 and preserve duplicate files', async () => {
      const content = await navigate(downloadUrl);
      const saved = [];
      for (let i = 0; i < 2; i++) {
        const row = await nextDownload(content, '#download-success', `${origin}/download-small.txt`, '완료');
        const filename = ownedFile(row); assert.equal(hashFile(filename), fixture.metadata.small.sha256); saved.push(filename);
        assert.deepEqual(fs.readFileSync(canary), canaryBytes);
      }
      assert.notEqual(saved[0], saved[1]); assert(!saved.includes(canary));
      return { saved, sha256: fixture.metadata.small.sha256, canaryPreserved: true };
    });
    await step('real slow transfer cancelled via app download UI', async () => {
      const content = await page(downloadUrl);
      const row = await nextDownload(content, '#download-slow', `${origin}/download-slow.txt`, '다운로드 중');
      await wait('slow download has received actual bytes', async () => (await downloadRows()).find(item => item.id === row.id && item.received > 0));
      await shell.click(`[data-action="download-cancel"][data-id="${row.id}"]`);
      const cancelled = await wait('native cancellation status', async () => (await downloadRows()).find(item => item.id === row.id && item.state === '취소됨'));
      await wait('server observes cancelled connection', () => [...fixture.transfers.values()].some(item => item.kind === 'slow' && item.state === 'client-disconnected'));
      const filename = ownedFile(cancelled); const partialBytes = fs.existsSync(filename) ? fs.statSync(filename).size : 0;
      assert(partialBytes < fixture.metadata.slow.declaredBytes); return { id: row.id, partialBytes, partialRetained: fs.existsSync(filename) };
    });
    await step('interrupted response is failure rather than completion or cancellation', async () => {
      const content = await page(downloadUrl);
      // WebView2 retries a dropped response by itself and re-announces each
      // retry; 0.7 keeps them on one operation. The fixture aborts every
      // attempt, so the row settles as interrupted, resumable or not.
      const interruptedStates = ['중단', '중단 · 재개 가능'];
      const first = await nextDownload(content, '#download-abort', `${origin}/download-abort.txt`, interruptedStates);
      assert([...fixture.transfers.values()].some(item => item.kind === 'abort' && item.state === 'server-aborted'));
      const aborts = () => [...fixture.transfers.values()].filter(item => item.kind === 'abort').length;
      let seen = aborts(), quietSince = Date.now();
      const failed = await wait('interrupted download settles after automatic retries', async () => {
        if (aborts() !== seen) { seen = aborts(); quietSince = Date.now(); return null; }
        if (Date.now() - quietSince < 3000) return null;
        return (await downloadRows()).find(item => item.id === first.id && interruptedStates.includes(item.state) && item.error);
      });
      const rows = (await downloadRows()).filter(item => item.url === `${origin}/download-abort.txt`);
      assert(rows.every(item => item.id === first.id), 'Automatic retries must stay on one download operation');
      assert(!rows.some(item => ['완료', '취소됨', '다운로드 중'].includes(item.state)), 'An interrupted response must not look completed, cancelled or running');
      assert(failed.error, 'Native interruption reason must be visible');
      const filename = ownedFile(failed); const partialBytes = fs.existsSync(filename) ? fs.statSync(filename).size : 0;
      assert(partialBytes < fixture.metadata.abort.declaredBytes); return { id: failed.id, state: failed.state, reason: failed.error, partialBytes, attempts: seen };
    });
    assert.deepEqual(fs.readFileSync(canary), canaryBytes);
    report.passed = true;
  } catch (error) {
    report.error = error.stack; report.passed = false; process.exitCode = 1; log(`FAIL ${error.message}`);
    if (shell) {
      try {
        report.failureUi = await shell.evaluate(`({address:document.getElementById('address')?.value,notice:document.getElementById('notice')?.textContent,aiError:document.getElementById('ai-error')?.textContent,extensionError:document.getElementById('extension-error')?.textContent,extensionHint:document.getElementById('extension-preview-hint')?.textContent,downloadStates:[...document.querySelectorAll('.download-state')].map(e=>e.textContent)})`);
        const shot = await shell.send('Page.captureScreenshot', { format: 'png' });
        fs.writeFileSync(path.join(artifacts, 'failure-shell.png'), Buffer.from(shot.data, 'base64'));
      } catch (captureError) { report.captureError = captureError.message; }
    }
  }
  finally {
    try { await stop(); } catch (error) { report.cleanupError = error.stack; report.passed = false; process.exitCode = 1; }
    try { await fixture.close(); } catch (error) { report.fixtureCleanupError = error.stack; report.passed = false; process.exitCode = 1; }
    report.transfers = [...fixture.transfers.values()]; report.finished = new Date().toISOString();
    fs.writeFileSync(path.join(artifacts, 'report.json'), JSON.stringify(report, null, 2) + '\n');
    log(`RESULT ${report.passed ? 'PASS' : 'FAIL'} ${path.join(artifacts, 'report.json')}`);
    log(`Owned QA profile preserved: ${profile}`);
    process.removeListener('SIGINT', interrupt); process.removeListener('SIGTERM', interrupt);
  }
}
module.exports = { runAdvanced, confinedPath, hashFile };
