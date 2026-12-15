'use strict';

// Phase 2~7 + v1.6.0-dev Real-Window & Server Live E2E Verification Suite.
// Runs real `target/cef/bundle/naru-cef/naru-cef.exe` on hidden Windows desktop via CDP
// and real `naru-server.exe` on loopback NTFS storage, verifying:
//   1. Reader Mode (article extraction, XSS/CSP isolation, clean exit)
//   2. Custom Search Engine CRUD & Omnibox `!bang` preview badge
//   3. Named Workspace Sessions (save, disk persistence, list, rename, restore, delete)
//   4. Tab Sleep & Restart Lazy Restore + Wake restoration
//   5. MV3 Third-Party Extension unpacked install, toolbar pin/unpin, remove
//   6. Real `naru-server.exe` Slack / Discord / Telegram signed webhook ingress (+ 401/replay checks)
//      and optional env-var opt-in live outbound webhook checks.

const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { spawn, spawnSync } = require('node:child_process');
const { once } = require('node:events');
const H = require('./helpers/cef-cdp.cjs');

const { CheckFailure, check, until, delay } = H;
const EXTENSION_ID = 'gpeoaafiehpfjmacmkloaghjnndnfjok';
const SHELL_ORIGIN = 'chrome-extension://' + EXTENSION_ID;
const SERVER_EXE_DEFAULT = 'C:\\ProgramData\\NaruBuild-c74faa0572ec\\a05d47cc8fd1\\release\\naru-server.exe';

function reservePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.once('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const port = srv.address().port;
      srv.close(() => resolve(port));
    });
  });
}

async function attachAny(port, predicate, label, timeout = 20_000) {
  let lastTargets = [];
  try {
    return await until(label, async () => {
      const targets = await H.listTargets(port);
      lastTargets = targets.map(t => ({ type: t.type, url: t.url, ws: Boolean(t.webSocketDebuggerUrl) }));
      const target = targets.find(item => item.webSocketDebuggerUrl && predicate(item));
      return target ? { target, cdp: await H.Cdp.connect(target.webSocketDebuggerUrl, port) } : null;
    }, timeout);
  } catch (err) {
    throw new CheckFailure(`${err.message} | targets=${JSON.stringify(lastTargets)}`);
  }
}

function makeSecretBase64Url() {
  return crypto.randomBytes(32).toString('base64url');
}

async function clickChromeControl(cdp, selector) {
  try {
    await cdp.click(selector);
  } catch (err) {
    if (!/Pointer would not hit element/.test(String(err && err.message))) throw err;
    const ok = await cdp.evaluate(`(() => {
      const e = document.querySelector(${JSON.stringify(selector)});
      if (!e || e.disabled) return false;
      e.click();
      return true;
    })()`, { gesture: true });
    check(ok, 'Chrome control click failed for ' + selector);
  }
}

async function ensureOverflowBar(cdp, wantOpen) {
  const isHidden = () => cdp.evaluate(`(() => {
    const bar = document.querySelector('[data-role="frame-overflow-bar"]');
    return !bar || bar.hidden;
  })()`);
  const hiddenNow = await isHidden();
  if (wantOpen && hiddenNow) {
    await clickChromeControl(cdp, '[data-role="frame-overflow-btn"]');
    await until('Overflow bar opened', async () => !(await isHidden()), 5_000, 100);
  } else if (!wantOpen && !hiddenNow) {
    await clickChromeControl(cdp, '[data-role="frame-overflow-close"]');
    await until('Overflow bar closed', isHidden, 5_000, 100);
  }
}

async function setChromeInput(cdp, selector, text) {
  const ok = await cdp.evaluate(`(() => {
    const e = document.querySelector(${JSON.stringify(selector)});
    if (!e) return false;
    e.focus();
    e.value = ${JSON.stringify(text)};
    e.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  })()`, { gesture: true });
  check(ok, 'Chrome input update failed for ' + selector);
}

function hmacSha256Hex(keyBuf, dataBuf) {
  return crypto.createHmac('sha256', keyBuf).update(dataBuf).digest('hex');
}

async function startFixtureServer() {
  const hits = new Map();
  const articleHtml = `<!doctype html>
<html lang="ko">
<head><meta charset="utf-8"><title>Naru Article E2E</title></head>
<body>
  <header><nav><a href="/nav">Menu Home</a></nav></header>
  <main>
    <article>
      <h1>나루 리더 모드 실창 검증 기사 제목</h1>
      <p>이 문단은 나루 브라우저의 무크레이트 순수 Rust 리더 모드가 실제 CEF 웹 탭에서 본문을 정확히 추출하고 스크립트를 차단하는지 검증하기 위한 첫 번째 본문 단락입니다. 충분한 길이를 확보하여 본문 점수 산정이 안정적으로 동작하도록 작성되었습니다.</p>
      <p>두 번째 단락에서는 리더 모드 진입 후 엄격한 Content-Security-Policy 적용 여부와 DOM 내 스크립트 미실행 상태, 그리고 종료 시 원래 웹페이지 복귀 여부를 확인합니다.</p>
      <script>window.__naruReaderXssMarker = true;</script>
    </article>
  </main>
</body>
</html>`;
  const secondHtml = `<!doctype html>
<html lang="ko">
<head><meta charset="utf-8"><title>Naru Second E2E</title></head>
<body><main><h1>두 번째 검증 탭</h1><p>탭 절전 및 워크스페이스 세션 복원 검증용 페이지입니다.</p></main></body>
</html>`;

  const server = http.createServer((req, res) => {
    const pathname = new URL(req.url, 'http://127.0.0.1').pathname;
    hits.set(pathname, (hits.get(pathname) || 0) + 1);
    if (pathname === '/favicon.ico') return res.writeHead(404).end();
    if (pathname === '/article') {
      return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(articleHtml);
    }
    if (pathname === '/second') {
      return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(secondHtml);
    }
    res.writeHead(404).end();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return {
    origin: 'http://127.0.0.1:' + server.address().port,
    hits,
    close: () => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); }),
  };
}

