'use strict';
// Windows debug-build E2E runner. No dependencies, native IPC calls, global browser
// shutdown, security flags, existing profiles, or OS keyboard automation.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const project = path.resolve(__dirname, '..');
const fixtures = path.resolve(__dirname, 'fixtures');
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

async function until(label, predicate, timeout = 30000) {
  const deadline = Date.now() + timeout;
  let lastError;
  while (Date.now() < deadline) {
    try { const result = await predicate(); if (result) return result; } catch (error) { if (error.fatal) throw error; lastError = error; }
    await delay(120);
  }
  throw new Error(`${label}: timeout after ${timeout}ms${lastError ? `; ${lastError.message}` : ''}`);
}

function fixtureServer() {
  return http.createServer((request, response) => {
    try {
      if (!['GET', 'HEAD'].includes(request.method)) { response.writeHead(405).end(); return; }
      const pathname = decodeURIComponent(new URL(request.url, 'http://127.0.0.1').pathname);
      // The QA server intentionally serves only these two known fixture files.
      const filename = pathname === '/' || pathname === '/index.html' ? 'index.html' : pathname === '/page-b.html' ? 'page-b.html' : null;
      if (!filename) { response.writeHead(404).end('Fixture not found'); return; }
      const body = fs.readFileSync(path.join(fixtures, filename));
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff' });
      response.end(request.method === 'HEAD' ? undefined : body);
    } catch { response.writeHead(400).end('Invalid request'); }
  });
}

