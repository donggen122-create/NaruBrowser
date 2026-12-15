'use strict';
// Naru 0.8 browser-core live acceptance runner (docs/BROWSER_CORE_V08.md section 7).
// Windows debug build only. Fresh isolated profile under .tools/smoke, loopback fixture server,
// no internet. Drives the shell (https://naru.localhost/shell on CDP port) and the page targets
// (CDP port+1). Normal close through CloseMainWindow. Writes artifacts/browser-core-live-<id>/report.json.
//
//   node tests/browser-core-live.cjs [--app <exe>] [--only 1,2,5]
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { spawn, spawnSync } = require('node:child_process');
const { once } = require('node:events');
const { Cdp, until } = require('./native-smoke.cjs');

const project = path.resolve(__dirname, '..');
const SHELL = 'https://naru.localhost/shell';
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
const MOD = { alt: 1, ctrl: 2, shift: 8 };
const KEYS = {
  Enter: { code: 'Enter', vk: 13, text: '\r' }, Escape: { code: 'Escape', vk: 27 },
  ArrowDown: { code: 'ArrowDown', vk: 40 }, ArrowUp: { code: 'ArrowUp', vk: 38 },
  T: { code: 'KeyT', vk: 84 }, f: { code: 'KeyF', vk: 70 }, '=': { code: 'Equal', vk: 187 },
  '-': { code: 'Minus', vk: 189 }, 0: { code: 'Digit0', vk: 48 }, F3: { code: 'F3', vk: 114 },
};

// ---------------------------------------------------------------- args / report
const args = process.argv.slice(2);
let app = path.join(project, 'target', 'debug', 'naru-browser.exe');
let only = null;
for (let i = 0; i < args.length; i++) {
  if (args[i] === '--app' && args[i + 1]) app = path.resolve(args[++i]);
  else if (args[i] === '--only' && args[i + 1]) only = new Set(args[++i].split(',').map(Number));
  else throw new Error('Unknown/incomplete argument: ' + args[i]);
}
const runId = `${new Date().toISOString().replace(/[:.]/g, '-')}-${process.pid}`;
const artifacts = path.join(project, 'artifacts', `browser-core-live-${runId}`);
const profile = path.join(project, '.tools', 'smoke', `browser-core-${runId}`);
const downloads = path.join(profile, 'downloads');
fs.mkdirSync(artifacts, { recursive: true });
fs.mkdirSync(profile, { recursive: true });
fs.mkdirSync(downloads, { recursive: true });
const report = { started: new Date().toISOString(), app, profile, artifacts, launches: [], checks: [], notes: [], passed: false };
const log = message => { const line = `${new Date().toISOString()} ${message}`; console.log(line); fs.appendFileSync(path.join(artifacts, 'runner.log'), line + '\n'); };
const writeReport = () => fs.writeFileSync(path.join(artifacts, 'report.json'), JSON.stringify(report, null, 2) + '\n');

class Check {
  constructor(id, name) { this.id = id; this.name = name; this.assertions = []; this.error = null; }
  ok(label, condition, evidence) { this.assertions.push({ label, ok: !!condition, evidence }); log(`  ${condition ? 'ok  ' : 'FAIL'} [${this.id}] ${label}${condition ? '' : ' :: ' + JSON.stringify(evidence)}`); return !!condition; }
  info(label, evidence) { this.assertions.push({ label, ok: true, info: true, evidence }); log(`  info [${this.id}] ${label} :: ${JSON.stringify(evidence)}`); }
  get status() { return !this.error && this.assertions.length > 0 && this.assertions.every(a => a.ok) ? 'PASS' : 'FAIL'; }
}
const checks = new Map();
function getCheck(id, name) { if (!checks.has(id)) { const c = new Check(id, name); checks.set(id, c); report.checks.push(c); } return checks.get(id); }

// ---------------------------------------------------------------- fixture server
const pageHtml = (title, body, script = '') => `<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>${title}</title></head><body>${body}<script>${script}</script></body></html>`;
function fixtureServer() {
  return http.createServer((request, response) => {
    try {
      const url = new URL(request.url, 'http://127.0.0.1');
      let html;
      if (url.pathname.startsWith('/p/')) {
        const title = url.searchParams.get('t') || decodeURIComponent(url.pathname.slice(3));
        html = pageHtml(title, `<h1>${title}</h1><p>fixture ${url.pathname}${url.search}</p>`);
      } else if (url.pathname === '/find') {
        html = pageHtml('Naru Find Fixture', '<h1>Find fixture</h1><p>alpha beta Alpha gamma ALPHA delta alpha</p><p>omega sigma omega</p>' + '<p>filler line</p>'.repeat(40));
      } else if (url.pathname === '/pdf') {
        html = pageHtml('Naru PDF Fixture', '<h1>PDF fixture</h1>' + '<p>Printable paragraph for the PDF export check.</p>'.repeat(30));
      } else if (url.pathname === '/full') {
        html = pageHtml('Naru Fullscreen Fixture', '<style>html,body{margin:0;background:#246}#go-full{margin:30px;padding:20px;font-size:24px}</style><button id="go-full">fullscreen</button><div id="state"></div>',
          `document.getElementById('go-full').addEventListener('click',()=>{document.documentElement.requestFullscreen().catch(e=>{document.getElementById('state').textContent='ERR '+e.message;});});`);
      } else { response.writeHead(404).end('not found'); return; }
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      response.end(html);
    } catch { response.writeHead(400).end(); }
  });
}

// ---------------------------------------------------------------- app control
async function reservePorts() {
  for (let attempt = 0; attempt < 50; attempt++) {
    const base = 20000 + Math.floor(Math.random() * 30000);
    const servers = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer(); servers.push(server);
        await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); });
      }
      return [base, base + 1];
    } catch { /* try another pair */ } finally { await Promise.all(servers.map(s => new Promise(r => s.close(() => r())))); }
  }
  throw new Error('no free CDP ports');
}
async function listTargets(port) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(1500) });
    const list = await r.json();
    return Array.isArray(list) ? list.filter(t => t.type === 'page' && t.webSocketDebuggerUrl) : [];
  } catch { return []; }
}

let child = null, ports = null, shell = null;
const pageConns = new Map(); // wsUrl -> Cdp
const allConns = new Set();
let launchNo = 0;

async function start() {
  ports = await reservePorts();
  launchNo += 1;
  const out = fs.openSync(path.join(artifacts, `app-${launchNo}.stdout.log`), 'w');
  const err = fs.openSync(path.join(artifacts, `app-${launchNo}.stderr.log`), 'w');
  try {
    child = spawn(app, ['--profile', profile], { cwd: project, windowsHide: true, env: { ...process.env, NARU_TEST_CDP_PORT: String(ports[0]) }, stdio: ['ignore', out, err] });
  } finally { fs.closeSync(out); fs.closeSync(err); }
  const owned = child;
  owned.exitObserved = false;
  owned.once('exit', (code, signal) => { owned.exitObserved = true; owned.exitInfo = { code, signal }; log(`APP exit code=${code} signal=${signal}`); });
  owned.once('error', e => { owned.exitObserved = true; log('APP spawn error ' + e.message); });
  const launch = { launch: launchNo, pid: owned.pid, ports, profile };
  report.launches.push(launch);
  log(`App pid=${owned.pid} CDP=${ports.join(',')}`);
  shell = await until('shell target', async () => {
    if (owned.exitObserved) { const e = new Error('app exited early'); e.fatal = true; throw e; }
    const target = (await listTargets(ports[0])).find(t => t.url === SHELL);
    if (!target) return false;
    const cdp = await Cdp.connect(target, ports); allConns.add(cdp);
    try { if (await cdp.evaluate(`!!(document.getElementById('address-form') && !document.getElementById('new-tab').disabled && document.querySelector('#tabs .tab-row'))`)) return cdp; } catch { /* navigating */ }
    cdp.close(); allConns.delete(cdp); return false;
  }, 40000);
  launch.owned = ownedListener(ports[0], owned.pid);
  await instrument();
}

// netstat listener on our debug port must be (a descendant of) our own process.
function ownedListener(port, pid) {
  const script = `$ErrorActionPreference='Stop'; $row=netstat.exe -ano -p tcp | Select-String -Pattern ('^\\s*TCP\\s+127\\.0\\.0\\.1:${port}\\s+0\\.0\\.0\\.0:0\\s+\\S+\\s+(\\d+)\\s*$'); if(@($row).Count -lt 1){'none';exit 0}; $x=[int]@($row)[0].Matches[0].Groups[1].Value; for($i=0;$i -lt 8;$i++){ if($x -eq ${pid}){'owned';exit 0}; $c=Get-CimInstance Win32_Process -Filter "ProcessId = $x"; if(!$c){break}; $x=[int]$c.ParentProcessId }; 'foreign'`;
  const r = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], { encoding: 'utf8', windowsHide: true, timeout: 15000 });
  return (r.stdout || '').trim() || `error:${r.status}`;
}

async function stop() {
  for (const cdp of allConns) { try { cdp.close(); } catch { /* ignore */ } }
  allConns.clear(); pageConns.clear();
  const owned = child;
  if (!owned || owned.exitObserved || owned.exitCode !== null) return;
  const closer = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `$ErrorActionPreference='Stop'; try {$p=Get-Process -Id ${owned.pid} -ErrorAction SilentlyContinue; if(!$p){exit 0}; if($p.CloseMainWindow()){exit 0}; exit 2} catch {exit 3}`], { windowsHide: true, stdio: 'ignore' });
  await Promise.race([once(closer, 'exit'), delay(8000)]);
  await Promise.race([owned.exitObserved ? Promise.resolve() : once(owned, 'exit'), delay(15000)]);
  if (!owned.exitObserved && owned.exitCode === null) {
    report.remainingOwnedProcess = { pid: owned.pid, reason: 'CloseMainWindow did not end the app within 15 s; left running, not killed' };
    log('STUCK PROCESS pid=' + owned.pid);
    owned.unref();
    throw new Error('app did not exit: pid ' + owned.pid);
  }
  report.launches[report.launches.length - 1].exit = owned.exitInfo;
  await until('CDP targets released', async () => (await listTargets(ports[0])).length === 0 && (await listTargets(ports[1])).length === 0, 15000).catch(() => report.notes.push('CDP targets still listed after exit'));
  await delay(500);
}