async function runBrowserE2E(report, exe, spawnedPids) {
  const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'naru-v160-e2e-'));
  const tempDir = path.join(profile, 'temp');
  const mv3Dir = path.join(profile, 'mv3-sample');
  fs.mkdirSync(tempDir, { recursive: true });
  fs.mkdirSync(mv3Dir, { recursive: true });
  fs.writeFileSync(path.join(mv3Dir, 'manifest.json'), JSON.stringify({
    manifest_version: 3,
    name: 'Naru Live E2E Sample Ext',
    version: '1.0.0',
    description: 'Temporary MV3 E2E fixture extension',
    action: { default_popup: 'popup.html', default_title: 'Sample MV3' },
    background: { service_worker: 'sw.js' },
  }, null, 2));
  fs.writeFileSync(path.join(mv3Dir, 'popup.html'), '<!doctype html><meta charset="utf-8"><title>Popup</title><body><p>MV3 OK</p></body>');
  fs.writeFileSync(path.join(mv3Dir, 'sw.js'), 'self.addEventListener("install", () => {});');

  const env = { ...process.env, TEMP: tempDir, TMP: tempDir };
  for (const key of Object.keys(env)) {
    if (/^NARU_|^(OPENAI|ANTHROPIC|GEMINI|CODEX|CLAUDE)_API_KEY$/i.test(key)) delete env[key];
  }

  const fixture = await startFixtureServer();
  const articleUrl = fixture.origin + '/article';
  const secondUrl = fixture.origin + '/second';
  const pids = spawnedPids || new Set();

  async function launch(args, run) {
    const port = await reservePort();
    const child = H.spawnApp(
      exe,
      ['--profile=' + profile, '--naru-debug-port=' + port, '--disable-background-networking', ...args],
      { cwd: path.dirname(exe), stdio: 'ignore', env },
    );
    if (child.pid) pids.add(child.pid);
    let exit;
    let runErr = null;
    child.once('exit', code => { exit = { code }; });
    try {
      await until('CEF started on port ' + port, () => !exit && H.listTargets(port).then(t => t.length), 25_000);
      await run(port);
    } catch (err) {
      runErr = err;
    } finally {
      if (!exit) await H.browserClose(port).catch(() => {});
      try {
        await until('Hidden CEF closed cleanly', () => exit, 15_000);
        if (!runErr) check(exit.code === 0, 'Abnormal CEF exit code: ' + exit.code);
      } catch (closeErr) {
        if (!exit) child.kill();
        if (!runErr) runErr = closeErr;
      }
    }
    if (runErr) throw runErr;
  }

  try {
    // Pass 1: Live CEF window covering Scenarios 1, 2, 3, 4(sleep), 5
    await launch([], async port => {
      const { cdp: frameCdp, target: frameTarget } = await attachAny(
        port,
        t => t.url && t.url.startsWith(SHELL_ORIGIN + '/frame-shell.html') && !t.url.includes('pane=sidebar'),
        'frame-shell topbar target',
      );
      try {
        let lastFrameProbe = null;
        try {
          await until('frame-shell naruApi ready', async () => {
            lastFrameProbe = await frameCdp.evaluate(`({
              href: location.href,
              readyState: document.readyState,
              hasNaruApi: typeof window.naruApi === 'function',
              hasFrameRoot: Boolean(document.getElementById('frame-root')),
              rootChildren: document.getElementById('frame-root')?.childElementCount || 0,
              hasReaderBtn: Boolean(document.querySelector('[data-role="frame-reader-toggle"]'))
            })`);
            return lastFrameProbe.hasNaruApi && lastFrameProbe.hasReaderBtn;
          }, 15_000);
        } catch (err) {
          throw new CheckFailure(`${err.message} | target=${frameTarget.url} | probe=${JSON.stringify(lastFrameProbe)}`);
        }

        const navArticle = await frameCdp.evaluate(`window.naruApi("POST", "/v1/frame", { action: "navigate", url: ${JSON.stringify(articleUrl)} })`);
        check(navArticle && navArticle.status === 200, 'navigate article failed: ' + JSON.stringify(navArticle));
        const { cdp: articleCdp } = await attachAny(port, t => t.url === articleUrl, 'Article web tab');
        try {
          await until('Article rendered', () => articleCdp.evaluate("document.title === 'Naru Article E2E' && document.readyState === 'complete'"));
        } finally { articleCdp.close(); }

        // --- Scenario 1: Reader Mode E2E ---
        const t1 = Date.now();
        await until('Reader toggle button enabled', () => frameCdp.evaluate('!document.querySelector(\'[data-role="frame-reader-toggle"]\')?.disabled'));
        await ensureOverflowBar(frameCdp, true);
        await clickChromeControl(frameCdp, '[data-role="frame-reader-toggle"]');
        const readerDoc = await until('Reader document active', async () => {
          const cur = await frameCdp.evaluate('window.naruApi.readerMode({ action: "current" })');
          return cur && cur.ok && cur.active && cur.document && cur.document.title ? cur : null;
        }, 15_000);
        check(JSON.stringify(readerDoc.document).includes('나루 리더 모드 실창 검증 기사 제목'), 'Extracted reader title mismatch');

        // Verify reader.html target MUST be exposed & checked via CDP
        const targetsAfterEnter = await H.listTargets(port);
        const readerTarget = targetsAfterEnter.find(t => t.url && t.url.startsWith(SHELL_ORIGIN + '/reader.html') && t.webSocketDebuggerUrl);
        check(Boolean(readerTarget), 'Missing reader.html CDP target after entering reader mode');
        let readerDomChecked = false;
        const rCdp = await H.Cdp.connect(readerTarget.webSocketDebuggerUrl, port);
        try {
          const checkRes = await until('Reader DOM mounted', () => rCdp.evaluate(`(() => {
            const app = document.getElementById('reader-app');
            const txt = app ? app.innerText : '';
            return txt.includes('첫 번째 본문 단락') ? { xss: window.__naruReaderXssMarker === true, len: txt.length } : null;
          })()`), 10_000);
          check(!checkRes.xss, 'XSS script marker executed inside reader mode!');
          readerDomChecked = true;
        } finally { rCdp.close(); }
        check(readerDomChecked, 'Reader DOM verification did not run');
        // Wait for pollFrame to reflect readerActive=true on the live toggle button before clicking exit
        await until('Reader toggle aria-pressed=true', () => frameCdp.evaluate('document.querySelector(\'[data-role="frame-reader-toggle"]\')?.getAttribute("aria-pressed") === "true"'), 5_000);
        await ensureOverflowBar(frameCdp, true);
        await clickChromeControl(frameCdp, '[data-role="frame-reader-toggle"]');
        await until('Reader exited', async () => {
          const cur = await frameCdp.evaluate('window.naruApi.readerMode({ action: "current" })');
          return Boolean(cur && cur.ok === true && cur.active === false && !cur.document);
        }, 10_000);
        await ensureOverflowBar(frameCdp, false);
        report.scenarios.readerMode = { ok: true, ms: Date.now() - t1, readerDomChecked };

        // --- Open second web tab & Settings tab inside managed frameless window ---
        const openSecond = await frameCdp.evaluate(`window.naruApi("POST", "/v1/frame", { action: "create_tab", url: ${JSON.stringify(secondUrl)}, activate: true })`);
        check(openSecond && openSecond.status === 200, 'create_tab second failed: ' + JSON.stringify(openSecond));
        const { cdp: secondCdp } = await attachAny(port, t => t.url === secondUrl, 'Second web tab');
        try {
          await until('Second tab rendered', () => secondCdp.evaluate("document.title === 'Naru Second E2E'"));
        } finally { secondCdp.close(); }

        const openSettings = await frameCdp.evaluate('window.naruApi("POST", "/v1/frame", { action: "open_naru_page", page: "settings.html#general" })');
        check(openSettings && openSettings.status === 200, 'open_naru_page settings failed: ' + JSON.stringify(openSettings));
        const { cdp: settingsCdp } = await attachAny(port, t => t.url && t.url.startsWith(SHELL_ORIGIN + '/settings.html'), 'Settings page');
        try {
          // --- Scenario 2: Custom Search Engine CRUD + Omnibox !bang badge ---
          const t2 = Date.now();
          await until('Settings naruApi ready', () => settingsCdp.evaluate('Boolean(window.naruApi && document.getElementById("general"))'));
          const sectionCount = await settingsCdp.evaluate('document.querySelectorAll("main > section, .settings-section, [data-settings-section]").length || document.querySelectorAll("nav a, nav button").length');
          const upsertRes = await settingsCdp.evaluate(`window.naruApi.browserSettings({
            action: 'upsert_custom_engine',
            keyword: 'e2edocs',
            name: 'E2E Docs Engine',
            url_template: 'https://docs.example.test/search?q={query}'
          })`);
          check(upsertRes && upsertRes.ok === true, 'upsert_custom_engine failed: ' + JSON.stringify(upsertRes));
          const getRes = await settingsCdp.evaluate('window.naruApi.browserSettings({ action: "get" })');
          check(getRes.ok && Array.isArray(getRes.customEngines) && getRes.customEngines.some(e => e.keyword === 'e2edocs'), 'Custom engine missing after upsert: ' + JSON.stringify(getRes));

          // Omnibox !bang preview badge check in live frame-shell (allow pollFrame 250ms sync)
          await setChromeInput(frameCdp, '[data-role="frame-omnibox"]', '!g naru test');
          const badgeBuiltin = await until('Builtin !g badge visible', () => frameCdp.evaluate(`(() => {
            const b = document.querySelector('[data-role="frame-bang-badge"]');
            return b && !b.hidden && b.textContent.trim() ? b.textContent.trim() : null;
          })()`), 5_000);
          const badgeCustom = await until('Custom !e2edocs badge visible', async () => {
            await setChromeInput(frameCdp, '[data-role="frame-omnibox"]', '!e2edocs rust');
            return frameCdp.evaluate(`(() => {
              const b = document.querySelector('[data-role="frame-bang-badge"]');
              const txt = b ? b.textContent.trim() : '';
              return b && !b.hidden && txt.includes('E2E Docs Engine') ? txt : null;
            })()`);
          }, 8_000, 300);
          const delEngine = await settingsCdp.evaluate('window.naruApi.browserSettings({ action: "delete_custom_engine", keyword: "e2edocs" })');
          check(delEngine && delEngine.ok === true, 'delete_custom_engine failed');
          report.scenarios.customSearchAndBang = { ok: true, ms: Date.now() - t2, sectionCount, badgeBuiltin, badgeCustom };

          // --- Scenario 5: MV3 Extension unpacked install / pin / unpin / remove ---
          const t5 = Date.now();
          const addExt = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'add_unpacked', path: ${JSON.stringify(mv3Dir)} })`);
          const addedExt = (Array.isArray(addExt?.extensions)
            ? addExt.extensions.find(e => e && e.name === 'Naru Live E2E Sample Ext' && typeof e.id === 'string' && e.id.length > 0)
            : null) || (addExt?.extension && typeof addExt.extension.id === 'string' && addExt.extension.id.length > 0 ? addExt.extension : null);
          check(addExt && addExt.ok === true && addedExt, 'MV3 add_unpacked failed or missing extension.id: ' + JSON.stringify(addExt));
          const extId = addedExt.id;
          const pinRes = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'set_pinned', id: ${JSON.stringify(extId)}, pinned: true })`);
          check(pinRes && pinRes.ok === true, 'MV3 set_pinned(true) failed');
          const pinnedList = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'list_pinned' })`);
          check(pinnedList.ok && Array.isArray(pinnedList.pinned) && pinnedList.pinned.some(e => e.id === extId), 'MV3 ext not in pinned list');
          const unpinRes = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'set_pinned', id: ${JSON.stringify(extId)}, pinned: false })`);
          check(unpinRes && unpinRes.ok === true, 'MV3 set_pinned(false) failed');
          const unpinnedList = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'list_pinned' })`);
          check(unpinnedList.ok && Array.isArray(unpinnedList.pinned) && !unpinnedList.pinned.some(e => e.id === extId), 'MV3 ext still pinned after unpin');
          const rmExt = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'remove', id: ${JSON.stringify(extId)} })`);
          check(rmExt && rmExt.ok === true, 'MV3 remove failed');
          const afterRm = await settingsCdp.evaluate(`window.naruApi.extensions({ action: 'list' })`);
          check(afterRm.ok && Array.isArray(afterRm.extensions) && !afterRm.extensions.some(e => e.id === extId), 'MV3 ext still listed after remove');
          report.scenarios.mv3Extension = { ok: true, ms: Date.now() - t5, extId };
        } finally { settingsCdp.close(); }

        // --- Scenario 3: Workspace Sessions save / disk / rename / restore / delete ---
        const t3 = Date.now();
        const saveWs = await frameCdp.evaluate('window.naruApi.workspaceSessions({ action: "save_current", name: "E2E Live Session" })');
        check(saveWs && saveWs.ok === true && saveWs.session?.id, 'workspaceSessions save_current failed: ' + JSON.stringify(saveWs));
        check(Array.isArray(saveWs.session.tabs) && saveWs.session.tabs.length >= 2, 'workspaceSessions saved fewer than 2 tabs');
        const wsId = saveWs.session.id;
        const wsDiskPath = path.join(profile, 'naru', 'workspace-sessions.json');
        check(fs.existsSync(wsDiskPath), 'workspace-sessions.json not created on disk');
        const wsDiskJson = JSON.parse(fs.readFileSync(wsDiskPath, 'utf8'));
        check(Array.isArray(wsDiskJson.sessions) && wsDiskJson.sessions.some(s => s.id === wsId && s.name === 'E2E Live Session' && Array.isArray(s.tabs) && s.tabs.length === saveWs.session.tabs.length), 'Saved workspace session structure missing on disk');
        const renWs = await frameCdp.evaluate(`window.naruApi.workspaceSessions({ action: "rename", id: ${JSON.stringify(wsId)}, name: "E2E Live Renamed" })`);
        check(renWs && renWs.ok === true, 'workspaceSessions rename failed');
        const listWs = await frameCdp.evaluate('window.naruApi.workspaceSessions({ action: "list" })');
        check(listWs.ok && listWs.sessions.some(s => s.id === wsId && s.name === 'E2E Live Renamed'), 'Renamed workspace session missing');
        const appWs = await frameCdp.evaluate(`window.naruApi.workspaceSessions({ action: "restore", id: ${JSON.stringify(wsId)}, mode: "append" })`);
        check(appWs && appWs.ok === true, 'workspaceSessions append restore failed: ' + JSON.stringify(appWs));
        const delWs = await frameCdp.evaluate(`window.naruApi.workspaceSessions({ action: "delete", id: ${JSON.stringify(wsId)} })`);
        check(delWs && delWs.ok === true, 'workspaceSessions delete failed');
        const listAfterDel = await frameCdp.evaluate('window.naruApi.workspaceSessions({ action: "list" })');
        check(listAfterDel.ok && !listAfterDel.sessions.some(s => s.id === wsId), 'Deleted workspace session still listed');
        report.scenarios.workspaceSessions = { ok: true, ms: Date.now() - t3, tabCount: saveWs.session.tabs.length };

        // --- Scenario 4 Part A: Sleep inactive second web tab ---
        const t4 = Date.now();
        const frameSnap = await until('Locate article and second tabs in /v1/frame', async () => {
          const r = await frameCdp.evaluate(`(() => window.naruApi("GET", "/v1/frame").then(rep => {
            const tabs = rep?.json?.window?.tabs || [];
            const a = tabs.find(t => t.url === ${JSON.stringify(articleUrl)});
            const s = tabs.find(t => t.url === ${JSON.stringify(secondUrl)});
            return (a && s) ? { activeTabId: rep.json.window.active_tab_id, articleTab: a, secondTab: s } : null;
          }))()`);
          return r;
        }, 10_000);
        if (frameSnap.activeTabId !== frameSnap.articleTab.id) {
          await frameCdp.evaluate(`window.naruApi("POST", "/v1/frame", { action: "activate_tab", tab_id: ${frameSnap.articleTab.id} })`);
          await delay(300);
        }
        await frameCdp.evaluate(`window.naruApi("POST", "/v1/frame", { action: "sleep_tab", tab_id: ${frameSnap.secondTab.id} })`);
        await until('Second tab marked sleeping', async () => {
          const r = await frameCdp.evaluate('window.naruApi("GET", "/v1/frame")');
          const t = (r?.json?.window?.tabs || []).find(x => x.id === frameSnap.secondTab.id);
          return Boolean(t && t.sleeping);
        }, 10_000);
        report.scenarios.tabSleepAndRestore = { ok: false, stepA_slept: true, startedAt: t4 };
      } finally { frameCdp.close(); }
    });

    // Pass 2: Relaunch same profile to verify persisted sleep + no eager network fetch + wake restoration
    const hitsBeforeWakeRestart = fixture.hits.get('/second') || 0;
    await launch([], async port => {
      const { cdp: frameCdp } = await attachAny(
        port,
        t => t.url && t.url.startsWith(SHELL_ORIGIN + '/frame-shell.html') && !t.url.includes('pane=sidebar'),
        'frame-shell topbar after restart',
      );
      try {
        const persistedSlept = await until('Slept tab persisted after restart', async () => {
          return frameCdp.evaluate(`window.naruApi("GET", "/v1/frame").then(rep => {
            const tabs = rep?.json?.window?.tabs || [];
            return tabs.find(x => x.url === ${JSON.stringify(secondUrl)} && x.sleeping) || null;
          })`);
        }, 15_000);
        check((fixture.hits.get('/second') || 0) === hitsBeforeWakeRestart, 'Sleeping tab fetched /second before wake');
        await frameCdp.evaluate(`window.naruApi("POST", "/v1/frame", { action: "wake_tab", tab_id: ${persistedSlept.id} })`);
        await until('Woken tab marked awake in frame state', async () => {
          const r = await frameCdp.evaluate('window.naruApi("GET", "/v1/frame")');
          const t = (r?.json?.window?.tabs || []).find(x => x.id === persistedSlept.id);
          return Boolean(t && t.sleeping === false);
        }, 15_000);
        const { cdp: wokenCdp } = await attachAny(port, t => t.url === secondUrl, 'Woken second tab target', 15_000);
        try {
          await until('Woken tab restored original title', () => wokenCdp.evaluate("document.title === 'Naru Second E2E'"));
        } finally { wokenCdp.close(); }
        check((fixture.hits.get('/second') || 0) > hitsBeforeWakeRestart, 'Expected /second network hit after waking slept tab');
        report.scenarios.tabSleepAndRestore = {
          ok: true,
          ms: Date.now() - report.scenarios.tabSleepAndRestore.startedAt,
          wokenTabId: persistedSlept.id,
        };
      } finally { frameCdp.close(); }
    });
  } catch (err) {
    const readLog = name => {
      try {
        const p = path.join(profile, name);
        return fs.existsSync(p) ? fs.readFileSync(p, 'utf8').split(/\r?\n/).slice(-40) : [];
      } catch { return []; }
    };
    report.hostLogTail = readLog('naru-host.log');
    report.cefLogTail = readLog('naru-cef.log');
    report.browserError = err && err.stack ? err.stack : String(err);
    throw err;
  } finally {
    await fixture.close().catch(() => {});
    try {
      await delay(300);
      fs.rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    } catch (rmErr) {
      report.profileCleanupWarning = String(rmErr && rmErr.message ? rmErr.message : rmErr);
    }
  }
}