async function freeDebugPorts() {
  // Reserve and release two adjacent ports before the app starts. Never attach to
  // a pre-existing CDP endpoint; only loopback endpoints of our new app are used.
  for (let attempt = 0; attempt < 50; attempt++) {
    const base = 20000 + Math.floor(Math.random() * 30000);
    const servers = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer();
        servers.push(server);
        await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); });
      }
      return [base, base + 1];
    } catch { /* Try an unused pair. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(() => resolve())))); }
  }
  throw new Error('Could not reserve two unused loopback CDP ports');
}

class Cdp {
  constructor(socket, target) {
    this.socket = socket; this.target = target; this.serial = 0; this.pending = new Map(); this.logEntries = [];
    socket.addEventListener('message', event => {
      const message = JSON.parse(String(event.data));
      if (message.method === 'Log.entryAdded') {
        this.logEntries.push({ level: message.params.entry.level, text: message.params.entry.text });
        if (this.logEntries.length > 128) this.logEntries.shift();
      }
      if (!message.id) return;
      const pending = this.pending.get(message.id);
      if (!pending) return;
      this.pending.delete(message.id); clearTimeout(pending.timer);
      if (message.error) pending.reject(new Error(JSON.stringify(message.error))); else pending.resolve(message.result || {});
    });
    socket.addEventListener('close', () => {
      for (const item of this.pending.values()) { clearTimeout(item.timer); item.reject(new Error('CDP connection closed')); }
      this.pending.clear();
    });
  }
  static async connect(target, ports) {
    const url = new URL(target.webSocketDebuggerUrl);
    assert(['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname) && ports.includes(Number(url.port)), 'Unexpected remote CDP endpoint');
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => { socket.close(); reject(new Error('CDP WebSocket open timeout')); }, 5000);
      socket.addEventListener('open', () => { clearTimeout(timer); resolve(); }, { once: true });
      socket.addEventListener('error', () => { clearTimeout(timer); reject(new Error('CDP WebSocket open failed')); }, { once: true });
    });
    return new Cdp(socket, target);
  }
  send(method, params = {}) {
    const id = ++this.serial;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(new Error(`CDP ${method} timeout`)); }, 5000);
      this.pending.set(id, { resolve, reject, timer });
      try { this.socket.send(JSON.stringify({ id, method, params })); }
      catch (error) { clearTimeout(timer); this.pending.delete(id); reject(error); }
    });
  }
  async evaluate(expression) {
    const result = await this.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.text || 'Page evaluation failed');
    return result.result && result.result.value;
  }
  async click(selector) {
    const point = await until(`clickable ${selector}`, () => this.evaluate(`(() => { const e=document.querySelector(${JSON.stringify(selector)}); if(!e || e.disabled) return null; e.scrollIntoView({block:'nearest'}); const r=e.getBoundingClientRect(); return r.width && r.height ? {x:r.x+r.width/2,y:r.y+r.height/2} : null; })()`), 5000);
    assert(point, `Clickable element missing/disabled: ${selector}`);
    await this.send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...point });
    await this.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...point, button: 'left', clickCount: 1 });
    await this.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...point, button: 'left', clickCount: 1 });
  }
  async address(url) {
    assert(await this.evaluate(`(() => { const e=document.getElementById('address'); if(!e || e.disabled || !e.getClientRects().length) return false; e.focus(); if(document.activeElement!==e) return false; e.select(); return true; })()`), 'Visible, focused address input unavailable');
    await this.send('Input.insertText', { text: url });
    await this.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r', unmodifiedText: '\r' });
    await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
  }
  async fill(selector, text) {
    assert(await this.evaluate(`(() => { const e=document.querySelector(${JSON.stringify(selector)}); if(!e || e.disabled) return false; e.focus(); e.select(); return true; })()`), `Input unavailable: ${selector}`);
    await this.send('Input.insertText', { text });
  }
  async openSettings(section) {
    assert(['models', 'projects', 'conversations', 'extensions', 'downloads', 'history'].includes(section));
    if (await this.evaluate('document.getElementById("settings-rail").hidden')) {
      await this.click('#profile-toggle');
      await this.click('#profile-settings');
      await until('Settings rail visible', () => this.evaluate('!document.getElementById("settings-rail").hidden'));
    }
    await this.click('#settings-' + section);
    await until('Settings category selected', () => this.evaluate('document.getElementById('
      + JSON.stringify('settings-' + section) + ').getAttribute("aria-current")==="page"'));
  }
  async closeSettings() {
    if (!(await this.evaluate('document.getElementById("settings-rail").hidden'))) {
      await this.click('#back');
      await until('Returned from settings', () => this.evaluate('document.getElementById("settings-rail").hidden'));
    }
  }
  close() { this.socket.close(); }
}

async function listTargets(ports) {
  const results = await Promise.all(ports.map(async port => {
    try {
      const response = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(1000) });
      if (!response.ok) return [];
      const targets = await response.json();
      return Array.isArray(targets) ? targets.filter(t => t.type === 'page' && t.webSocketDebuggerUrl) : [];
    } catch { return []; }
  }));
  return [...new Map(results.flat().map(target => [target.webSocketDebuggerUrl, target])).values()];
}

async function main() {
  if (process.platform !== 'win32') throw new Error('This runner is for the Windows Naru debug app');
  if (Number(process.versions.node.split('.')[0]) < 22 || typeof WebSocket !== 'function') throw new Error('Node.js 22+ with built-in fetch/WebSocket is required');
  const args = process.argv.slice(2);
  let app = path.join(project, 'target', 'debug', 'naru-browser.exe');
  let timeout = 30000;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--app' && args[i + 1]) app = path.resolve(args[++i]);
    else if (args[i] === '--timeout-ms' && args[i + 1]) timeout = Number(args[++i]);
    else throw new Error(`Unknown/incomplete argument: ${args[i]}`);
  }
  assert(Number.isFinite(timeout) && timeout >= 5000 && timeout <= 120000, 'timeout-ms must be 5000..120000');
  assert(fs.statSync(app).isFile(), `Missing debug executable: ${app}`);
  assert(path.basename(path.dirname(app)).toLowerCase() === 'debug', 'Only a debug/ executable is accepted; CDP must be absent from release');
  const id = `${new Date().toISOString().replace(/[:.]/g, '-')}-${process.pid}`;
  const artifacts = path.join(project, 'artifacts', `native-smoke-${id}`);
  const profile = path.join(project, 'artifacts', `qa-profile-${id}`);
  fs.mkdirSync(artifacts, { recursive: true });
  // mkdir without recursive/force ensures an existing profile is never reused.
  fs.mkdirSync(profile);
  const report = { started: new Date().toISOString(), app, profile, artifacts, checks: [], passed: false, limitations: ['Native OS accelerators, download dialogs and the absence of an external-protocol OS dialog require separate manual observation.'] };
  const server = fixtureServer();
  let child, ports, shell;
  let cancelled = false;
  const interrupt = () => { cancelled = true; log('Interrupt requested; closing only the owned app and fixture server'); };
  const connections = new Set();
  const log = message => { const line = `${new Date().toISOString()} ${message}`; console.log(line); fs.appendFileSync(path.join(artifacts, 'runner.log'), line + '\n'); };
  process.once('SIGINT', interrupt);
  process.once('SIGTERM', interrupt);
  async function step(name, action) {
    log(`START ${name}`);
    const started = Date.now();
    try { checkCancelled(); const detail = await action(); checkCancelled(); report.checks.push({ name, passed: true, durationMs: Date.now() - started, detail }); log(`PASS ${name}`); }
    catch (error) { report.checks.push({ name, passed: false, durationMs: Date.now() - started, error: error.stack }); log(`FAIL ${name}: ${error.message}`); throw error; }
  }
  function checkCancelled() { if (cancelled) throw Object.assign(new Error('Native smoke interrupted'), { fatal: true }); }
  function checkAlive() {
    checkCancelled();
    if (!child || child.exitObserved || child.exitCode !== null) throw Object.assign(new Error('Owned Naru app exited before the test completed'), { fatal: true });
  }
  async function attach(target) { const cdp = await Cdp.connect(target, ports); connections.add(cdp); return cdp; }
  async function findPage(url) {
    return until(`content target ${url}`, async () => {
      checkAlive();
      const target = (await listTargets(ports)).find(t => t.url === url);
      if (!target) return false;
      const cdp = await attach(target);
      try {
        if (await cdp.evaluate(`location.href === ${JSON.stringify(url)} && document.readyState !== 'loading'`)) return cdp;
      } catch { /* Target is still navigating. */ }
      cdp.close(); connections.delete(cdp);
      return false;
    }, timeout);
  }
  async function shellState() {
    return shell.evaluate(`({ address:document.getElementById('address').value, count:document.querySelectorAll('#tabs .tab-row').length, active:document.querySelector('#tabs .tab-row.is-active .tab-label')?.textContent, tabs:[...document.querySelectorAll('#tabs .tab-select')].map(e=>e.title), visibleTabs:document.querySelectorAll('#tabs .tab-row:not([hidden])').length, bookmarks:[...document.querySelectorAll('#bookmarks .bookmark-item')].map(e=>e.title), pinned:document.getElementById('pin').getAttribute('aria-pressed')==='true', backDisabled:document.getElementById('back').disabled, forwardDisabled:document.getElementById('forward').disabled, notice:document.getElementById('notice').hidden?'':document.getElementById('notice').textContent })`);
  }
  async function waitAddress(url) { return until(`shell address ${url}`, async () => { const state = await shellState(); return state.address === url && state; }, timeout); }
  async function waitCount(count) { return until(`tab count ${count}`, async () => { const state = await shellState(); return state.count === count && state; }, timeout); }
  async function togglePin() {
    if (await shell.evaluate('document.getElementById("profile-menu").hidden')) await shell.click('#profile-toggle');
    await shell.click('#pin');
  }
  async function start() {
    ports = await freeDebugPorts();
    report.launches ||= [];
    const stdout = fs.openSync(path.join(artifacts, `app-${report.launches.length + 1}.stdout.log`), 'w');
    const stderr = fs.openSync(path.join(artifacts, `app-${report.launches.length + 1}.stderr.log`), 'w');
    try {
      child = spawn(app, ['--profile', profile], { cwd: project, windowsHide: true, env: { ...process.env, NARU_TEST_CDP_PORT: String(ports[0]) }, stdio: ['ignore', stdout, stderr] });
    } finally { fs.closeSync(stdout); fs.closeSync(stderr); }
    const launched = child;
    launched.once('exit', (code, signal) => { launched.exitObserved = true; log(`APP exit code=${code} signal=${signal}`); });
    launched.once('error', error => { launched.exitObserved = true; log(`APP spawn error: ${error.message}`); });
    report.launches.push({ pid: child.pid, ports, profile });
    log(`App pid=${child.pid} CDP=${ports.join(',')} profile=${profile}`);
    shell = await until('privileged shell target with live UI', async () => {
      checkAlive();
      for (const target of await listTargets(ports)) {
        const cdp = await attach(target);
        try {
          if (await cdp.evaluate(`!!(document.getElementById('address-form') && document.getElementById('new-tab') && !document.getElementById('new-tab').disabled && document.querySelector('#tabs .tab-row'))`)) return cdp;
        } catch { /* Target may be navigating. */ }
        cdp.close(); connections.delete(cdp);
      }
      return false;
    }, timeout);
  }
  async function stop() {
    for (const cdp of connections) cdp.close();
    connections.clear();
    if (!child || child.exitObserved || child.exitCode !== null) return;
    const owned = child;
    if (owned.closeFailure) throw owned.closeFailure;
    // CloseMainWindow targets only the PID we spawned, allowing CloseRequested
    // to save the session. Never send Browser.close to a shared browser process.
    const closer = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `$ErrorActionPreference='Stop'; try {$p=Get-Process -Id ${owned.pid} -ErrorAction SilentlyContinue; if(!$p){exit 0}; if($p.CloseMainWindow()){exit 0}; exit 2} catch {exit 3}`], { windowsHide: true, stdio: 'ignore' });
    let closeResult;
    try { closeResult = await Promise.race([once(closer, 'exit'), delay(5000).then(() => 'helper timeout')]); }
    catch (error) { closeResult = `helper error: ${error.message}`; }
    if (closeResult === 'helper timeout') { closer.unref(); report.remainingCloseHelperPid = closer.pid; }
    await Promise.race([owned.exitObserved ? Promise.resolve() : once(owned, 'exit'), delay(8000)]);
    if (!owned.exitObserved && owned.exitCode === null) {
      const reason = `Graceful CloseMainWindow failed or timed out; owned app pid=${owned.pid} is preserved for manual closure. Helper result: ${JSON.stringify(closeResult)}`;
      report.remainingOwnedProcess = { pid: owned.pid, app, profile, reason };
      log(reason);
      // Let this runner finish its failure report without terminating the app.
      // A failed close is retained and is not retried by the finally block.
      owned.unref();
      owned.closeFailure = new Error(reason);
      throw owned.closeFailure;
    }
    // Allow WebView2 to release this app's contexts before reopening the same
    // QA profile with a new debug port. Never terminate browser processes by name.
    await until('owned CDP targets released', async () => (await listTargets(ports)).length === 0, 10000);
  }
  try {
    await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
    const origin = `http://127.0.0.1:${server.address().port}`;
    report.fixtureOrigin = origin;
    const a = `${origin}/index.html`, b = `${origin}/page-b.html`;
    await step('debug app startup / isolated profile / shell UI', start);
    const initial = await shellState();
    assert.equal(initial.count, 1, 'New profile must start with exactly one tab');
    await step('address form navigates to local page A; external IPC absent', async () => {
      await shell.address(a); await waitAddress(a);
      const page = await findPage(a);
      assert.equal(await page.evaluate('typeof window.ipc'), 'undefined');
      assert.equal(await page.evaluate('document.title'), 'Naru QA · A');
    });
    await step('page title change updates active sidebar label', async () => {
      const page = await findPage(a); await page.click('#title');
      await until('active tab title', async () => (await shellState()).active === 'Naru QA · 제목 변경됨', timeout);
    });
    await step('content link, shell back and forward', async () => {
      const page = await findPage(a); await page.click('#to-b'); await waitAddress(b);
      const pageB = await findPage(b); assert.equal(await pageB.evaluate('typeof window.ipc'), 'undefined');
      await shell.click('#back'); await waitAddress(a);
      await shell.click('#forward'); await waitAddress(b);
      await shell.click('#back'); await waitAddress(a);
    });
    await step('bookmark and pin through UI', async () => {
      await shell.click('#bookmark');
      await until('bookmark added', async () => (await shellState()).bookmarks.some(item => item.endsWith('\n' + a)), timeout);
      await togglePin(); await until('tab pinned', async () => (await shellState()).pinned, timeout);
    });
    await step('new tab / page B / close restores pinned page A', async () => {
      await shell.click('#new-tab'); await waitCount(2);
      await shell.address(b); await waitAddress(b);
      const page = await findPage(b); assert.equal(await page.evaluate('typeof window.ipc'), 'undefined');
      await shell.click('#tabs .tab-row.is-active .tab-close'); await waitCount(1); await waitAddress(a);
      assert((await shellState()).pinned);
    });
    await step('target=_blank becomes isolated app tab without IPC/opener', async () => {
      const page = await findPage(a); await page.click('#target-blank');
      await waitCount(2); await waitAddress(b + '?popup=1');
      const popup = await findPage(b + '?popup=1');
      assert.equal(await popup.evaluate('typeof window.ipc'), 'undefined');
      assert.equal(await popup.evaluate('window.opener === null'), true);
      const close = '#tabs .tab-row.is-active .tab-close';
      const closeTarget = () => shell.evaluate(`(() => {
        const button=document.querySelector(${JSON.stringify(close)});
        if(!button) return null;
        const r=button.getBoundingClientRect(), x=r.x+r.width/2, y=r.y+r.height/2;
        return {x,y,hit:button.contains(document.elementFromPoint(x,y)),disabled:button.disabled,
          opacity:Number(getComputedStyle(button).opacity),rowHovered:button.parentElement.matches(':hover'),focused:document.hasFocus()};
      })()`);
      report.popupClose = { before: await closeTarget() };
      if (report.popupClose.before) {
        const { x, y } = report.popupClose.before;
        await shell.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
        report.popupClose.hovered = await closeTarget();
      }
      await shell.click(close);
      report.popupClose.after = await closeTarget();
      await waitCount(1); await waitAddress(a);
    });
    await step('pushState and fragment synchronize URL and history buttons', async () => {
      const page = await findPage(a);
      const pushed = `${a}?spa=1`, fragment = `${pushed}#qa-fragment`;
      const historyState = async (url, forwardDisabled) => until(`history UI ${url}`, async () => {
        const state = await shellState();
        return state.address === url && !state.backDisabled && state.forwardDisabled === forwardDisabled && state;
      }, timeout);
      await page.click('#push-state'); await historyState(pushed, true);
      assert.equal(await page.evaluate('location.href'), pushed);
      await page.click('#fragment'); await historyState(fragment, true);
      assert.equal(await page.evaluate('location.href'), fragment);
      await shell.click('#back'); await historyState(pushed, false);
      assert.equal(await page.evaluate('location.href'), pushed);
      await shell.click('#back'); await waitAddress(a);
      await until('forward available after returning to A', async () => !(await shellState()).forwardDisabled, timeout);
      await shell.click('#forward'); await historyState(pushed, false);
      await shell.click('#forward'); await historyState(fragment, true);
      await shell.click('#back'); await historyState(pushed, false);
      await shell.click('#back'); await waitAddress(a);
      assert.equal(await page.evaluate('location.href'), a);
    });
    await step('last tab close creates a usable replacement start tab', async () => {
      assert.equal((await shellState()).count, 1);
      assert((await shellState()).pinned);
      await togglePin(); await until('unpin before last-tab close', async () => !(await shellState()).pinned, timeout);
      await shell.click('#tabs .tab-row.is-active .tab-close');
      const state = await until('replacement blank tab', async () => {
        const current = await shellState();
        return current.count === 1 && current.address === '' && !current.pinned && current.backDisabled && current.forwardDisabled && current.tabs.some(title => title.endsWith('\nabout:blank')) && current;
      }, timeout);
      assert(state.backDisabled && state.forwardDisabled, 'Replacement start tab must have fresh history');
      // Restore the common page/pin state so following steps are independent.
      await shell.address(a); await waitAddress(a); await findPage(a);
      await togglePin(); await until('restored pinned A', async () => (await shellState()).pinned, timeout);
    });
    await step('bookmark removal and re-addition through UI', async () => {
      assert((await shellState()).bookmarks.some(item => item.endsWith('\n' + a)));
      await shell.click('#bookmark');
      await until('bookmark removed', async () => !(await shellState()).bookmarks.some(item => item.endsWith('\n' + a)), timeout);
      assert.equal(await shell.evaluate(`document.getElementById('bookmark').getAttribute('aria-pressed')`), 'false');
      await shell.click('#bookmark');
      await until('bookmark re-added', async () => (await shellState()).bookmarks.some(item => item.endsWith('\n' + a)), timeout);
      assert.equal(await shell.evaluate(`document.getElementById('bookmark').getAttribute('aria-pressed')`), 'true');
    });
    await step('tab filter narrows visible rows without closing tabs', async () => {
      const available = await shell.evaluate(`!!document.getElementById('tab-filter')`);
      if (!available) return { available: false, exercised: false, reason: 'This build does not expose tab-filter UI' };
      await shell.click('#new-tab'); await waitCount(2);
      await shell.address(b); await waitAddress(b); await findPage(b);
      await shell.click('#tab-search-toggle');
      await shell.fill('#tab-filter', 'page-b.html');
      await until('filter matches B only', async () => {
        const state = await shellState();
        return state.count === 2 && state.visibleTabs === 1 && shell.evaluate(`document.querySelector('#tabs .tab-row:not([hidden]) .tab-select').title.endsWith(${JSON.stringify('\n' + b)})`);
      }, timeout);
      await shell.fill('#tab-filter', 'naru-qa-no-matching-tab-52941');
      await until('filter shows no-match UI', async () => {
        const state = await shellState();
        return state.count === 2 && state.visibleTabs === 0 && shell.evaluate(`document.getElementById('filter-empty').hidden === false`);
      }, timeout);
      await shell.click('#clear-filter');
      await until('filter clear restores both rows', async () => {
        const state = await shellState();
        return state.count === 2 && state.visibleTabs === 2 && shell.evaluate(`document.getElementById('tab-filter').value === ''`);
      }, timeout);
      // Filtering must preserve the active B tab and native page.
      assert.equal((await shellState()).address, b);
      assert.equal(await (await findPage(b)).evaluate('location.href'), b);
      await shell.click('#tabs .tab-row.is-active .tab-close'); await waitCount(1); await waitAddress(a);
      return { available: true, exercised: true };
    });
    await step('popup window.close removes the unpinned app tab', async () => {
      const page = await findPage(a); await page.click('#popup');
      await waitCount(2); await waitAddress(b + '?popup=script');
      assert.equal((await shellState()).pinned, false);
      const popup = await findPage(b + '?popup=script');
      let closeInputNote;
      try { await popup.click('#close-window'); }
      catch (error) {
        // The target may disappear before the mouse-release reply arrives.
        // Only the known transport-close case is tolerated, and the following
        // tab-count, active-page and target-removal assertions still must pass.
        if (!/CDP connection closed/.test(error.message)) throw error;
        closeInputNote = error.message;
      }
      await waitCount(1); await waitAddress(a);
      await until('closed popup target removed', async () => !(await listTargets(ports)).some(target => target.url === b + '?popup=script'), timeout);
      assert((await shellState()).pinned);
      return { closeInputNote };
    });
    await step('window.open becomes isolated app tab without IPC/opener', async () => {
      const page = await findPage(a); await page.click('#popup');
      await waitCount(2); await waitAddress(b + '?popup=script');
      const popup = await findPage(b + '?popup=script');
      assert.equal(await popup.evaluate('typeof window.ipc'), 'undefined');
      assert.equal(await popup.evaluate('window.opener === null'), true);
      await shell.click('#tabs .tab-row.is-active .tab-close'); await waitCount(1); await waitAddress(a);
    });
    await step('file/custom-scheme links keep content on page A', async () => {
      for (const selector of ['#unsafe-file', '#unsafe-custom']) {
        const page = await findPage(a);
        await page.send('Log.enable');
        await page.click(selector);
        await delay(700);
        const state = await shellState();
        const contentUrl = await page.evaluate('location.href');
        report.schemeObservations ||= [];
        report.schemeObservations.push({ selector, shellAddress: state.address, contentUrl, tabCount: state.count, notice: state.notice, engineLog: page.logEntries, targets: (await listTargets(ports)).map(target => ({ type: target.type, url: target.url })) });
        assert.equal(state.address, a);
        assert.equal(contentUrl, a);
        assert.equal(state.count, 1);
        // Chromium can block a local-file link before NavigationStarting. In
        // that case require the engine's denial evidence as well as unchanged
        // URL/tab state; custom protocols still require the app's rejection.
        if (selector === '#unsafe-file' && !state.notice) {
          assert(page.logEntries.some(entry => /Not allowed to load local resource/i.test(entry.text)), 'File link needs a native notice or explicit engine denial');
        } else assert(state.notice, 'Blocked custom navigation should show a notice');
      }
      return 'Content URL and tab count unchanged; native protocol dialogs still require human observation.';
    });
    await step('address form rejects javascript/data/file/custom schemes', async () => {
      for (const input of ['javascript:window.__naruUnsafeExecuted=true', 'data:text/html,<title>Naru Unsafe</title>', 'file:///C:/naru-qa-blocked-file-do-not-create.html', 'naru-qa-blocked:probe']) {
        await shell.address(input); await delay(700);
        const page = await findPage(a);
        assert.equal(await page.evaluate('location.href'), a);
        assert.equal(await page.evaluate('typeof window.__naruUnsafeExecuted'), 'undefined');
        assert.equal((await shellState()).count, 1);
        assert((await shellState()).notice, 'Rejected address should show a notice');
      }
      // Blur/focus state can leave rejected input visible: reload A through UI.
      await shell.address(a); await waitAddress(a);
    });
    await step('session saved to the dedicated QA profile', async () => {
      await until('saved session data', () => {
        const state = JSON.parse(fs.readFileSync(path.join(profile, 'session.json'), 'utf8'));
        return state.tabs?.some(t => t.url === a && t.pinned) && state.bookmarks?.some(item => item.url === a);
      }, timeout);
    });
    try {
      const screenshot = await shell.send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(path.join(artifacts, 'shell.png'), Buffer.from(screenshot.data, 'base64'));
    } catch (error) { report.screenshotNote = error.message; }
    await step('normal app close', stop);
    await step('reopen preserves tabs, bookmark and pin', async () => {
      await start(); await waitCount(1); await waitAddress(a);
      const state = await shellState(); assert(state.pinned); assert(state.bookmarks.some(item => item.endsWith('\n' + a)));
      const page = await findPage(a); assert.equal(await page.evaluate('typeof window.ipc'), 'undefined');
    });
    report.passed = true;
  } catch (error) {
    report.error = error.stack;
    process.exitCode = 1;
    log(`RUN FAILED: ${error.message}`);
  } finally {
    try { await stop(); } catch (error) { report.cleanupError = error.stack; report.passed = false; process.exitCode = 1; }
    if (report.remainingOwnedProcess) { report.passed = false; process.exitCode = 1; }
    if (server.listening) await new Promise(resolve => { server.closeAllConnections(); server.close(resolve); });
    report.finished = new Date().toISOString();
    if (cancelled) { report.interrupted = true; report.passed = false; process.exitCode = 130; }
    fs.writeFileSync(path.join(artifacts, 'report.json'), JSON.stringify(report, null, 2) + '\n');
    log(`RESULT ${report.passed ? 'PASS' : 'FAIL'} report=${path.join(artifacts, 'report.json')}`);
    log(`QA profile preserved: ${profile}`);
    process.removeListener('SIGINT', interrupt);
    process.removeListener('SIGTERM', interrupt);
  }
}

if (require.main === module) main().catch(error => { console.error(error.stack); process.exitCode = 1; });
module.exports = { fixtureServer, Cdp, until };