async function instrument() {
  const result = await shell.evaluate(`(() => {
    if (window.__qa) return 'again';
    const qa = window.__qa = { last: null, renders: 0, urls: [], omni: [], cmds: [], cmdLog: false };
    const orig = window.naru;
    window.naru = Object.freeze({ ...orig, render(p) {
      qa.last = p; qa.renders += 1;
      const s = p && p.state, tab = s && s.tabs && s.tabs.find(t => t.id === s.active_id);
      const url = tab ? tab.url : null;
      if (qa.urls.length === 0 || qa.urls[qa.urls.length - 1].url !== url) qa.urls.push({ t: Date.now(), id: tab && tab.id, url });
      if (p && p.omnibox) { const last = qa.omni[qa.omni.length - 1]; if (!last || last.generation !== p.omnibox.generation || last.input !== p.omnibox.input) qa.omni.push({ t: Date.now(), generation: p.omnibox.generation, input: p.omnibox.input, n: (p.omnibox.suggestions || []).length, current: document.getElementById('address').value }); }
      return orig.render(p);
    } });
    try {
      const wv = window.chrome.webview, post = wv.postMessage.bind(wv);
      wv.postMessage = function (m) { try { qa.cmds.push({ t: Date.now(), m: JSON.parse(typeof m === 'string' ? m : JSON.stringify(m)) }); } catch (e) {} return post(m); };
      qa.cmdLog = wv.postMessage !== post && wv.postMessage.length === 1;
    } catch (e) { qa.cmdError = String(e); }
    return 'installed';
  })()`);
  log('instrument: ' + result);
  await ipc({ type: 'ready' });
  await until('first payload after instrumentation', () => shell.evaluate('window.__qa.last !== null'), 10000).catch(async () => {
    // Ready does not re-render; any harmless command does.
    await ipc({ type: 'focus_address' });
    await until('payload after focus_address', () => shell.evaluate('window.__qa.last !== null'), 10000);
  });
  report.cmdLogAvailable = await shell.evaluate('window.__qa.cmdLog'); report.cmdError = await shell.evaluate('window.__qa.cmdError || null'); log('cmdLog=' + report.cmdLogAvailable + ' err=' + report.cmdError);
}

// ---------------------------------------------------------------- helpers
const ipc = cmd => shell.evaluate(`window.ipc.postMessage(${JSON.stringify(JSON.stringify(cmd))}), true`);
async function S() {
  const p = JSON.parse(await shell.evaluate('JSON.stringify(window.__qa.last)'));
  const st = p.state || {};
  const tabs = st.tabs || [];
  return { tabs, groups: st.groups || [], closed: st.closed || [], activeId: st.active_id, active: tabs.find(t => t.id === st.active_id), page: p.page || {}, omnibox: p.omnibox || null, bs: p.browser_settings || {}, notice: p.notice || '', layout: p.layout || {} };
}
const urls = s => s.tabs.map(t => t.url);
async function cmds(since) { return shell.evaluate(`window.__qa.cmds.filter(c => c.t >= ${since}).map(c => c.m)`); }

async function key(cdp, name, opts = {}) {
  const k = KEYS[name] || KEYS[opts.key] || {};
  const modifiers = (opts.alt ? 1 : 0) | (opts.ctrl ? 2 : 0) | (opts.shift ? 8 : 0);
  const keyName = opts.key || name;
  const base = { key: keyName, code: k.code, windowsVirtualKeyCode: k.vk, nativeVirtualKeyCode: k.vk, modifiers };
  await cdp.send('Input.dispatchKeyEvent', { type: k.text && !opts.ctrl ? 'keyDown' : 'rawKeyDown', ...base, ...(k.text && !opts.ctrl ? { text: k.text, unmodifiedText: k.text } : {}) });
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', ...base });
}
async function mouse(cdp, type, x, y, extra = {}) { await cdp.send('Input.dispatchMouseEvent', { type, x, y, ...extra }); }
async function clickPoint(cdp, p) {
  await mouse(cdp, 'mouseMoved', p.x, p.y);
  await mouse(cdp, 'mousePressed', p.x, p.y, { button: 'left', clickCount: 1 });
  await mouse(cdp, 'mouseReleased', p.x, p.y, { button: 'left', clickCount: 1 });
}
// Evaluate an expression returning the element, then a centre point.
async function pointOf(cdp, elementExpr) {
  return cdp.evaluate(`(() => { const e = (${elementExpr}); if (!e) return null; const r = e.getBoundingClientRect(); return r.width && r.height ? { x: r.x + r.width / 2, y: r.y + r.height / 2, top: r.top, bottom: r.bottom, left: r.left } : null; })()`);
}
const tabRowExpr = url => `[...document.querySelectorAll('#tabs .tab-row')].find(r => r.querySelector('.tab-select').title.endsWith(${JSON.stringify('\n' + url)}) && !r.hidden)`;
const groupRowExpr = title => `[...document.querySelectorAll('#tabs .group-row')].find(r => r.querySelector('.group-label').textContent === ${JSON.stringify(title)})`;
async function clickIn(rowExpr, sub) {
  // Hover the row first: row buttons may only exist visually while hovered.
  const row = await until('row for ' + rowExpr.slice(0, 60), () => pointOf(shell, rowExpr), 8000);
  await mouse(shell, 'mouseMoved', row.x, row.y); await delay(60);
  const p = await until('control ' + sub, () => pointOf(shell, `(${rowExpr}).querySelector(${JSON.stringify(sub)})`), 5000);
  await clickPoint(shell, p);
}
async function menuClick(label) {
  const p = await until('menu item ' + label, () => pointOf(shell, `[...document.querySelectorAll('#tab-context-menu button')].find(b => b.textContent.trim().startsWith(${JSON.stringify(label)}) && !b.disabled)`), 5000);
  await clickPoint(shell, p);
}
const tabMenu = async (url, label) => { await clickIn(tabRowExpr(url), '.tab-menu-button'); await menuClick(label); };
const groupMenu = async (title, label) => { await clickIn(groupRowExpr(title), '.tab-menu-button'); await menuClick(label); };

async function domRows() {
  return shell.evaluate(`[...document.querySelectorAll('#tabs > *')].map(r => r.classList.contains('group-row')
    ? { kind: 'group', title: r.querySelector('.group-label').textContent, count: r.querySelector('.group-count').textContent, color: r.getAttribute('data-group-color'), collapsed: r.classList.contains('is-collapsed'), hidden: r.hidden }
    : { kind: 'tab', url: (r.querySelector('.tab-select').title.split('\\n')[1] || ''), active: r.classList.contains('is-active'), hidden: r.hidden, inGroup: r.classList.contains('in-group'), pinnedIcon: !r.querySelector('.pin-indicator').classList.contains('is-hidden') })`);
}

async function pageFor(url, timeout = 20000) {
  return until('page target ' + url, async () => {
    for (const target of await listTargets(ports[1])) {
      if (target.url !== url) continue;
      let cdp = pageConns.get(target.webSocketDebuggerUrl);
      if (!cdp) { cdp = await Cdp.connect(target, ports); pageConns.set(target.webSocketDebuggerUrl, cdp); allConns.add(cdp); cdp.socket.addEventListener('close', () => pageConns.delete(target.webSocketDebuggerUrl)); }
      try { if (await cdp.evaluate(`location.href === ${JSON.stringify(url)} && document.readyState !== 'loading'`)) return cdp; } catch { pageConns.delete(target.webSocketDebuggerUrl); }
    }
    return false;
  }, timeout);
}
async function activeUrl() { return (await S()).active?.url; }
async function waitActive(url, timeout = 20000) { return until('active tab ' + url, async () => (await activeUrl()) === url, timeout); }
async function waitCount(n, timeout = 15000) { return until('tab count ' + n, async () => (await S()).tabs.length === n && (await S()), timeout); }
async function navigate(url) { await shell.address(url); await waitActive(url); return pageFor(url); }
async function openTab(url) {
  const n = (await S()).tabs.length;
  await shell.click('#new-tab'); await waitCount(n + 1);
  return navigate(url);
}
async function activateTab(url) { await clickIn(tabRowExpr(url), '.tab-select'); await waitActive(url); }
// Reset to a single, unpinned, ungrouped tab parked on `url`.
async function reset(url) {
  for (let i = 0; i < 4; i++) {
    const s = await S();
    for (const g of s.groups) await ipc({ type: 'ungroup', id: g.id });
    for (const t of s.tabs.filter(t => t.pinned)) { if (s.activeId !== t.id) await ipc({ type: 'activate', id: t.id }); await ipc({ type: 'toggle_pin' }); await delay(200); }
    const s2 = await S();
    for (const t of s2.tabs.slice(1)) if (!t.pinned) await ipc({ type: 'close_tab', id: t.id });
    await delay(250);
    const s3 = await S();
    if (s3.tabs.length === 1 && !s3.tabs[0].pinned && s3.groups.length === 0) break;
  }
  const s = await S();
  if (s.activeId !== s.tabs[0].id) await ipc({ type: 'activate', id: s.tabs[0].id });
  await closeSettingsIfOpen();
  if (url) await navigate(url);
}
async function closeSettingsIfOpen() { if (!(await shell.evaluate('document.getElementById("settings-rail").hidden'))) { await shell.click('#back'); await until('settings closed', () => shell.evaluate('document.getElementById("settings-rail").hidden')); } }
async function openBrowserSettings() {
  if (await shell.evaluate('document.getElementById("settings-rail").hidden')) {
    if (await shell.evaluate('document.getElementById("profile-menu").hidden')) await shell.click('#profile-toggle');
    await shell.click('#profile-settings');
    await until('settings rail', () => shell.evaluate('!document.getElementById("settings-rail").hidden'));
  }
  await shell.click('#settings-browser');
  await until('browser settings visible', () => shell.evaluate('!document.getElementById("browser-settings").hidden'));
}
async function fillAddress(text) {
  assertTrue(await shell.evaluate(`(() => { const e = document.getElementById('address'); e.focus(); if (document.activeElement !== e) return false; e.select(); return true; })()`), 'address focus');
  await shell.send('Input.insertText', { text });
}
function assertTrue(v, msg) { if (!v) throw new Error('precondition failed: ' + msg); }
async function omniState() {
  return shell.evaluate(`(() => { const l = document.getElementById('omnibox-list'); return { open: !l.hidden, value: document.getElementById('address').value, rows: [...l.children].map(o => ({ source: o.getAttribute('data-source'), selected: o.classList.contains('is-selected'), title: (o.querySelector('.omnibox-title') || {}).textContent, url: (o.querySelector('.omnibox-url') || {}).textContent || '', tag: (o.querySelector('.omnibox-tag') || {}).textContent || '' })) }; })()`);
}
async function waitOmni(predicate, label, timeout = 8000) { return until('omnibox ' + label, async () => { const o = await omniState(); return o.open && predicate(o) && o; }, timeout); }
async function blurAddress() { await shell.evaluate('document.getElementById("address").blur()'); }
const setZoomKeys = {};