async function probeVolumeFs(dirPath) {
  const driveRoot = path.parse(path.resolve(dirPath)).root;
  const letter = driveRoot.replace(/[:\\/]+$/g, '');
  const res = spawnSync('powershell.exe', [
    '-NoProfile', '-Command',
    `(Get-Volume -DriveLetter ${JSON.stringify(letter)} -ErrorAction Stop).FileSystemType`,
  ], { encoding: 'utf8', windowsHide: true });
  if (res.status !== 0) {
    throw new CheckFailure('Failed to probe volume filesystem for ' + dirPath + ': ' + (res.stderr || res.stdout));
  }
  return (res.stdout || '').trim();
}

async function runServerWebhookE2E(report, serverExe, spawnedPids) {
  check(fs.existsSync(serverExe), 'Missing naru-server.exe at ' + serverExe);
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'naru-srv-e2e-'));
  const fsType = await probeVolumeFs(dataDir);
  check(fsType.toUpperCase() === 'NTFS', `Server E2E dataDir must reside on NTFS, got ${fsType}`);
  const srvPort = await reservePort();
  const baseUrl = 'http://127.0.0.1:' + srvPort;
  const bootstrapSecret = makeSecretBase64Url();
  const adminSecret = makeSecretBase64Url();
  const deviceSecret = makeSecretBase64Url();
  const deviceBearer = 'dev-e2e.' + deviceSecret;

  const cleanEnv = {};
  for (const k of ['SystemRoot', 'WINDIR', 'PATH', 'Path', 'TEMP', 'TMP', 'LOCALAPPDATA', 'APPDATA', 'USERPROFILE']) {
    if (process.env[k] !== undefined) cleanEnv[k] = process.env[k];
  }
  const child = spawn(serverExe, [], {
    cwd: dataDir,
    env: {
      ...cleanEnv,
      NARU_SERVER_BIND: '127.0.0.1:' + srvPort,
      NARU_SERVER_DATA_DIR: dataDir,
      NARU_SERVER_BOOTSTRAP_SECRET: bootstrapSecret,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  });
  if (child.pid) spawnedPids.add(child.pid);
  let stderr = '';
  child.stderr.on('data', d => { stderr += d.toString('utf8'); });

  const tStart = Date.now();
  try {
    await until('naru-server listening', async () => {
      try {
        const res = await fetch(baseUrl + '/v1/accounts', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + bootstrapSecret },
          body: JSON.stringify({ account_id: 'acc-e2e', admin_secret: adminSecret }),
        });
        return res.status === 201 || res.status === 200;
      } catch {
        if (child.exitCode !== null) throw new CheckFailure('naru-server exited early: ' + stderr);
        return false;
      }
    }, 15_000, 150);

    const regDev = await fetch(baseUrl + '/v1/accounts/acc-e2e/devices/dev-e2e', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + adminSecret },
      body: JSON.stringify({ device_secret: deviceSecret, label: 'E2E Device' }),
    });
    check(regDev.status === 201 || regDev.status === 200, 'Device registration failed: ' + regDev.status);

    // 1) Slack channel + HMAC-SHA256 verification
    const slackSecret = 'slack-e2e-signing-secret-32bytes';
    const putSlack = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-slack', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + adminSecret },
      body: JSON.stringify({
        kind: 'slack',
        label: 'Slack E2E',
        signing_key_utf8: slackSecret,
        sender_allowlist: ['U12345'],
        enabled: true,
      }),
    });
    check(putSlack.status === 201, 'Upsert Slack channel failed: ' + putSlack.status);

    const nowTs = Math.floor(Date.now() / 1000);
    const challengeBody = JSON.stringify({ type: 'url_verification', challenge: 'naru-challenge-xyz' });
    const challengeSig = 'v0=' + hmacSha256Hex(Buffer.from(slackSecret, 'utf8'), Buffer.from(`v0:${nowTs}:${challengeBody}`, 'utf8'));
    const slackChalRes = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-slack/webhook', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-slack-request-timestamp': String(nowTs),
        'x-slack-signature': challengeSig,
      },
      body: challengeBody,
    });
    check(slackChalRes.status === 200, 'Slack url_verification status: ' + slackChalRes.status);
    check((await slackChalRes.json()).challenge === 'naru-challenge-xyz', 'Slack challenge echo mismatch');

    const slackMsgBody = JSON.stringify({
      type: 'event_callback',
      event_id: 'EvE2E001',
      event: { type: 'message', user: 'U12345', text: 'hello slack e2e' },
    });
    const slackMsgSig = 'v0=' + hmacSha256Hex(Buffer.from(slackSecret, 'utf8'), Buffer.from(`v0:${nowTs}:${slackMsgBody}`, 'utf8'));
    const slackEvRes = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-slack/webhook', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-slack-request-timestamp': String(nowTs),
        'x-slack-signature': slackMsgSig,
      },
      body: slackMsgBody,
    });
    check(slackEvRes.status === 202, 'Slack event_callback failed: ' + slackEvRes.status);

    const slackEvJson = await slackEvRes.json().catch(() => null);
    check(slackEvJson && slackEvJson.duplicate === false, 'Slack event_callback must report duplicate=false: ' + JSON.stringify(slackEvJson));

    const slackBadRes = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-slack/webhook', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-slack-request-timestamp': String(nowTs),
        'x-slack-signature': 'v0=' + '0'.repeat(64),
      },
      body: slackMsgBody,
    });
    check(slackBadRes.status === 401, 'Slack bad signature must return 401');

    // 2) Discord channel + x-naru-webhook-signature
    const discordKeyHex = crypto.randomBytes(32).toString('hex');
    const putDiscord = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-discord', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + adminSecret },
      body: JSON.stringify({
        kind: 'discord',
        label: 'Discord E2E',
        signing_key_hex: discordKeyHex,
        sender_allowlist: ['disc-user-1'],
        enabled: true,
      }),
    });
    check(putDiscord.status === 201, 'Upsert Discord channel failed: ' + putDiscord.status);

    const discBody = JSON.stringify({ author: { id: 'disc-user-1', bot: false }, content: 'hello discord e2e' });
    const discDid = 'dc_e2e_1';
    const discSig = 'sha256=' + hmacSha256Hex(Buffer.from(discordKeyHex, 'hex'), Buffer.from(`${nowTs}.${discDid}.${discBody}`, 'utf8'));
    const discOkRes = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-discord/webhook', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-naru-timestamp': String(nowTs),
        'x-naru-delivery-id': discDid,
        'x-naru-webhook-signature': discSig,
      },
      body: discBody,
    });
    check(discOkRes.status === 202, 'Discord signed webhook failed: ' + discOkRes.status);

    const discBadRes = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-discord/webhook', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-naru-timestamp': String(nowTs),
        'x-naru-delivery-id': discDid,
        'x-naru-webhook-signature': 'sha256=' + 'a'.repeat(64),
      },
      body: discBody,
    });
    check(discBadRes.status === 401, 'Discord bad sig must return 401');

    // 3) Telegram channel + monotonic update_id anti-replay
    const tgSecret = 'tg-e2e-secret-token-32bytes-1234';
    const putTg = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-tg', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + adminSecret },
      body: JSON.stringify({
        kind: 'telegram',
        label: 'Telegram E2E',
        signing_key_utf8: tgSecret,
        sender_allowlist: ['424242'],
        enabled: true,
      }),
    });
    check(putTg.status === 201, 'Upsert Telegram channel failed: ' + putTg.status);

    const tgRes1 = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-tg/webhook', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-telegram-bot-api-secret-token': tgSecret },
      body: JSON.stringify({ update_id: 100, message: { from: { id: 424242, is_bot: false }, text: 'hello telegram e2e' } }),
    });
    check(tgRes1.status === 202, 'Telegram valid update failed: ' + tgRes1.status);

    const tgStaleRes = await fetch(baseUrl + '/v1/accounts/acc-e2e/channels/ch-tg/webhook', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'x-telegram-bot-api-secret-token': tgSecret },
      body: JSON.stringify({ update_id: 99, message: { from: { id: 424242, is_bot: false }, text: 'stale replay' } }),
    });
    check(tgStaleRes.status === 200, 'Telegram stale status: ' + tgStaleRes.status);
    check((await tgStaleRes.json()).reason === 'stale_telegram_update', 'Telegram stale update not flagged');

    // Confirm device inbound lists persisted messages + sender/body across all 3 channels
    const expectedInbound = {
      'ch-slack': { sender: 'U12345', text: 'hello slack e2e' },
      'ch-discord': { sender: 'disc-user-1', text: 'hello discord e2e' },
      'ch-tg': { sender: '424242', text: 'hello telegram e2e' },
    };
    for (const ch of ['ch-slack', 'ch-discord', 'ch-tg']) {
      const inb = await fetch(`${baseUrl}/v1/accounts/acc-e2e/channels/${ch}/inbound`, {
        headers: { Authorization: 'Bearer ' + deviceBearer },
      });
      check(inb.status === 200, 'Inbound fetch failed for ' + ch);
      const data = await inb.json();
      check(Array.isArray(data.messages) && data.messages.length === 1, 'Expected 1 inbound message in ' + ch);
      const msg = data.messages[0];
      const exp = expectedInbound[ch];
      check(String(msg.sender_id || msg.sender || '') === exp.sender && String(msg.text || '') === exp.text, `Unexpected inbound payload for ${ch}: ${JSON.stringify(msg)}`);
    }

    report.scenarios.serverChannelWebhooks = {
      ok: true,
      ms: Date.now() - tStart,
      ntfsDataDirUsed: fsType.toUpperCase() === 'NTFS',
      fileSystemType: fsType,
      channelsVerified: ['slack', 'discord', 'telegram'],
    };

    // Optional live external account webhook checks (strict opt-in via env vars)
    const liveAccounts = { configured: false, results: {} };
    if (process.env.NARU_LIVE_SLACK_WEBHOOK) {
      liveAccounts.configured = true;
      const r = await fetch(process.env.NARU_LIVE_SLACK_WEBHOOK, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ text: '[NaruBrowser E2E] Live Slack verification ping' }),
      });
      liveAccounts.results.slack = { status: r.status, ok: r.ok };
    } else {
      liveAccounts.results.slack = { skipped_reason: 'live_credentials_not_configured' };
    }
    if (process.env.NARU_LIVE_DISCORD_WEBHOOK) {
      liveAccounts.configured = true;
      const r = await fetch(process.env.NARU_LIVE_DISCORD_WEBHOOK, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ content: '[NaruBrowser E2E] Live Discord verification ping' }),
      });
      liveAccounts.results.discord = { status: r.status, ok: r.ok };
    } else {
      liveAccounts.results.discord = { skipped_reason: 'live_credentials_not_configured' };
    }
    if (process.env.NARU_LIVE_TELEGRAM_BOT_TOKEN && process.env.NARU_LIVE_TELEGRAM_CHAT_ID) {
      liveAccounts.configured = true;
      const r = await fetch(`https://api.telegram.org/bot${process.env.NARU_LIVE_TELEGRAM_BOT_TOKEN}/sendMessage`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ chat_id: process.env.NARU_LIVE_TELEGRAM_CHAT_ID, text: '[NaruBrowser E2E] Live Telegram verification ping' }),
      });
      liveAccounts.results.telegram = { status: r.status, ok: r.ok };
    } else {
      liveAccounts.results.telegram = { skipped_reason: 'live_credentials_not_configured' };
    }
    report.scenarios.liveExternalAccounts = liveAccounts;
  } finally {
    if (child.pid && child.exitCode === null) {
      const tk = spawnSync('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, encoding: 'utf8' });
      if (tk.status !== 0 && tk.status !== 128) {
        report.serverCleanupWarning = `taskkill status=${tk.status}: ${(tk.stderr || tk.stdout || '').trim()}`;
      }
      await delay(250);
    }
    try {
      fs.rmSync(dataDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
    } catch (rmErr) {
      report.serverCleanupWarning = String(rmErr && rmErr.message ? rmErr.message : rmErr);
    }
  }
}

async function main() {
  check(process.platform === 'win32' && process.env.NARU_TEST_VISIBLE !== '1', 'Requires Windows hidden desktop mode');
  const project = path.resolve(__dirname, '..');
  const smokeRoot = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(smokeRoot, { recursive: true });
  const exe = process.env.NARU_CEF_EXE
    ? fs.realpathSync(process.env.NARU_CEF_EXE)
    : fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const serverExe = process.env.NARU_SERVER_EXE || SERVER_EXE_DEFAULT;

  const spawnedPids = new Set();
  const report = {
    startedAt: new Date().toISOString(),
    cefExe: exe,
    serverExe,
    scenarios: {},
    status: 'failed',
  };

  try {
    await runBrowserE2E(report, exe, spawnedPids);
    await runServerWebhookE2E(report, serverExe, spawnedPids);
    report.status = 'passed';
  } catch (err) {
    report.status = 'failed';
    report.failure = err && err.stack ? err.stack : String(err);
    process.exitCode = 1;
  }

  const pidList = Array.from(spawnedPids).filter(p => Number.isInteger(p) && p > 0);
  const aliveCheckCmd = pidList.length > 0
    ? `@(Get-Process -Id ${pidList.join(',')} -ErrorAction SilentlyContinue).Count`
    : '@(Get-Process -Name naru-cef,naru-server -ErrorAction SilentlyContinue).Count';
  const strayCef = spawnSync('powershell.exe', [
    '-NoProfile', '-Command',
    aliveCheckCmd,
  ], { encoding: 'utf8', windowsHide: true });
  if (strayCef.status !== 0) {
    report.strayCheckError = (strayCef.stderr || strayCef.stdout || 'powershell failed').trim();
    report.strayProcessCount = -1;
    report.status = 'failed';
    process.exitCode = 1;
  } else {
    const parsedCount = Number.parseInt((strayCef.stdout || '').trim(), 10);
    if (!Number.isFinite(parsedCount)) {
      report.strayProcessCount = -1;
      report.status = 'failed';
      process.exitCode = 1;
    } else {
      report.strayProcessCount = parsedCount;
    }
  }
  if (report.strayProcessCount !== 0 || report.profileCleanupWarning || report.serverCleanupWarning) {
    report.status = 'failed';
    process.exitCode = 1;
  }
  report.finishedAt = new Date().toISOString();

  console.log(JSON.stringify(report, null, 2));
}

main().catch(err => {
  console.error(err && err.stack ? err.stack : String(err));
  process.exit(1);
});
