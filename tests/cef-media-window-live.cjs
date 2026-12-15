'use strict';

// Windows debug host, isolated profile. No account or paid content. The optional
// --widevine-demo uses the public Shaka Player "Angel One" test and license server.
// Usage: node tests/cef-media-window-live.cjs <debug naru-cef.exe> [--inline] [--widevine-demo] [--netflix-entry]
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');

const formats = [
  ['h264.mp4', 'video/mp4', 'libx264'],
  ['hevc.mp4', 'video/mp4', 'libx265'],
  ['aac.m4a', 'audio/mp4', 'aac'],
  ['vp9.webm', 'video/webm', 'libvpx-vp9'],
  ['opus.ogg', 'audio/ogg', 'libopus'],
];

function makeSamples(dir) {
  const samples = new Map();
  for (const [file, mime, encoder] of formats) {
    const video = mime.startsWith('video/');
    const input = video ? 'testsrc2=size=160x96:rate=12:duration=1' : 'sine=frequency=440:sample_rate=48000:duration=1';
    const flags = encoder === 'libx265' ? ['-x265-params', 'pools=1:log-level=error', '-tag:v', 'hvc1'] : [];
    const target = path.join(dir, file);
    execFileSync('ffmpeg.exe', ['-nostdin', '-loglevel', 'error', '-f', 'lavfi', '-i', input,
      video ? '-c:v' : '-c:a', encoder, ...flags, '-threads', '1', target], { windowsHide: true, timeout: 15000 });
    samples.set(file, { mime, data: fs.readFileSync(target) });
  }
  return samples;
}

// Executed by the local test page. No test script or custom bridge in the product.
async function playback(files, online) {
  const result = { clips: {} };
  document.title = 'Naru in-tab test';
  document.addEventListener('visibilitychange', () => fetch('visibility', {
    method: 'POST', body: document.visibilityState,
  }).catch(() => {}));
  const video = document.createElement('video');
  video.muted = true;
  video.playsInline = true;
  document.body.appendChild(video);
  for (const file of files) {
    try {
      video.src = file;
      await video.play();
      await new Promise(resolve => setTimeout(resolve, 350));
      result.clips[file] = video.currentTime > 0 && (file.endsWith('.ogg') || file.endsWith('.m4a') || video.videoWidth > 0);
    } catch (error) {
      result.clips[file] = error.name;
    }
    video.pause();
  }
  video.removeAttribute('src');
  video.load();
  if (online) {
    const drm = result.widevine = { encrypted: false };
    video.addEventListener('encrypted', () => { drm.encrypted = true; });
    try {
      shaka.polyfill.installAll();
      const player = new shaka.Player();
      await player.attach(video);
      player.configure({
        drm: { servers: { 'com.widevine.alpha': 'https://proxy.uat.widevine.com/proxy' } },
        abr: { enabled: false, defaultBandwidthEstimate: 500000 },
        streaming: { bufferingGoal: 6 },
      });
      await player.load('https://storage.googleapis.com/shaka-demo-assets/angel-one-widevine/dash.mpd');
      drm.system = player.getKeySystem?.() || player.keySystem?.() || player.getDrmInfo?.()?.keySystem;
      await video.play();
      const startFrames = video.getVideoPlaybackQuality().totalVideoFrames;
      await new Promise(resolve => setTimeout(resolve, 2400));
      drm.seconds = Number(video.currentTime.toFixed(2));
      drm.frames = video.getVideoPlaybackQuality().totalVideoFrames - startFrames;
      drm.mediaKeys = !!video.mediaKeys;
      video.pause();
      await player.destroy();
    } catch (error) {
      drm.error = error.code || error.name;
    }
  }
  result.viewport = { width: innerWidth, height: innerHeight, state: document.visibilityState };
  await fetch('result', { method: 'POST', body: JSON.stringify(result) });
}