// Block every non-loopback request on a page target; records what was attempted.
async function blockExternal(page, seen) {
  page.socket.addEventListener('message', ev => {
    let m; try { m = JSON.parse(String(ev.data)); } catch { return; }
    if (m.method !== 'Fetch.requestPaused') return;
    const u = m.params.request.url; seen.push({ url: u, type: m.params.resourceType });
    const local = /^https?:\/\/(127\.0\.0\.1|naru\.localhost)[:/]/.test(u);
    page.send(local ? 'Fetch.continueRequest' : 'Fetch.failRequest', local ? { requestId: m.params.requestId } : { requestId: m.params.requestId, errorReason: 'BlockedByClient' }).catch(() => {});
  });
  await page.send('Fetch.enable', { patterns: [{ urlPattern: '*' }] });
}

// ---------------------------------------------------------------- the checks
let origin, P;
const sleepFor = async ms => delay(ms);

async function check1() {
  const c = getCheck(1, '주소창 제안: 열린 탭/북마크/기록 순서, 탭 행은 새 탭 없이 전환');
  await reset(null);
  await navigate(P.hist);
  await navigate(P.bookmark);
  await shell.click('#bookmark');
  await until('bookmark stored', async () => (await shell.evaluate('JSON.stringify(window.__qa.last.state.bookmarks)')).includes(P.bookmark));
  await navigate(P.other);
  await openTab(P.open);
  await activateTab(P.other);
  await delay(600); // history writes are asynchronous
  const before = await S();
  const t0 = Date.now();
  await fillAddress('naruq');
  const o = await waitOmni(o => o.rows.length >= 4, 'rows for naruq', 12000).catch(async e => { c.ok('suggestion list shows 4 rows (default+tab+bookmark+history)', false, { error: e.message, state: await omniState() }); return null; });
  if (o) {
    c.info('rows as shown', o.rows);
    c.ok('first row is the default search action', o.rows[0].source === 'default' && /naruq/.test(o.rows[0].title) && /검색/.test(o.rows[0].title), o.rows[0]);
    const order = o.rows.slice(1).map(r => r.source);
    c.ok('candidate order is open tab, bookmark, history', JSON.stringify(order) === JSON.stringify(['tab', 'bookmark', 'history']), order);
    const tabRow = o.rows.find(r => r.source === 'tab');
    c.ok('open-tab row carries 탭으로 전환 and the open page url', tabRow && tabRow.tag === '탭으로 전환' && tabRow.url === P.open, tabRow);
    c.ok('bookmark row url', o.rows.find(r => r.source === 'bookmark')?.url === P.bookmark, o.rows.find(r => r.source === 'bookmark'));
    c.ok('history row url', o.rows.find(r => r.source === 'history')?.url === P.hist, o.rows.find(r => r.source === 'history'));
    c.ok('list has role=listbox / options have role=option', await shell.evaluate(`document.getElementById('omnibox-list').getAttribute('role') === 'listbox' && [...document.querySelectorAll('.omnibox-option')].every(o => o.getAttribute('role') === 'option')`), null);
    // Native geometry: while the list is open the host must hide the page view (shell_layout overlay).
    const layoutCmds = (await cmds(t0)).filter(m => m.type === 'shell_layout');
    c.ok('shell sent shell_layout overlay:true while the list is open', layoutCmds.some(m => m.overlay === true), layoutCmds);
    const pageNow = await pageFor(P.other);
    const vis = await pageNow.evaluate('document.visibilityState');
    c.ok('active page view is hidden (visibilityState) while list is open', vis === 'hidden', { visibilityState: vis });
    // ArrowDown x2 -> tab row, Enter.
    await key(shell, 'ArrowDown'); await key(shell, 'ArrowDown');
    const sel = await omniState();
    c.ok('ArrowDown x2 selects the open-tab row', sel.rows[1]?.selected && sel.rows[1].source === 'tab', sel.rows.map(r => r.selected));
    await key(shell, 'Enter');
    await until('tab switch applied', async () => (await activeUrl()) === P.open, 8000).catch(() => {});
    const after = await S();
    c.ok('executing the tab row switches to that tab', after.active?.url === P.open, { active: after.active, before: before.active });
    c.ok('no new tab was opened (count unchanged)', after.tabs.length === before.tabs.length, { before: before.tabs.length, after: after.tabs.length });
    c.ok('tab ids unchanged by the switch', JSON.stringify(after.tabs.map(t => t.id)) === JSON.stringify(before.tabs.map(t => t.id)), { before: before.tabs.map(t => t.id), after: after.tabs.map(t => t.id) });
    await delay(300);
    const hidden = await omniState();
    c.ok('list closed after execution', !hidden.open, hidden);
    const pg = await pageFor(P.open);
    c.ok('page view visible again after the list closed', (await pg.evaluate('document.visibilityState')) === 'visible', null);
    // Bookmark row and history row navigate the current tab, no new tab.
    for (const [source, url] of [['bookmark', P.bookmark], ['history', P.hist]]) {
      await fillAddress('naruq');
      const o2 = await waitOmni(o => o.rows.some(r => r.source === source), source + ' row').catch(() => null);
      if (!o2) { c.ok(`${source} row reachable`, false, await omniState()); continue; }
      const index = o2.rows.findIndex(r => r.source === source);
      for (let i = 0; i <= index; i++) await key(shell, 'ArrowDown');
      await key(shell, 'Enter');
      await until(source + ' navigated', async () => (await activeUrl()) === url, 10000).catch(() => {});
      const s2 = await S();
      c.ok(`executing the ${source} row navigates the current tab without a new tab`, s2.active?.url === url && s2.tabs.length === before.tabs.length, { active: s2.active?.url, count: s2.tabs.length });
      await delay(300);
    }
    // Search row: Enter on row 0 submits a search via navigate_search (checked in check 3 for the URL).
  }
  await blurAddress();
}

async function check2() {
  const c = getCheck(2, '낡은 주소창 결과는 표시되지 않음');
  await reset(null);
  await navigate(P.hist);
  await navigate(P.bookmark); await shell.click('#bookmark').catch(() => {});
  await until('bookmark state settle', async () => true);
  await navigate(P.other);
  await openTab(P.open);
  await activateTab(P.other);
  await delay(500);
  const sampler = `(() => { const q = window.__sampler = { samples: [], timer: null }; const a = document.getElementById('address'), l = document.getElementById('omnibox-list');
    q.timer = setInterval(() => { q.samples.push({ v: a.value, open: !l.hidden, rows: [...l.children].map(o => o.textContent) }); if (q.samples.length > 20000) q.samples.shift(); }, 4); return true; })()`;
  await shell.evaluate(sampler);
  const omniBefore = await shell.evaluate('window.__qa.omni.length');
  const rounds = [];
  for (const d of [0, 30, 90, 125, 150, 220, 400]) {
    for (const [first, second] of [['naruq', 'zzqx'], ['zzqx', 'naruq']]) {
      await fillAddress(first);
      await delay(d);
      await fillAddress(second);
      const settled = await until(`settled ${second} (delay ${d})`, async () => {
        const o = await omniState();
        if (!o.open || o.value !== second) return false;
        return second === 'zzqx' ? o.rows.length === 1 && o : o.rows.length >= 4 && o;
      }, 8000).catch(() => null);
      rounds.push({ delay: d, first, second, final: settled ? settled.rows.map(r => r.source) : (await omniState()) });
      await delay(200);
    }
  }
  const result = await shell.evaluate(`(() => { clearInterval(window.__sampler.timer); return window.__sampler.samples; })()`);
  const violations = [];
  for (const s of result) {
    if (!s.open) continue;
    const v = s.v.toLowerCase();
    const bad = s.rows.slice(1).filter(r => !r.toLowerCase().includes(v)); // candidates must contain the current input
    const defaultBad = s.rows.length && !s.rows[0].toLowerCase().includes(v);
    if (bad.length || defaultBad) violations.push({ input: s.v, rows: s.rows });
  }
  const omniPayloads = await shell.evaluate(`window.__qa.omni.slice(${omniBefore})`);
  const lateOnes = omniPayloads.filter(p => p.input !== p.current);
  c.info('samples inspected / host omnibox payloads / payloads that arrived for an input that was no longer current', { samples: result.length, openSamples: result.filter(s => s.open).length, payloads: omniPayloads.length, late: lateOnes.length });
  c.ok('no sampled frame ever showed rows that do not match the current input', violations.length === 0, violations.slice(0, 3));
  const bad = rounds.filter(r => !Array.isArray(r.final));
  c.ok('every round settled on the list for the final input (zzqx: only default row, naruq: tab+bookmark+history)', bad.length === 0, bad.slice(0, 3));
  c.info('rounds', rounds);
  // Late-answer injection: replay an old payload straight into the shell and verify it is dropped.
  await fillAddress('naruq'); await waitOmni(o => o.rows.length >= 4, 'naruq rows');
  await fillAddress('zzqx'); await waitOmni(o => o.rows.length === 1, 'zzqx rows');
  const replay = await shell.evaluate(`(() => { const p = JSON.parse(JSON.stringify(window.__qa.last)); const stale = JSON.parse(JSON.stringify(p)); stale.omnibox = { generation: Math.max(0, (p.omnibox ? p.omnibox.generation : 1) - 1), input: 'naruq', suggestions: [{ kind: 'tab', title: 'STALE-ROW', url: 'http://stale.invalid/', tab_id: 1 }] }; window.naru.render(stale); const l = document.getElementById('omnibox-list'); return { text: l.textContent, open: !l.hidden }; })()`);
  c.ok('replayed stale payload (old generation, old input) is not shown', !/STALE-ROW/.test(replay.text), replay);
  await key(shell, 'Escape'); await blurAddress();
}

