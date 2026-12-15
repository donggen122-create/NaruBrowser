'use strict';

// Explicitly online smoke test, never uses the user's account or real profile.
// node tests/cef-inline-netflix-live.cjs <debug naru-cef.exe>
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const H = require('./helpers/cef-cdp.cjs');

async function start(exe, base, restore) {
  const socket = net.createServer();
  await new Promise(resolve => socket.listen(0, '127.0.0.1', resolve));
  const port = socket.address().port;
  await new Promise(resolve => socket.close(resolve));
  const folder = path.join(base, 'profile');
  const args = ['--profile=' + folder, '--naru-debug-port=' + port, '--disable-background-networking'];
  if (!restore) args.push('--url=https://www.netflix.com/kr/');
  const child = H.spawnApp(exe, args, { cwd: path.dirname(exe), stdio: 'ignore',
    env: { ...process.env, TMP: base, TEMP: base, NARU_NATIVE_CHROME: '0' } });
  let top;
  const hostLog = () => fs.readFileSync(path.join(folder, 'naru-host.log'), 'utf8');
  try {
    const target = await H.until('topbar', async () => (await H.listTargets(port)).find(t => t.url.includes('pane=topbar')));
    top = await H.Cdp.connect(target.webSocketDebuggerUrl, port);
    const state = () => top.evaluate('naruApi("GET","/v1/frame").then(r => r.json.window)');
    const ready = async () => {
      const w = await state(), t = w.tabs.find(t => t.id === w.active_tab_id);
      return w.inlineMediaActive && t && !t.loading && t.url.startsWith('https://www.netflix.com/') &&
        /Netflix|넷플릭스/i.test(t.title) && t.title !== '넷플릭스' && w;
    };
    const win = await H.until('Netflix public home in a regular tab', ready, 22500);
    assert.equal(win.tabs.length, 1);
    assert.equal(await top.evaluate('document.querySelector("[data-role=frame-inline-badge]").getBoundingClientRect().width > 0'), true);
    await top.click('[data-role=frame-reload]');
    await H.delay(500);
    const refreshed = await H.until('reload protected tab', ready);
    assert.equal(refreshed.active_tab_id, win.active_tab_id);
    top.close();
    top = null;
    await H.browserClose(port);
    await H.until('shutdown', () => child.exitCode !== null, 9000);
    assert.equal(child.exitCode, 0);
    const log = hostLog();
    assert.doesNotMatch(log, /media: (isolated WebView2 window ready|inline runtime unavailable)/);
    const session = JSON.parse(fs.readFileSync(path.join(folder, 'naru', 'frame-session.json'), 'utf8'));
    assert.ok(JSON.stringify(session).includes('https://www.netflix.com/'));
    assert.ok(!JSON.stringify(session).includes('about:blank#naru-media-'));
    console.log(JSON.stringify({ startup: restore ? 'restored' : 'from-url', sameTab: true, titleLoaded: true,
      tabCount: win.tabs.length, reload: true, canonicalSavedAddress: true }));
  } catch (error) {
    if (top) {
      const snapshot = await top.evaluate('naruApi("GET","/v1/frame").then(r=>r.json.window)').catch(() => null);
      if (snapshot) console.error({count: snapshot.tabs.length, inline: snapshot.inlineMediaActive,
        netflix: snapshot.tabs.some(t => t.url.startsWith('https://www.netflix.com/')), loading: snapshot.tabs[0]?.loading });
    }
    if (fs.existsSync(path.join(folder, 'naru-host.log'))) {
      console.error(hostLog().split(/\r?\n/).filter(l => /^media:|^session:|^frame: created|^clean shutdown/.test(l)).slice(-10));
    }
    throw error;
  } finally {
    top?.close();
    if (child.exitCode === null) {
      await H.browserClose(port).catch(() => {});
      await H.until('exit', () => child.exitCode !== null, 8000).catch(() => child.kill());
    }
  }
}

async function run(exe) {
  assert.ok(process.platform === 'win32' && exe && fs.existsSync(exe));
  const temp = path.resolve(process.env.LOCALAPPDATA, 'Temp');
  const dir = fs.mkdtempSync(path.join(temp, 'naru-inline-check-'));
  try {
    await start(path.resolve(exe), dir, false);
    await H.delay(1200);
    await start(path.resolve(exe), dir, true);
  } finally {
    if (path.dirname(dir) === temp && /^naru-inline-check-[a-zA-Z0-9]{6}$/.test(path.basename(dir)) &&
        !fs.lstatSync(dir).isSymbolicLink()) {
      await H.delay(1200);
      await fs.promises.rm(dir, {recursive: true, force: true, maxRetries: 5, retryDelay: 450});
    }
  }
}
if (require.main === module) run(process.argv[2]).catch(e => { console.error(e.message); process.exitCode = 1; });
