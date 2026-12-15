'use strict';

// Run with a debug bundle and a fresh, hidden CEF desktop. Only loopback fixtures.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');

function listen(server) {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(server.address().port));
  });
}

async function exercise(exe) {
  assert.ok(fs.existsSync(exe), 'Provide the path to the debug naru-cef.exe');
  const reserve = http.createServer();
  const port = await listen(reserve);
  await new Promise(resolve => reserve.close(resolve));
  const server = http.createServer((req, res) => {
    res.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Content-Security-Policy': "default-src 'none'; frame-src 'self'",
      'Cache-Control': 'no-store',
    });
    res.end('<!doctype html><title>Editor</title><textarea></textarea><iframe srcdoc="<div contenteditable>edit</div>"></iframe>');
  });
  const origin = 'http://127.0.0.1:' + await listen(server);
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'naru-edit-guard-'));
  const profile = path.join(temp, 'profile');
  fs.mkdirSync(profile);
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--disable-background-networking'],
    { cwd: path.dirname(exe), stdio: 'ignore', env: { ...process.env, NARU_NATIVE_CHROME: '0' } });
  const clients = [];
  const attach = async (part) => H.until('target ' + part, async () => {
    const target = (await H.listTargets(port)).find(t => t.webSocketDebuggerUrl && t.url.includes(part));
    if (!target) return null;
    const cdp = await H.Cdp.connect(target.webSocketDebuggerUrl, port);
    clients.push(cdp);
    return cdp;
  });
  try {
    const side = await attach('pane=sidebar');
    await H.until('sidebar mounted', () => side.evaluate('!!document.querySelector("[data-role=frame-memory-sweep]")'));
    const post = async body => {
      const result = await side.evaluate('naruApi("POST","/v1/frame",' + JSON.stringify(body) + ')');
      assert.equal(result.status, 200, body.action);
    };
    const state = () => side.evaluate('naruApi("GET","/v1/frame").then(r => r.json.window)');
    const open = async name => {
      const url = origin + '/' + name;
      await post({ action: 'create_tab', url });
      const tab = await H.until('active ' + name, async () => {
        const w = await state();
        return w.tabs.find(t => t.id === w.active_tab_id && t.url === url);
      });
      const page = await attach(url);
      await H.until('editor ready', () => page.evaluate('document.readyState === "complete" && !!document.querySelector("textarea")'));
      return { page, id: tab.id };
    };
    const main = await open('main');
    await main.page.evaluate('document.querySelector("textarea").focus()');
    await main.page.send('Input.insertText', { text: '한글' });
    assert.equal(await main.page.evaluate('document.querySelector("textarea").value.length'), 2);
    const embedded = await open('embedded');
    await embedded.page.evaluate('document.querySelector("iframe").contentDocument.querySelector("div").focus()');
    await embedded.page.send('Input.insertText', { text: 'X' });
    assert.equal(await embedded.page.evaluate('document.querySelector("iframe").contentDocument.querySelector("div").textContent.length'), 5);
    const clean = await open('clean');
    await clean.page.evaluate('document.querySelector("textarea").dispatchEvent(new Event("input",{bubbles:true}))');
    clean.page.close();
    const active = await open('active');
    await post({ action: 'sleep_tab', tab_id: main.id });
    await side.click('[data-role="frame-memory-sweep"]');
    const result = await H.until('sleep feedback', () => side.evaluate(
      '(() => {const b=document.querySelector("[data-role=frame-memory-sweep]"); return !b.disabled && document.querySelector("[data-role=frame-memory-result]").textContent;})()'
    ));
    const snapshot = await state();
    const sleeping = id => Boolean(snapshot.tabs.find(t => t.id === id)?.sleeping);
    assert.deepEqual([main, embedded, clean, active].map(t => sleeping(t.id)), [false, false, true, false]);
    assert.match(result, /1개 탭 절전/);
    assert.equal(await main.page.evaluate('document.querySelector("textarea").value.length'), 2);
    await side.click('[data-role="frame-memory-preset-btn"]');
    const summary = await H.until('memory metrics', () => side.evaluate(
      '(() => {const s=document.querySelector("[data-role=frame-memory-summary]").textContent;return s.includes("커밋") && s;})()'
    ));
    console.log(result, summary.replaceAll('\n', ' / '));
    if (process.env.NARU_UI_PREVIEW_DIR) {
      const dest = process.env.NARU_UI_PREVIEW_DIR;
      fs.writeFileSync(path.join(dest, 'sidebar.png'), await H.screenshot(side));
      await post({ action: 'activate_tab', tab_id: snapshot.tabs[0].id });
      const start = await attach('/newtab.html');
      await H.until('new tab', () => start.evaluate('!!document.querySelector(".start-brand-wrap")'));
      for (const width of [860, 380]) {
        await start.send('Emulation.setDeviceMetricsOverride', { width, height: 690, deviceScaleFactor: 1, mobile: false });
        await H.delay(150);
        assert.ok(await start.evaluate('document.querySelector(".start-input").getBoundingClientRect().width > 160'));
        fs.writeFileSync(path.join(dest, 'newtab-' + width + '.png'), await H.screenshot(start));
      }
    }
    // A new document replaces the dirty state; an untouched page is discardable again.
    await post({ action: 'activate_tab', tab_id: main.id });
    await H.until('edited tab active', async () => (await state()).active_tab_id === main.id);
    await post({ action: 'navigate', url: origin + '/fresh' });
    await H.until('new document', () => main.page.evaluate('location.pathname === "/fresh" && document.readyState === "complete"'));
    await post({ action: 'activate_tab', tab_id: active.id });
    await H.until('clean tab background', async () => (await state()).active_tab_id === active.id);
    await post({ action: 'sleep_tab', tab_id: main.id });
    await H.until('discard after navigation', async () => (await state()).tabs.some(t => t.id === main.id && t.sleeping));
    console.log('PASS: trusted edits, iframe, synthetic input, immediate discard and navigation reset');
  } finally {
    clients.forEach(c => c.close());
    if (child.exitCode === null) await H.browserClose(port).catch(() => {});
    await H.until('close', () => child.exitCode !== null, 7000).catch(() => child.kill());
    server.close();
    if (child.exitCode !== null && path.dirname(temp) === path.resolve(os.tmpdir()) &&
        /^naru-edit-guard-[a-zA-Z0-9]+$/.test(path.basename(temp)) && !fs.lstatSync(temp).isSymbolicLink()) {
      fs.rmSync(temp, { recursive: true, force: true, maxRetries: 3 });
    }
  }
}

exercise(path.resolve(process.argv[2] || 'target/cef/bundle/naru-cef/naru-cef.exe'))
  .catch(error => { console.error(error); process.exitCode = 1; });