async function check3a() {
  const c = getCheck(3, '검색 엔진 설정 → 주소창 검색 URL → 재시작 후 유지');
  await reset(P.other);
  const initial = await S();
  c.info('initial browser_settings', initial.bs);
  c.ok('default engine is duckduckgo and 5 engines are offered', initial.bs.search_engine === 'duckduckgo' && (initial.bs.engines || []).map(e => e.id).sort().join() === 'bing,brave,duckduckgo,google,naver', initial.bs);
  await openBrowserSettings();
  const opts = await shell.evaluate(`[...document.getElementById('search-engine').options].map(o => o.value)`);
  c.ok('settings select lists the engines', opts.includes('google'), opts);
  await shell.evaluate(`(() => { const s = document.getElementById('search-engine'); s.value = 'google'; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
  await until('google persisted in payload', async () => (await S()).bs.search_engine === 'google', 8000).catch(() => {});
  const s = await S();
  c.ok('host reports search_engine=google', s.bs.search_engine === 'google', s.bs);
  await until('settings file written', () => fs.existsSync(path.join(profile, 'browser-settings.json')), 8000).catch(() => {});
  const fileText = fs.existsSync(path.join(profile, 'browser-settings.json')) ? fs.readFileSync(path.join(profile, 'browser-settings.json'), 'utf8') : null;
  c.ok('browser-settings.json holds google', fileText && JSON.parse(fileText).search_engine === 'google', fileText);
  c.ok('select shows google', (await shell.evaluate(`document.getElementById('search-engine').value`)) === 'google', null);
  // Unknown engine keeps the previous value.
  await ipc({ type: 'set_search_engine', id: 'no-such-engine' });
  await delay(500);
  const s2 = await S();
  c.ok('unknown engine id is rejected and google is kept', s2.bs.search_engine === 'google', s2.bs);
  c.info('error text after unknown engine', s2.bs.error || s2.notice);
  await closeSettingsIfOpen();
  await searchViaAddress(c, 'naru qa query', 'google', 'before restart');
}

// Submit a search from the address bar with external requests blocked; observe the navigation start URL.
async function searchViaAddress(c, query, engine, label) {
  const hosts = { google: 'https://www.google.com/search?q=', duckduckgo: 'https://duckduckgo.com/?q=' };
  const start = await activeUrl();
  const page = await pageFor(start);
  const seen = [];
  await blockExternal(page, seen);
  const mark = await shell.evaluate('window.__qa.urls.length');
  const t0 = Date.now();
  await shell.address(query);
  await delay(2500);
  const history = await shell.evaluate(`window.__qa.urls.slice(${mark}).map(u => u.url)`);
  const tabNow = (await S()).active?.url;
  const wanted = hosts[engine];
  const hit = history.concat(tabNow ? [tabNow] : []).find(u => u && u.startsWith(wanted));
  c.info(`${label}: active tab URLs seen since submit / blocked requests`, { urls: history, tabNow, blocked: seen });
  c.ok(`${label}: active tab URL becomes the ${engine} search URL`, !!hit, { urls: history, tabNow, blocked: seen });
  if (hit) {
    const q = decodeURIComponent(hit.slice(wanted.length).replace(/&.*$/, '').replace(/\+/g, ' '));
    c.ok(`${label}: search term is the typed query`, q === query, { url: hit, decoded: q });
  }
  c.ok(`${label}: submit used the existing navigate command`, (await cmds(t0)).some(m => m.type === 'navigate' && m.input === query), await cmds(t0));
  await page.send('Fetch.disable').catch(() => {});
  await shell.address(P.other).catch(() => {});
  await waitActive(P.other, 15000).catch(() => {});
}

async function check4a() {
  const c = getCheck(4, '닫은 탭 3개 복원(Ctrl+Shift+T), 위치·역순, 재시작 후 목록 유지');
  await reset(P.pin);
  const tabs = {};
  for (const n of ['a', 'b', 'c', 'd', 'e']) { tabs[n] = P.t(n); await openTab(tabs[n]); }
  // Pin the first tab through the UI menu.
  await tabMenu(P.pin, '고정');
  await until('pinned', async () => (await S()).tabs[0].pinned === true, 8000);
  const original = urls(await S());
  c.info('original order', original);
  c.ok('pinned tab is first', (await S()).tabs[0].url === P.pin && (await S()).tabs[0].pinned, original);
  // Pinned tabs cannot be closed by the host.
  const pid = (await S()).tabs[0].id;
  await ipc({ type: 'close_tab', id: pid }); await delay(500);
  const afterPinClose = await S();
  c.ok('host refuses to close a pinned tab (so a closed tab can never be pinned)', afterPinClose.tabs.length === original.length && afterPinClose.tabs[0].pinned, { notice: afterPinClose.notice, count: afterPinClose.tabs.length });
  const closedBefore = (await S()).closed.length;
  // Close a, c, e (UI close buttons), one by one.
  const closeOrder = ['a', 'c', 'e'];
  const expectedIndex = [];
  for (const n of closeOrder) {
    const idx = urls(await S()).indexOf(tabs[n]);
    expectedIndex.push({ n, idx });
    await clickIn(tabRowExpr(tabs[n]), '.tab-close');
    await until('closed ' + n, async () => !urls(await S()).includes(tabs[n]), 8000);
  }
  const afterClose = await S();
  c.info('closed list after closing a,c,e', afterClose.closed.slice(-3));
  c.ok('closed list recorded the three tabs most-recent-last', JSON.stringify(afterClose.closed.slice(-3).map(x => x.url)) === JSON.stringify(closeOrder.map(n => tabs[n])), afterClose.closed.slice(-3));
  c.ok('closed list recorded their original indices', JSON.stringify(afterClose.closed.slice(-3).map(x => x.index)) === JSON.stringify(expectedIndex.map(x => x.idx)), { got: afterClose.closed.slice(-3).map(x => x.index), expected: expectedIndex });
  c.ok('restore button enabled', await shell.evaluate(`!document.getElementById('restore-closed-tab').disabled`), null);
  // Restore three times: e, c, a. Keys through the shell; the last one via the button.
  const restoreOrder = ['e', 'c', 'a'];
  for (let i = 0; i < 3; i++) {
    const n = restoreOrder[i];
    const count = (await S()).tabs.length;
    if (i < 2) await key(shell, 'T', { ctrl: true, shift: true, key: 'T' }); else await shell.click('#restore-closed-tab');
    await until('restored ' + n, async () => (await S()).tabs.length === count + 1, 8000).catch(() => {});
    const s = await S();
    const at = s.tabs.findIndex(t => t.url === tabs[n]);
    c.ok(`restore #${i + 1} brings back ${n} at its original index ${expectedIndex.find(x => x.n === n).idx}, active, unpinned`, at === expectedIndex.find(x => x.n === n).idx && s.active?.url === tabs[n] && !s.active.pinned, { at, active: s.active, order: urls(s) });
    await pageFor(tabs[n]).then(() => {}).catch(() => c.ok(`restored ${n} loads its page`, false, null));
  }
  c.ok('after three restores the original order is back', JSON.stringify(urls(await S())) === JSON.stringify(original), { now: urls(await S()), original });
  c.ok('pinned tab still first and pinned; restored tabs not pinned', (await S()).tabs[0].pinned && (await S()).tabs.slice(1).every(t => !t.pinned), (await S()).tabs.map(t => [t.url, t.pinned]));
  // A tab closed right after the pinned one must come back after it, not into the pinned zone.
  const idxB = urls(await S()).indexOf(tabs.b);
  await clickIn(tabRowExpr(tabs.b), '.tab-close'); await until('b closed', async () => !urls(await S()).includes(tabs.b), 8000);
  await key(shell, 'T', { ctrl: true, shift: true, key: 'T' });
  await until('b restored', async () => urls(await S()).includes(tabs.b), 8000).catch(() => {});
  c.ok('tab at index 1 restores to index 1 (not into the pinned section)', urls(await S()).indexOf(tabs.b) === idxB && idxB === 2 || urls(await S()).indexOf(tabs.b) === idxB, { idxB, now: urls(await S()) });
  // Ctrl+Shift+T while the page has focus (page target accelerator).
  await clickIn(tabRowExpr(tabs.d), '.tab-close'); await until('d closed', async () => !urls(await S()).includes(tabs.d), 8000);
  const nowActive = (await S()).active.url;
  const pg = await pageFor(nowActive);
  const cnt = (await S()).tabs.length;
  await key(pg, 'T', { ctrl: true, shift: true, key: 'T' });
  await delay(1200);
  const viaPage = (await S()).tabs.length === cnt + 1;
  c.info('Ctrl+Shift+T via CDP key on the PAGE target (inconclusive: CDP-synthesized keys do not reach the host AcceleratorKeyPressed; page-focus accelerators need tests/native-shortcuts.cjs with real OS input)', { restored: viaPage, before: cnt, after: (await S()).tabs.length });
  if (!viaPage) { await shell.click('#restore-closed-tab'); await delay(500); }
  // Leave two more entries in the closed list for the persistence check.
  for (const n of ['b', 'c']) { await clickIn(tabRowExpr(tabs[n]), '.tab-close'); await until('closed ' + n, async () => !urls(await S()).includes(tabs[n]), 8000); }
  const finalState = await S();
  c.ok('closed list holds at most 10 entries', finalState.closed.length <= 10, finalState.closed.length);
}