async function exercise(exe, online, inline, netflix) {
  assert.ok(process.platform === 'win32' && exe && fs.existsSync(exe), 'Pass the Windows debug naru-cef.exe');
  const temp = path.resolve(process.env.LOCALAPPDATA, 'Temp');
  const tmp = fs.mkdtempSync(path.join(temp, 'naru-media-smoke-'));
  const profile = path.join(tmp, 'profile');
  const prefix = '/' + randomUUID() + '/';
  const script = online ? '<script src="https://cdn.jsdelivr.net/npm/shaka-player@4.16.59/dist/shaka-player.compiled.js" ' +
    'integrity="sha384-EaJHNtBcQ0yfeVOshFDLwFyK9TicgEwrJLNuBUZxtrYMRGmCYBYbf9i3DYcQAzxe" crossorigin="anonymous"></script>' : '';
  const visibility = [];
  let child, top, port, samples, report;
  const server = http.createServer((req, res) => {
    if (!req.url.startsWith(prefix)) return res.writeHead(404).end();
    const slug = req.url.slice(prefix.length);
    if (slug === 'ordinary' || slug === 'exit') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      return res.end('<title>Ordinary CEF tab</title>Ready');
    }
    if (!slug) {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      if (!req.headers['user-agent']?.includes('Edg/')) return res.end('<title>Naru test</title>Ready');
      const files = JSON.stringify([...samples.keys()]);
      return res.end('<!doctype html><body>' + script + '<script>(' + playback.toString() + ')(' + files + ',' + online + ')</script>');
    }
    if (slug === 'result' && req.method === 'POST') {
      let body = '';
      req.on('data', data => { if (body.length < 4096) body += data; });
      req.on('end', () => { report = body; res.end('ok'); });
      return;
    }
    if (slug === 'visibility' && req.method === 'POST') {
      req.on('data', d => { if (visibility.length < 30) visibility.push(d.toString()); });
      req.on('end', () => res.end('ok'));
      return;
    }
    const item = samples.get(slug);
    if (!item) return res.writeHead(404).end();
    const { data, mime } = item;
    const range = (req.headers.range || '').match(/^bytes=(\d+)-(\d*)$/);
    const a = range ? +range[1] : 0;
    const b = range?.[2] ? Math.min(+range[2], data.length - 1) : data.length - 1;
    if (a > b) return res.writeHead(416).end();
    res.writeHead(range ? 206 : 200, { 'Content-Type': mime, 'Content-Length': b - a + 1, 'Accept-Ranges': 'bytes',
      ...(range ? { 'Content-Range': 'bytes ' + a + '-' + b + '/' + data.length } : {}) });
    res.end(data.subarray(a, b + 1));
  });
  try {
    samples = makeSamples(tmp);
    const reserve = http.createServer();
    await new Promise(resolve => reserve.listen(0, '127.0.0.1', resolve));
    port = reserve.address().port;
    await new Promise(resolve => reserve.close(resolve));
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const url = 'http://127.0.0.1:' + server.address().port + prefix;
    child = H.spawnApp(path.resolve(exe), ['--profile=' + profile, '--naru-debug-port=' + port,
      '--url=' + url, '--disable-background-networking'], { cwd: path.dirname(path.resolve(exe)), stdio: 'ignore',
      env: { ...process.env, TMP: tmp, TEMP: tmp, NARU_NATIVE_CHROME: '0' } });
    const target = await H.until('toolbar', async () => (await H.listTargets(port)).find(t => t.url.includes('pane=topbar') && t.webSocketDebuggerUrl));
    top = await H.Cdp.connect(target.webSocketDebuggerUrl, port);
    const inlineActive = () => top.evaluate('document.querySelector("[data-role=frame-inline-badge]")?.hidden === false');
    const state = () => top.evaluate('naruApi("GET","/v1/frame").then(r=>r.json.window)');
    const post = async body => {
      const response = await top.evaluate('naruApi("POST","/v1/frame",' + JSON.stringify(body) + ')');
      assert.equal(response.status, 200, body.action);
    };
    await H.until('media action', () => top.evaluate('document.querySelector("[data-role=frame-open-media]")?.disabled === false && !document.querySelector("[data-role=frame-open-media]").hidden'));
    assert.equal(fs.existsSync(path.join(profile, 'naru', 'media-webview2')), false);
    const initial = await state();
    await top.click('[data-role=frame-overflow-btn]');
    await top.click(inline ? '[data-role=frame-inline-media]' : '[data-role=frame-open-media]');
    if (inline) await H.until('inline mode indicator', inlineActive, 10000);
    const result = JSON.parse(await H.until('video playback', () => report, online ? 52000 : 20000));
    console.log(JSON.stringify(result));
    for (const [file] of formats) {
      if (file === 'hevc.mp4' && result.clips[file] !== true) continue; // Device codec varies.
      assert.equal(result.clips[file], true, file);
    }
    if (online) {
      assert.ok(result.widevine.encrypted && result.widevine.mediaKeys && result.widevine.system === 'com.widevine.alpha');
      assert.ok(result.widevine.frames > 0 && result.widevine.seconds > 0.8);
    }
    if (inline) {
      assert.ok(await inlineActive());
      assert.ok(result.viewport.width > 300 && result.viewport.height > 200);
      assert.equal(result.viewport.state, 'visible');
      const w = await state();
      const id = w.active_tab_id;
      assert.equal(id, initial.active_tab_id);
      assert.equal(w.tabs.length, initial.tabs.length);
      assert.equal(w.tabs.find(t => t.id === id)?.url, url);
      assert.equal(w.tabs.find(t => t.id === id)?.title, 'Naru in-tab test');
      const targets = await H.listTargets(port);
      assert.equal(targets.filter(t => t.url.includes('pane=topbar')).length, 1);
      assert.ok(targets.some(t => t.url.startsWith('about:blank#naru-media-')));
      visibility.length = 0;
      await post({ action: 'create_tab', url: url + 'ordinary' });
      const other = await H.until('switch to ordinary tab', async () => {
        const w = await state();
        return !w.inlineMediaActive && w.active_tab_id !== id && w.active_tab_id;
      });
      await H.until('hide inline surface', () => visibility.includes('hidden'), 5000);
      await post({ action: 'activate_tab', tab_id: id });
      await H.until('restore inline surface', () => visibility.at(-1) === 'visible', 5000);
      assert.ok(await inlineActive());
      await post({ action: 'close_tab', tab_id: other });
      await top.click('[data-role=frame-back]');
      await H.until('return to CEF', async () => {
        const win = await state();
        return !win.inlineMediaActive && win.active_tab_id === id && win.tabs[0].can_go_forward;
      });
      await top.click('[data-role=frame-forward]');
      await H.until('restore media on forward', inlineActive);
      console.log(JSON.stringify({ sameTab: true, visibility, history: true }));
      if (netflix) {
        await post({ action: 'navigate', url: 'https://www.netflix.com/kr/' });
        let lastEntry = '';
        await H.until('Netflix start page in current tab', async () => {
          const win = await state(), current = win.tabs.find(t => t.id === id);
          const entry = JSON.stringify({ inline: win.inlineMediaActive, same: win.active_tab_id === id,
            site: current.url.startsWith('https://www.netflix.com/'), loading: current.loading,
            localized: /넷플릭스/.test(current.title), brand: /netflix/i.test(current.title),
            titleLength: current.title.length });
          if (lastEntry !== entry) console.log(lastEntry = entry);
          return win.active_tab_id === id && win.inlineMediaActive && !current.loading &&
            current.url.startsWith('https://www.netflix.com/') && /netflix|넷플릭스/i.test(current.title) &&
            current.title !== '넷플릭스';
        }, 25000);
        console.log(JSON.stringify({ netflixPublicPage: true, automatic: true }));
      }
      await post({ action: 'navigate', url: url + 'exit' });
      let lastExit = '';
      await H.until('clean exit to normal site', async () => {
        const win = await state();
        const tab = win.tabs.find(t => t.id === id);
        const exit = JSON.stringify({ inline: win.inlineMediaActive, same: win.active_tab_id === id,
          exit: tab?.url === url + 'exit', ordinary: tab?.title === 'Ordinary CEF tab' });
        if (lastExit !== exit) console.log(lastExit = exit);
        return !win.inlineMediaActive && win.active_tab_id === id && tab?.url === url + 'exit' && tab.title === 'Ordinary CEF tab';
      });
    }
    top.close();
    top = null;
    await H.browserClose(port);
    await H.until('shutdown', () => child.exitCode !== null, 9000);
    assert.equal(child.exitCode, 0);
    const logs = fs.readFileSync(path.join(profile, 'naru-host.log'), 'utf8');
    if (inline) {
      assert.match(logs, /media: inline controller ready[\s\S]+media: inline controller detached[\s\S]+clean shutdown/);
      assert.doesNotMatch(logs, /media: isolated WebView2 window ready/);
    } else {
      assert.match(logs, /media: window closed[\s\S]+clean shutdown/);
    }
  } catch (error) {
    const log = path.join(profile, 'naru-host.log');
    if (fs.existsSync(log)) console.error(fs.readFileSync(log, 'utf8').split(/\r?\n/).filter(l => /^media:|^frame: created|^clean shutdown/.test(l)).slice(-9));
    throw error;
  } finally {
    top?.close();
    server.close();
    server.closeAllConnections();
    if (child?.exitCode === null) {
      await H.browserClose(port).catch(() => {});
      await H.until('exit', () => child.exitCode !== null, 6000).catch(() => child.kill());
    }
    if (child?.exitCode !== null && path.dirname(tmp) === temp && /^naru-media-smoke-[A-Za-z0-9]+$/.test(path.basename(tmp))
        && !fs.lstatSync(tmp).isSymbolicLink()) {
      // Evergreen can still be flushing its isolated cache after the host exits.
      await H.delay(950);
      await fs.promises.rm(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 450 });
    }
  }
}

if (require.main === module) exercise(process.argv[2], process.argv.includes('--widevine-demo'), process.argv.includes('--inline'), process.argv.includes('--netflix-entry')).catch(error => {
  console.error(error.message);
  process.exitCode = 1;
});