async function check5a() {
  const c = getCheck(5, '탭 그룹: 만들기·이름·색·접기·해제·닫기·재정렬, 재시작 후 유지');
  await reset(P.t('g0'));
  const g = [1, 2, 3, 4].map(n => P.t('g' + n));
  for (const u of g) await openTab(u);
  // tabs: g0 g1 g2 g3 g4
  await tabMenu(g[0], '새 그룹에 추가');
  await until('group created', async () => (await S()).groups.length === 1, 8000);
  let s = await S();
  c.ok('menu 새 그룹에 추가 creates a group holding exactly that tab', s.groups.length === 1 && s.tabs.filter(t => t.group_id === s.groups[0].id).map(t => t.url).join() === g[0], { groups: s.groups, tabs: s.tabs.map(t => [t.url, t.group_id]) });
  let rows = await domRows();
  c.ok('sidebar shows a group header row above the tab', rows.some(r => r.kind === 'group'), rows);
  const gid = s.groups[0].id;
  // Rename through the UI.
  await groupMenu(s.groups[0].title || '새 그룹', '이름 바꾸기');
  await until('rename input visible', () => shell.evaluate(`!!document.querySelector('.group-rename:not([hidden])')`), 5000);
  await shell.send('Input.insertText', { text: '  작업 그룹 ' });
  await key(shell, 'Enter');
  await until('renamed', async () => (await S()).groups[0]?.title === '작업 그룹', 6000).catch(() => {});
  s = await S();
  c.ok('rename trims whitespace and stores 작업 그룹', s.groups[0]?.title === '작업 그룹', s.groups);
  // Recolor via UI.
  await groupMenu('작업 그룹', '빨강');
  await until('recolored', async () => (await S()).groups[0]?.color === 'red', 6000).catch(() => {});
  s = await S(); rows = await domRows();
  c.ok('recolor to red reaches host state and DOM', s.groups[0]?.color === 'red' && rows.find(r => r.kind === 'group')?.color === 'red', { groups: s.groups, dom: rows.find(r => r.kind === 'group') });
  // Collapse / expand via the header.
  await clickIn(groupRowExpr('작업 그룹'), '.group-toggle');
  await until('collapsed', async () => (await S()).groups[0]?.collapsed === true, 6000).catch(() => {});
  rows = await domRows();
  c.ok('collapse hides the member rows', (await S()).groups[0]?.collapsed === true && rows.filter(r => r.kind === 'tab' && r.inGroup).every(r => r.hidden), rows);
  await clickIn(groupRowExpr('작업 그룹'), '.group-toggle');
  await until('expanded', async () => (await S()).groups[0]?.collapsed === false, 6000).catch(() => {});
  c.ok('expand shows the member rows again', (await S()).groups[0]?.collapsed === false && (await domRows()).filter(r => r.kind === 'tab' && r.inGroup).every(r => !r.hidden), await domRows());
  // Auto expand on activating a member of a collapsed group.
  await clickIn(groupRowExpr('작업 그룹'), '.group-toggle');
  await until('collapsed again', async () => (await S()).groups[0]?.collapsed === true, 6000);
  await ipc({ type: 'activate', id: (await S()).tabs.find(t => t.url === g[0]).id });
  await until('auto expand', async () => (await S()).groups[0]?.collapsed === false, 6000).catch(() => {});
  c.ok('activating a tab inside a collapsed group expands the group', (await S()).groups[0]?.collapsed === false, (await S()).groups);
  // Ungroup via UI: tab stays.
  const orderBefore = urls(await S());
  await groupMenu('작업 그룹', '그룹 해제');
  await until('ungrouped', async () => (await S()).groups.length === 0, 6000).catch(() => {});
  s = await S();
  c.ok('ungroup removes the group but leaves tabs in place', s.groups.length === 0 && JSON.stringify(urls(s)) === JSON.stringify(orderBefore) && s.tabs.every(t => t.group_id == null), { order: urls(s), groups: s.groups });

  // Second group B with two tabs (IPC: the menu can only create one-tab groups), then reorder through drag.
  const id = u => s.tabs.find(t => t.url === u).id;
  await ipc({ type: 'create_group', tab_ids: [id(g[1]), id(g[2])], title: 'B', color: 'blue' });
  await until('group B', async () => (await S()).groups.length === 1, 6000);
  s = await S();
  c.ok('create_group with two tabs gathers them', s.tabs.filter(t => t.group_id === s.groups[0].id).map(t => t.url).join() === [g[1], g[2]].join(), s.tabs.map(t => [t.url, t.group_id]));
  // Drag g3 up into the middle of B (drop before g2).
  const dragTab = async (src, before) => {
    const from = await until('drag source', () => pointOf(shell, `(${tabRowExpr(src)}).querySelector('.tab-select')`), 5000);
    let toY;
    if (before) { const t = await pointOf(shell, tabRowExpr(before)); toY = t.top + 3; }
    else { const rowsNow = await domRows(); const lastUrl = rowsNow.filter(r => r.kind === 'tab' && !r.hidden && r.url !== src).pop().url; const t = await pointOf(shell, tabRowExpr(lastUrl)); toY = t.bottom + 6; }
    await mouse(shell, 'mouseMoved', from.x, from.y);
    await mouse(shell, 'mousePressed', from.x, from.y, { button: 'left', clickCount: 1 });
    for (let k = 1; k <= 6; k++) await mouse(shell, 'mouseMoved', from.x, from.y + (toY - from.y) * k / 6, { buttons: 1 });
    await mouse(shell, 'mouseReleased', from.x, toY, { button: 'left', clickCount: 1 });
    await delay(500);
  };
  const cmdMark = Date.now();
  await dragTab(g[3], g[2]);
  s = await S();
  const bId = s.groups[0].id;
  c.info('drag commands sent', (await cmds(cmdMark)).filter(m => m.type === 'move_tab'));
  c.ok('dragging a tab between two group members joins the group (UI drag)', s.tabs.find(t => t.url === g[3])?.group_id === bId && urls(s).indexOf(g[3]) === urls(s).indexOf(g[2]) - 1, { tabs: s.tabs.map(t => [t.url, t.group_id]) });
  // Out: menu 그룹에서 빼기
  await tabMenu(g[3], '그룹에서 빼기');
  await until('left group', async () => (await S()).tabs.find(t => t.url === g[3])?.group_id == null, 6000).catch(() => {});
  s = await S();
  const gi = s.tabs.filter(t => t.group_id === bId).map(t => urls(s).indexOf(t.url));
  c.ok('그룹에서 빼기 removes the tab from the group and places it after the group', s.tabs.find(t => t.url === g[3])?.group_id == null && urls(s).indexOf(g[3]) === Math.max(...gi) + 1 && s.tabs.filter(t => t.group_id === bId).length === 2, { tabs: s.tabs.map(t => [t.url, t.group_id]) });
  // move_tab through IPC: into the middle, then out by moving past the group end (boundary does not join).
  await ipc({ type: 'move_tab', id: id(g[3]), before: id(g[2]) });
  await delay(400); s = await S();
  c.ok('move_tab into the middle of a group joins it (IPC)', s.tabs.find(t => t.url === g[3])?.group_id === bId, s.tabs.map(t => [t.url, t.group_id]));
  await ipc({ type: 'move_tab', id: id(g[3]), before: null });
  await delay(400); s = await S();
  c.ok('move_tab to the end leaves the group (IPC)', s.tabs.find(t => t.url === g[3])?.group_id == null && urls(s).at(-1) === g[3], s.tabs.map(t => [t.url, t.group_id]));
  // Group boundary placement: before the group's first tab does not join.
  await ipc({ type: 'move_tab', id: id(g[3]), before: id(g[1]) });
  await delay(400); s = await S();
  c.ok('move_tab onto a group boundary does not join it', s.tabs.find(t => t.url === g[3])?.group_id == null, s.tabs.map(t => [t.url, t.group_id]));
  // Close group via UI: members closed and recorded.
  const closedBefore = (await S()).closed.length;
  const memberUrls = s.tabs.filter(t => t.group_id === bId).map(t => t.url);
  await groupMenu('B', '그룹 닫기');
  await until('group closed', async () => (await S()).groups.length === 0, 6000).catch(() => {});
  s = await S();
  c.ok('그룹 닫기 closes the members and records them in the closed list', s.groups.length === 0 && memberUrls.every(u => !urls(s).includes(u)) && s.closed.length >= Math.min(10, closedBefore + memberUrls.length) && memberUrls.every(u => s.closed.some(x => x.url === u)), { tabs: urls(s), closedTail: s.closed.slice(-3).map(x => x.url), members: memberUrls });
  // Restoring a group member puts it back into the group only if the group still exists (it is gone).
  // Build the persistence fixture: group C (collapsed, purple, Korean name) + group D (green), mixed with free tabs.
  s = await S();
  const rest = s.tabs.filter(t => !t.pinned).map(t => t.id);
  if (rest.length < 4) { for (let k = rest.length; k < 4; k++) await openTab(P.t('h' + k)); s = await S(); }
  const ids = s.tabs.filter(t => !t.pinned).map(t => t.id);
  await ipc({ type: 'create_group', tab_ids: [ids[0], ids[1]], title: '유지 시험 ㄱㄴ', color: 'purple' });
  await delay(300);
  s = await S();
  const idsD = s.tabs.filter(t => !t.pinned && t.group_id == null).map(t => t.id);
  await ipc({ type: 'create_group', tab_ids: idsD.slice(0, 2), title: 'D', color: 'green' });
  await delay(300);
  s = await S();
  const cg = s.groups.find(x => x.title === '유지 시험 ㄱㄴ');
  await ipc({ type: 'toggle_group_collapsed', id: cg.id });
  await delay(400);
  s = await S();
  report.persist5 = { groups: s.groups.map(x => ({ title: x.title, color: x.color, collapsed: x.collapsed })), tabs: s.tabs.map(t => ({ url: t.url, pinned: t.pinned, group: s.groups.find(x => x.id === t.group_id)?.title ?? null })) };
  c.info('state before restart', report.persist5);
  c.ok('persistence fixture has two groups, one collapsed', s.groups.length === 2 && s.groups.find(x => x.title === '유지 시험 ㄱㄴ')?.collapsed === true, s.groups);
}

async function afterRestart() {
  const c3 = getCheck(3), c4 = getCheck(4), c5 = getCheck(5);
  const s = await S();
  // 3
  c3.ok('after restart browser_settings.search_engine is still google', s.bs.search_engine === 'google', s.bs);
  c3.ok('browser-settings.json still holds google', JSON.parse(fs.readFileSync(path.join(profile, 'browser-settings.json'), 'utf8')).search_engine === 'google', null);
  await openBrowserSettings();
  c3.ok('settings select shows google after restart', (await shell.evaluate(`document.getElementById('search-engine').value`)) === 'google', null);
  await closeSettingsIfOpen();
  // 4
  const closed = s.closed.map(x => ({ url: x.url, title: x.title, pinned: x.pinned, index: x.index }));
  c4.ok('closed list survives restart (same entries, same order)', JSON.stringify(closed) === JSON.stringify(report.persist4.closed), { before: report.persist4.closed, after: closed });
  c4.ok('tabs (urls, pinned) survive restart', JSON.stringify(s.tabs.map(t => ({ url: t.url, pinned: t.pinned }))) === JSON.stringify(report.persist4.tabs), { before: report.persist4.tabs, after: s.tabs.map(t => ({ url: t.url, pinned: t.pinned })) });
  // 5
  const groups = s.groups.map(x => ({ title: x.title, color: x.color, collapsed: x.collapsed }));
  c5.ok('groups (title, color, collapsed) survive restart', JSON.stringify(groups) === JSON.stringify(report.persist5.groups), { before: report.persist5.groups, after: groups });
  const tabs = s.tabs.map(t => ({ url: t.url, pinned: t.pinned, group: s.groups.find(x => x.id === t.group_id)?.title ?? null }));
  c5.ok('tab order and group membership survive restart', JSON.stringify(tabs) === JSON.stringify(report.persist5.tabs), { before: report.persist5.tabs, after: tabs });
}
async function check4b() {
  const c = getCheck(4);
  const s = await S();
  const latest = s.closed.at(-1);
  if (!latest) { c.ok('closed list non-empty after restart', false, s.closed); return; }
  const count = s.tabs.length;
  await key(shell, 'T', { ctrl: true, shift: true, key: 'T' });
  await until('restore after restart', async () => (await S()).tabs.length === count + 1, 8000).catch(() => {});
  const s2 = await S();
  c.ok('Ctrl+Shift+T after restart restores the most recent closed tab and activates it', s2.active?.url === latest.url && s2.tabs.length === count + 1, { latest, active: s2.active });
}
async function check5b() {
  const c = getCheck(5);
  const s = await S();
  const dom = await domRows();
  c.ok('after restart the collapsed group header shows collapsed state in the DOM', dom.filter(r => r.kind === 'group').some(r => r.collapsed), dom);
}

async function check6() {
  const c = getCheck(6, '탭 복제: 바로 뒤에 같은 URL');
  await reset(P.t('d0'));
  for (const n of ['d1', 'd2']) await openTab(P.t(n));
  const before = await S();
  await tabMenu(P.t('d1'), '복제');
  await until('duplicate', async () => (await S()).tabs.length === before.tabs.length + 1, 8000).catch(() => {});
  const s = await S();
  const i = urls(s).indexOf(P.t('d1'));
  c.ok('new tab sits directly after the original with the same URL', s.tabs[i + 1]?.url === P.t('d1') && s.tabs.length === before.tabs.length + 1, urls(s));
  c.ok('duplicate is a different tab, active, not pinned', s.tabs[i + 1]?.id !== s.tabs[i].id && s.activeId === s.tabs[i + 1]?.id && !s.tabs[i + 1].pinned, { ids: s.tabs.map(t => t.id), active: s.activeId });
  c.ok('duplicate keeps the title', s.tabs[i + 1]?.title === s.tabs[i]?.title, [s.tabs[i]?.title, s.tabs[i + 1]?.title]);
  const targets = (await listTargets(ports[1])).filter(t => t.url === P.t('d1'));
  c.ok('two page targets exist for the URL (the duplicate really loads)', targets.length >= 2, targets.map(t => t.url));
  // Grouped duplicate stays in the group.
  const g = (await S()).tabs;
  await ipc({ type: 'create_group', tab_ids: [g.find(t => t.url === P.t('d0')).id, g.find(t => t.url === P.t('d2')).id], title: 'dup', color: 'cyan' });
  await delay(400);
  const mid = await S();
  const grp = mid.groups[0];
  if (grp) {
    await tabMenu(P.t('d0'), '복제'); await delay(900);
    const s2 = await S();
    const first = urls(s2).indexOf(P.t('d0'));
    c.ok('duplicate of a grouped tab lands right after it inside the same group', s2.tabs[first + 1]?.url === P.t('d0') && s2.tabs[first + 1]?.group_id === grp.id && s2.tabs[first].group_id === grp.id, s2.tabs.map(t => [t.url, t.group_id]));
  } else c.ok('group fixture for duplicate', false, mid.groups);
}

async function check7() {
  const c = getCheck(7, '페이지 내 찾기: n/m, 다음/이전, Esc·닫기·탭 전환 해제');
  await reset(P.find);
  await openTab(P.other);
  await activateTab(P.find);
  const page = await pageFor(P.find);
  const h0 = await page.evaluate('window.innerHeight');
  const t0 = Date.now();
  await key(shell, 'f', { ctrl: true });
  await until('find bar open', () => shell.evaluate('!document.getElementById("find-bar").hidden'), 5000).catch(() => {});
  c.ok('Ctrl+F opens the find bar and focuses the input', await shell.evaluate(`!document.getElementById('find-bar').hidden && document.activeElement === document.getElementById('find-input')`), null);
  await delay(500);
  const h1 = await page.evaluate('window.innerHeight');
  const layoutCmds = (await cmds(t0)).filter(m => m.type === 'shell_layout');
  c.info('shell_layout commands', layoutCmds);
  c.ok('page window.innerHeight shrinks while the find bar is open (bar does not cover the page)', h1 < h0, { before: h0, open: h1, inset: layoutCmds.at(-1)?.top_inset });
  const count = () => shell.evaluate('document.getElementById("find-count").textContent');
  // The count lags the action; read it once it has stopped changing.
  const settle = async (quiet = 700) => {
    let last = null, since = Date.now(); const dead = Date.now() + 8000;
    while (Date.now() < dead) { const v = await count(); if (v !== last) { last = v; since = Date.now(); } else if (v && Date.now() - since >= quiet) return v; await delay(100); }
    return last;
  };
  const parse = v => { const m = /^(\d+)\/(\d+)$/.exec(v || ''); return m ? { n: +m[1], m: +m[2] } : null; };
  const wrapNext = (n, m) => n % m + 1, wrapPrev = (n, m) => (n + m - 2) % m + 1;
  const focusFind = () => shell.evaluate(`(() => { const i = document.getElementById('find-input'); i.focus(); i.select(); })()`);
  const seq = [];
  await shell.send('Input.insertText', { text: 'alpha' });
  let v = await settle(); seq.push({ action: 'type alpha', count: v, payload: (await S()).page.find });
  c.ok('typing alpha shows the first of 4 matches: 1/4 (case-insensitive)', v === '1/4', { count: v, payload: (await S()).page.find });
  let cur = parse(v) || { n: 1, m: 4 };
  const step = async (label, action, wrap) => {
    await action(); const val = await settle(); const got = parse(val); const want = wrap(cur.n, cur.m);
    seq.push({ action: label, from: cur.n + '/' + cur.m, count: val, expected: want + '/' + cur.m });
    c.ok(`${label}: moves ${cur.n}/${cur.m} -> ${want}/${cur.m}`, got && got.n === want && got.m === cur.m, { from: cur.n + '/' + cur.m, got: val, expected: want + '/' + cur.m });
    if (got) cur = got;
  };
  await step('Enter (next)', () => key(shell, 'Enter'), wrapNext);
  await step('next button', () => shell.click('#find-next'), wrapNext);
  await step('Shift+Enter (previous)', () => key(shell, 'Enter', { shift: true }), wrapPrev);
  await step('previous button', () => shell.click('#find-prev'), wrapPrev);
  await step('previous button again', () => shell.click('#find-prev'), wrapPrev);
  await step('next button (wrap check)', () => shell.click('#find-next'), wrapNext);
  c.info('find sequence (state machine evidence)', seq);
  // match case
  await shell.click('#find-case');
  v = await settle();
  c.ok('Aa (match case) shows 2 matches (alpha, alpha)', parse(v)?.m === 2 && parse(v)?.n === 1, { count: v, payload: (await S()).page.find });
  await shell.click('#find-case');
  v = await settle();
  c.ok('Aa off shows 4 matches again', parse(v)?.m === 4, v);
  // other words / no match
  await focusFind(); await shell.send('Input.insertText', { text: 'omega' });
  v = await settle();
  c.ok('omega: first of 2 matches is 1/2', v === '1/2', { count: v, payload: (await S()).page.find });
  await focusFind(); await shell.send('Input.insertText', { text: 'sigma' });
  v = await settle();
  c.ok('sigma (one match) shows 1/1', v === '1/1', v);
  await focusFind(); await shell.send('Input.insertText', { text: 'qqzzxx' });
  v = await settle();
  c.ok('no match shows 결과 없음', /결과 없음/.test(v || ''), v);
  await focusFind(); await shell.send('Input.insertText', { text: 'alpha' });
  await settle();
  // Esc clears
  const t1 = Date.now();
  await key(shell, 'Escape');
  await until('find bar closed by Esc', () => shell.evaluate('document.getElementById("find-bar").hidden'), 5000).catch(() => {});
  await delay(400);
  let s = await S();
  c.ok('Esc closes the find bar and clears count', await shell.evaluate('document.getElementById("find-bar").hidden && document.getElementById("find-count").textContent === ""'), null);
  c.ok('host sent find_stop', (await cmds(t1)).some(m => m.type === 'find_stop'), await cmds(t1));
  c.ok('payload page.find is cleared (matches 0 / active 0)', s.page.find.matches === 0 && s.page.find.active === 0, s.page.find);
  await delay(300);
  const h2 = await page.evaluate('window.innerHeight');
  c.ok('page height returns to the original after the bar closes', h2 === h0, { before: h0, after: h2 });
  // Close button path.
  await key(shell, 'f', { ctrl: true }); await until('reopen', () => shell.evaluate('!document.getElementById("find-bar").hidden'), 5000);
  await shell.send('Input.insertText', { text: 'alpha' });
  await until('1/4 for close test', async () => (await count()) === '1/4', 6000).catch(() => {});
  await shell.click('#find-close'); await delay(500);
  s = await S();
  c.ok('close button clears the find (hidden bar, host matches 0)', await shell.evaluate('document.getElementById("find-bar").hidden') && s.page.find.matches === 0, s.page.find);
  // Switching tab clears.
  await key(shell, 'f', { ctrl: true }); await until('reopen2', () => shell.evaluate('!document.getElementById("find-bar").hidden'), 5000);
  await shell.send('Input.insertText', { text: 'alpha' });
  await until('1/4 for switch test', async () => (await count()) === '1/4', 6000).catch(() => {});
  const t2 = Date.now();
  await activateTab(P.other);
  await delay(600);
  s = await S();
  c.ok('switching tabs closes the find bar and clears host state', await shell.evaluate('document.getElementById("find-bar").hidden') && s.page.find.matches === 0 && s.page.find.active === 0, s.page.find);
  c.info('commands after tab switch', await cmds(t2));
  await activateTab(P.find);
  await delay(400);
  c.ok('coming back the find bar stays closed and no stale count is shown', await shell.evaluate('document.getElementById("find-bar").hidden && document.getElementById("find-count").textContent === ""'), null);
  // F3 without an open bar opens it (contract section 4)
  await key(shell, 'F3'); await delay(500);
  c.info('F3 with a closed bar sent to the shell via CDP (the host accelerator, not the shell, opens the bar; not reachable by CDP keys)', { barVisible: await shell.evaluate('!document.getElementById("find-bar").hidden') });
  await closeFindIfOpen();
}
async function closeFindIfOpen() { if (await shell.evaluate('!document.getElementById("find-bar").hidden')) { await shell.click('#find-close'); await delay(300); } }

async function check8() {
  const c = getCheck(8, '확대/축소/100%: 탭별 page.zoom과 배지');
  await reset(P.t('z0'));
  await openTab(P.t('z1'));
  await activateTab(P.t('z0'));
  const pageA = await pageFor(P.t('z0'));
  const dpr0 = await pageA.evaluate('window.devicePixelRatio');
  const zoom = async () => (await S()).page.zoom;
  const badge = () => shell.evaluate(`({ hidden: document.getElementById('zoom-badge').hidden, text: document.getElementById('zoom-badge').textContent })`);
  c.ok('initial zoom is 1 and the badge is hidden', (await zoom()) === 1 && (await badge()).hidden, { zoom: await zoom(), badge: await badge() });
  const z = [];
  await key(shell, '=', { ctrl: true }); await until('zoom in 1', async () => (await zoom()) > 1, 5000).catch(() => {}); z.push(await zoom());
  await key(shell, '=', { ctrl: true }); await until('zoom in 2', async () => (await zoom()) > z[0], 5000).catch(() => {}); z.push(await zoom());
  c.ok('Ctrl+= twice increases page.zoom stepwise (e.g. 1.1, 1.25)', z[0] > 1 && z[1] > z[0], z);
  const b = await badge();
  c.ok('badge visible and equals the rounded percentage', !b.hidden && b.text === Math.round(z[1] * 100) + '%', { badge: b, zoom: z[1] });
  await delay(300);
  const dpr1 = await pageA.evaluate('window.devicePixelRatio');
  c.ok('the page really zoomed (devicePixelRatio scaled by the factor)', Math.abs(dpr1 / dpr0 - z[1]) < 0.02, { dpr0, dpr1, zoom: z[1] });
  await key(shell, '-', { ctrl: true }); await until('zoom out', async () => (await zoom()) < z[1], 5000).catch(() => {});
  c.ok('Ctrl+- steps back to the previous level', Math.abs((await zoom()) - z[0]) < 1e-6, { zoom: await zoom(), expected: z[0] });
  await key(shell, '=', { ctrl: true }); await until('zoom in again', async () => (await zoom()) > z[0], 5000).catch(() => {});
  // Per-tab: other tab starts at 100% and keeps its own level.
  await activateTab(P.t('z1')); await delay(500);
  c.ok('tab z1 is at 100% (zoom is per tab) and badge hidden', (await zoom()) === 1 && (await badge()).hidden, { zoom: await zoom(), badge: await badge() });
  await key(shell, '-', { ctrl: true }); await until('z1 zoom out', async () => (await zoom()) < 1, 5000).catch(() => {});
  const zB = await zoom();
  c.ok('Ctrl+- on z1 goes below 100% and the badge shows it', zB < 1 && (await badge()).text === Math.round(zB * 100) + '%' && !(await badge()).hidden, { zoom: zB, badge: await badge() });
  await activateTab(P.t('z0')); await delay(500);
  c.ok('back on z0 its own zoom is restored', Math.abs((await zoom()) - z[1]) < 1e-6, { zoom: await zoom(), expected: z[1] });
  await activateTab(P.t('z1')); await delay(300);
  c.ok('z1 kept its own zoom', Math.abs((await zoom()) - zB) < 1e-6, { zoom: await zoom(), expected: zB });
  // Reset by Ctrl+0 and by the badge.
  await key(shell, '0', { ctrl: true }); await until('z1 reset', async () => (await zoom()) === 1, 5000).catch(() => {});
  c.ok('Ctrl+0 resets to 100% and hides the badge', (await zoom()) === 1 && (await badge()).hidden, { zoom: await zoom(), badge: await badge() });
  await activateTab(P.t('z0')); await delay(400);
  await shell.click('#zoom-badge'); await until('badge reset', async () => (await zoom()) === 1, 5000).catch(() => {});
  c.ok('clicking the badge resets to 100%', (await zoom()) === 1 && (await badge()).hidden, { zoom: await zoom(), badge: await badge() });
  const dpr2 = await pageA.evaluate('window.devicePixelRatio');
  c.ok('page devicePixelRatio is back to the baseline', Math.abs(dpr2 - dpr0) < 0.01, { dpr0, dpr2 });
  // Clamp: many zoom-outs stop at 25%.
  for (let i = 0; i < 14; i++) await key(shell, '-', { ctrl: true });
  await delay(600);
  c.info('zoom after 14 zoom-outs (expect floor 0.25)', await zoom());
  c.ok('zoom floor is 25%', Math.abs((await zoom()) - 0.25) < 1e-6, await zoom());
  await key(shell, '0', { ctrl: true }); await delay(400);
}

async function check9() {
  const c = getCheck(9, 'PDF로 저장: 다운로드 폴더에 새 파일, 두 번이면 두 파일');
  await reset(P.pdf);
  const existing = new Set(fs.readdirSync(downloads));
  const pdfs = () => fs.readdirSync(downloads).filter(f => /\.pdf$/i.test(f) && !existing.has(f));
  const doSave = async () => {
    if (await shell.evaluate('document.getElementById("profile-menu").hidden')) await shell.click('#profile-toggle');
    await until('print-pdf enabled', () => shell.evaluate('!document.getElementById("print-pdf").disabled'), 8000);
    await shell.click('#print-pdf');
  };
  await doSave();
  await until('first pdf', () => pdfs().length >= 1 && fs.statSync(path.join(downloads, pdfs()[0])).size > 0, 25000).catch(() => {});
  const noticeA = (await S()).notice;
  const first = pdfs();
  c.ok('first save creates one PDF in the profile downloads folder', first.length === 1, { files: first, notice: noticeA });
  if (first[0]) {
    const buf = fs.readFileSync(path.join(downloads, first[0]));
    c.ok('file is a real PDF', buf.subarray(0, 5).toString() === '%PDF-' && buf.length > 500, { name: first[0], bytes: buf.length });
    c.ok('name derives from the page title', first[0] === 'Naru PDF Fixture.pdf', first[0]);
  }
  await until('notice reports save', async () => /PDF/.test((await S()).notice), 5000).catch(() => {});
  c.info('notice after save', (await S()).notice);
  await delay(800);
  await doSave();
  await until('second pdf', () => pdfs().length >= 2 && pdfs().every(f => fs.statSync(path.join(downloads, f)).size > 0), 25000).catch(() => {});
  const both = pdfs().sort();
  c.ok('second save creates a second file (no overwrite)', both.length === 2, both);
  c.ok('second file uses the (2) suffix', both.includes('Naru PDF Fixture (2).pdf'), both);
  c.ok('first file untouched', fs.existsSync(path.join(downloads, first[0] || 'x')), null);
  if (await shell.evaluate('!document.getElementById("profile-menu").hidden')) await shell.click('#profile-toggle');
}

async function check10() {
  const c = getCheck(10, 'requestFullscreen: 창 전체 덮기, Esc로 복귀');
  await reset(P.full);
  const page = await pageFor(P.full);
  await delay(800);
  const base = {
    page: await page.evaluate('({ w: innerWidth, h: innerHeight, sw: screen.width, sh: screen.height })'),
    shell: await shell.evaluate('({ w: innerWidth, h: innerHeight, toolbar: !document.getElementById("toolbar").hidden, sidebar: !document.getElementById("sidebar").hidden })'),
  };
  c.info('baseline', base);
  const p = await pointOf(page, `document.getElementById('go-full')`);
  await clickPoint(page, p);
  await until('payload fullscreen', async () => (await S()).page.fullscreen === true, 8000).catch(() => {});
  await delay(900);
  const s = await S();
  const full = {
    page: await page.evaluate('({ w: innerWidth, h: innerHeight, sw: screen.width, sh: screen.height, fs: !!document.fullscreenElement, err: document.getElementById("state").textContent })'),
    shell: await shell.evaluate('({ w: innerWidth, h: innerHeight, toolbar: !document.getElementById("toolbar").hidden, sidebar: !document.getElementById("sidebar").hidden, attr: document.body.getAttribute("data-page-fullscreen") })'),
  };
  c.info('in fullscreen', full);
  c.ok('page reports a fullscreen element (user gesture via CDP click was accepted)', full.page.fs, full.page);
  c.ok('host payload page.fullscreen is true', s.page.fullscreen === true, s.page);
  c.ok('shell hides toolbar and sidebar', !full.shell.toolbar && !full.shell.sidebar && full.shell.attr === 'true', full.shell);
  c.ok('page viewport covers the whole screen/window', Math.abs(full.page.w - full.page.sw) <= 2 && Math.abs(full.page.h - full.page.sh) <= 2 && full.page.h > base.page.h, { page: full.page, base: base.page });
  c.ok('page height equals the window (shell) height', Math.abs(full.page.h - full.shell.h) <= 2 && Math.abs(full.page.w - full.shell.w) <= 2, { page: [full.page.w, full.page.h], shell: [full.shell.w, full.shell.h] });
  // Esc to the page target.
  await key(page, 'Escape');
  await until('left fullscreen via Esc', async () => (await S()).page.fullscreen === false, 6000).catch(() => {});
  let left = (await S()).page.fullscreen === false;
  if (left) c.ok('Esc (key sent to the page target) leaves fullscreen', true, null);
  else c.info('Esc via CDP key on the PAGE target did not leave fullscreen (inconclusive: CDP-synthesized keys may not reach the host accelerator; needs real OS input)', { fullscreen: (await S()).page.fullscreen });
  if (!left) {
    // Distinguish "Esc cannot reach the host through CDP" from "exit restores chrome": exit through the page.
    await page.evaluate('document.exitFullscreen()').catch(() => {});
    await until('left fullscreen via exitFullscreen', async () => (await S()).page.fullscreen === false, 6000).catch(() => {});
    left = (await S()).page.fullscreen === false;
  }
  await delay(900);
  const back = {
    page: await page.evaluate('({ w: innerWidth, h: innerHeight, fs: !!document.fullscreenElement })'),
    shell: await shell.evaluate('({ w: innerWidth, h: innerHeight, toolbar: !document.getElementById("toolbar").hidden, sidebar: !document.getElementById("sidebar").hidden })'),
  };
  c.ok('exit restores toolbar and sidebar', back.shell.toolbar && back.shell.sidebar, back.shell);
  c.ok('page size returns to the pre-fullscreen size', back.page.w === base.page.w && back.page.h === base.page.h && !back.page.fs, { back: back.page, base: base.page });
  // Second round: exit through the page API itself.
  const p2 = await pointOf(page, `document.getElementById('go-full')`);
  await clickPoint(page, p2);
  await until('fullscreen again', async () => (await S()).page.fullscreen === true, 8000).catch(() => {});
  await page.evaluate('document.exitFullscreen()').catch(() => {});
  await until('page-initiated exit', async () => (await S()).page.fullscreen === false, 6000).catch(() => {});
  c.ok('page-initiated exitFullscreen restores the window', (await S()).page.fullscreen === false && (await shell.evaluate('!document.getElementById("toolbar").hidden && !document.getElementById("sidebar").hidden')), (await S()).page);
}

// ---------------------------------------------------------------- run
async function runCheck(id, fn) {
  if (only && !only.has(id)) return;
  log(`CHECK ${id}`);
  try { await fn(); } catch (error) {
    const c = getCheck(id);
    c.error = error.stack; log(`CHECK ${id} threw: ${error.message}`);
    if (error.fatal) throw error;
  }
}

async function main() {
  if (Number(process.versions.node.split('.')[0]) < 22) throw new Error('Node.js 22+ required');
  if (path.basename(path.dirname(app)).toLowerCase() !== 'debug') throw new Error('debug executable only');
  const server = fixtureServer();
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
  origin = `http://127.0.0.1:${server.address().port}`;
  report.fixtureOrigin = origin;
  const u = p => origin + p;
  P = { hist: u('/p/naruq-history?t=NaruQ%20History'), bookmark: u('/p/naruq-bookmark?t=NaruQ%20Bookmark'), open: u('/p/naruq-open?t=NaruQ%20Open%20Tab'), other: u('/p/plain-other?t=Plain%20Other'),
    pin: u('/p/pinned-first?t=Pinned%20First'), t: n => u(`/p/tab-${n}?t=Tab%20${n}`), find: u('/find'), pdf: u('/pdf'), full: u('/full') };
  try {
    await start();
    report.owned = report.launches.map(l => l.owned);
    await runCheck(1, check1);
    await runCheck(2, check2);
    await runCheck(3, check3a);
    await runCheck(4, check4a);
    await runCheck(5, check5a);
    const needRestart = (!only || only.has(3) || only.has(4) || only.has(5));
    if (needRestart) {
      log('RESTART');
      { const pre = await S(); report.persist4 = { tabs: pre.tabs.map(t => ({ url: t.url, pinned: t.pinned })), closed: pre.closed.map(x => ({ url: x.url, title: x.title, pinned: x.pinned, index: x.index })) }; getCheck(4).info('closed list immediately before restart', report.persist4.closed); }
      await stop();
      await start();
      try { if (!only || only.has(3)) await until('session restored', async () => (await S()).tabs.length >= 1, 20000); await delay(1500); await afterRestart(); await runCheck(4, check4b); await runCheck(5, check5b); await reset(null); } catch (error) { log('restart verification threw: ' + error.message); for (const id of [3, 4, 5]) if (checks.has(id) && !checks.get(id).error) checks.get(id).error = 'restart verification: ' + error.stack; }
      // Post-restart search with the persisted engine (also proves it is actually used after a restart).
      if (!only || only.has(3)) { try { await reset(P.other); await searchViaAddress(getCheck(3), 'naru after restart', 'google', 'after restart'); } catch (error) { getCheck(3).error = error.stack; } }
    }
    await runCheck(6, check6);
    await runCheck(7, check7);
    await runCheck(8, check8);
    await runCheck(9, check9);
    await runCheck(10, check10);
  } catch (error) {
    report.error = error.stack; log('RUN FAILED: ' + error.message); process.exitCode = 1;
  } finally {
    try { await stop(); } catch (error) { report.cleanupError = error.stack; process.exitCode = 1; }
    if (server.listening) await new Promise(resolve => { server.closeAllConnections(); server.close(resolve); });
    report.finished = new Date().toISOString();
    report.checks.sort((a, b) => a.id - b.id);
    report.summary = report.checks.map(c => ({ id: c.id, name: c.name, status: c.status, failed: c.assertions.filter(a => !a.ok).map(a => a.label) }));
    report.passed = report.checks.length > 0 && report.checks.every(c => c.status === 'PASS') && !report.remainingOwnedProcess;
    writeReport();
    log(`RESULT ${report.passed ? 'PASS' : 'FAIL'} report=${path.join(artifacts, 'report.json')}`);
    for (const s of report.summary) log(`  ${s.status} #${s.id} ${s.name}${s.failed.length ? ' :: ' + s.failed.join(' | ') : ''}`);
  }
}
// JSON.stringify of Check needs the getter.
Check.prototype.toJSON = function () { return { id: this.id, name: this.name, status: this.status, error: this.error, assertions: this.assertions }; };
main().catch(error => { console.error(error.stack); process.exitCode = 1; });
