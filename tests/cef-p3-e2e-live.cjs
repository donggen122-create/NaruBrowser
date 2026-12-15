'use strict';

// Live CDP E2E verification for Track P3 polish & runtime flows.
// Usage:
//   node tests/cef-p3-e2e-live.cjs [--app=<path>] [--screenshots=<dir>] [--keep]
//
// Starts an isolated profile under .tools/smoke/p3-live-* using hidden-desktop
// launch (unless NARU_TEST_VISIBLE=1), executes 4 E2E scenarios over CDP,
// verifies clean shutdown ("clean shutdown" in naru-host.log), and removes
// only the temp profile folder it created.

const fs = require('node:fs');
const path = require('node:path');
const net = require('node:net');
const H = require('./helpers/cef-cdp.cjs');

const { CheckFailure, check, until, delay } = H;

const ENV_STRIP = [
  'NARU_TEST_AGENT_FIXTURE',
  'NARU_TEST_CHAT_FIXTURE',
  'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN',
  'NARU_TEST_RT_FIXTURE_DIR',
  'NARU_TEST_REPL_TIMEOUT_MS',
  'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER',
  'NARU_AGENT_LEGACY',
];

function parseArgs(argv) {
  const opts = { app: null, screenshots: null, keep: false };
  for (const arg of argv) {
    if (arg.startsWith('--app=')) opts.app = arg.slice('--app='.length);
    else if (arg.startsWith('--screenshots=')) opts.screenshots = arg.slice('--screenshots='.length);
    else if (arg === '--keep') opts.keep = true;
  }
  return opts;
}

function reservePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = addr && typeof addr === 'object' ? addr.port : 0;
      srv.close(err => (err ? reject(err) : resolve(port)));
    });
  });
}

function resolveAppPath(project, explicitApp) {
  const candidate = explicitApp
    ? path.resolve(explicitApp)
    : path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe');
  check(fs.existsSync(candidate), 'CEF app executable not found: ' + candidate);
  return fs.realpathSync(candidate);
}

function startApp(project, appExe, profile, port) {
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_STRIP) delete env[name];
  env.NARU_AGENT_RT = '1';
  env.NARU_TEST_RT_FIXTURE = 'echo';

  const child = H.spawnApp(
    appExe,
    ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'],
    { cwd: path.dirname(appExe), stdio: 'ignore', env }
  );
  const record = { child, port, exited: false, exitCode: null };
  child.on('exit', code => {
    record.exited = true;
    record.exitCode = code;
  });
  return record;
}

async function stopApp(record) {
  if (!record) return true;
  if (!record.exited) await H.browserClose(record.port).catch(() => {});
  try {
    await until('Browser exit', () => record.exited, 50_000);
  } catch {
    record.child.kill();
    return false;
  }
  return record.exitCode === 0;
}

// Frame chrome targets (`frame-shell.html`) may report a non-`page` target type,
// so match across all target types with a valid webSocketDebuggerUrl.
async function attachAnyTarget(port, predicate, label, timeout = 20_000) {
  return until(label, async () => {
    const targets = await H.listTargets(port);
    const target = targets.find(item => item.webSocketDebuggerUrl && predicate(item));
    return target ? { target, cdp: await H.Cdp.connect(target.webSocketDebuggerUrl, port) } : null;
  }, timeout);
}

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  if (fs.lstatSync(folder).isSymbolicLink()) return false;
  const real = fs.realpathSync(folder);
  if (
    path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() ||
    !pattern.test(path.basename(real))
  ) {
    return false;
  }
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

async function captureShot(cdp, screenshotsDir, fileName, defaultMetrics = { width: 1280, height: 800 }) {
  if (!screenshotsDir) return;
  fs.mkdirSync(screenshotsDir, { recursive: true });
  const dims = await cdp.evaluate('({ w: window.innerWidth || 0, h: window.innerHeight || 0 })');
  const width = dims && dims.w > 0 ? dims.w : defaultMetrics.width;
  const height = dims && dims.h > 0 ? dims.h : defaultMetrics.height;
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 1,
    mobile: false,
  });
  const png = await H.screenshot(cdp);
  fs.writeFileSync(path.join(screenshotsDir, fileName), png);
}

async function runScenarios(port, screenshotsDir) {
  const open = [];
  try {
    // -------------------------------------------------------------------------
    // Scenario 1: Topbar Bookmarks Bar Dynamic Toggle
    // -------------------------------------------------------------------------
    const frameAttached = await attachAnyTarget(
      port,
      t => typeof t.url === 'string' && t.url.includes('/frame-shell.html') && !t.url.includes('pane=sidebar'),
      'Topbar frame-shell target',
      25_000
    );
    open.push(frameAttached.cdp);
    const frameCdp = frameAttached.cdp;
    const extUrl = new URL(frameAttached.target.url);
    const extOrigin = extUrl.protocol + '//' + extUrl.host;

    const frameWinId = await frameCdp.evaluate(`(() => {
      const n = Number(new URL(location.href).searchParams.get('win') || '0');
      return Number.isInteger(n) && n > 0 ? n : null;
    })()`);

    const postFrame = async visible => {
      const payload = frameWinId
        ? { window_id: frameWinId, action: 'set_bookmarks_bar_visible', visible }
        : { action: 'set_bookmarks_bar_visible', visible };
      const res = await frameCdp.evaluate(`(async () => {
        const r = await fetch('https://naru-api.localhost/v1/frame', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(${JSON.stringify(payload)})
        });
        return { ok: r.ok, status: r.status, json: await r.json().catch(() => null) };
      })()`);
      check(res && res.ok, 'POST /v1/frame set_bookmarks_bar_visible failed: ' + JSON.stringify(res));
    };

    const readFrameBookmarksState = () => frameCdp.evaluate(`(async () => {
      const r = await fetch('https://naru-api.localhost/v1/frame');
      const j = await r.json().catch(() => null);
      const bar = document.querySelector('[data-role="bookmarks-bar"], [data-role="frame-bookmark-bar"]');
      const rect = bar ? bar.getBoundingClientRect() : null;
      return {
        apiVisible: j && j.window ? j.window.bookmarks_bar_visible : (j ? j.bookmarks_bar_visible : null),
        hasBar: !!bar,
        hiddenAttr: bar ? !!bar.hidden : null,
        visibleInDom: !!bar && !bar.hidden && bar.getClientRects().length > 0 && rect.height > 0,
      };
    })()`);

    await postFrame(true);
    const shownState = await until(
      'Bookmarks bar visible',
      async () => {
        const st = await readFrameBookmarksState();
        return st.apiVisible === true && st.hasBar && st.visibleInDom ? st : null;
      },
      15_000,
      150
    );
    check(shownState.apiVisible === true && shownState.visibleInDom, 'Bookmarks bar did not show');
    await captureShot(frameCdp, screenshotsDir, '01-topbar-bookmarks.png', { width: 1280, height: 120 });

    await postFrame(false);
    const hiddenState = await until(
      'Bookmarks bar hidden',
      async () => {
        const st = await readFrameBookmarksState();
        return st.apiVisible === false && (!st.hasBar || !st.visibleInDom) ? st : null;
      },
      15_000,
      150
    );
    check(hiddenState.apiVisible === false && !hiddenState.visibleInDom, 'Bookmarks bar did not hide on restore');
    console.log('PASS [1/4] Topbar Bookmarks Bar Dynamic Toggle');

    // -------------------------------------------------------------------------
    // Scenario 2: SidePanel Translate Toggle & Compare Tab (via native set_sidepanel_open)
    // -------------------------------------------------------------------------
    const postSidepanelOpen = async openFlag => {
      const payload = frameWinId
        ? { window_id: frameWinId, action: 'set_sidepanel_open', open: openFlag }
        : { action: 'set_sidepanel_open', open: openFlag };
      const res = await frameCdp.evaluate(`(async () => {
        const r = await fetch('https://naru-api.localhost/v1/frame', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(${JSON.stringify(payload)})
        });
        return { ok: r.ok, status: r.status, json: await r.json().catch(() => null) };
      })()`);
      check(res && res.ok, 'POST /v1/frame set_sidepanel_open failed: ' + JSON.stringify(res));
    };

    await postSidepanelOpen(true);
    const sideAttached = await attachAnyTarget(
      port,
      t => typeof t.url === 'string' && t.url.includes('/sidepanel.html'),
      'SidePanel page',
      20_000
    );
    open.push(sideAttached.cdp);
    const sideCdp = sideAttached.cdp;
    await sideCdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });

    await until(
      'SidePanel translate elements',
      () => sideCdp.evaluate(`(() => {
        const p = document.querySelector('[data-role="panel-page-translate"]');
        const b = document.querySelector('[data-role="panel-translate-toggle"]');
        return !!p && !!b;
      })()`),
      15_000,
      100
    );

    const sideDims = await sideCdp.evaluate('({ w: window.innerWidth || 0, h: window.innerHeight || 0 })');
    if (!sideDims || sideDims.w < 360 || sideDims.h < 200) {
      await sideCdp.send('Emulation.setDeviceMetricsOverride', {
        width: 420,
        height: 800,
        deviceScaleFactor: 1,
        mobile: false,
      });
    }

    const toggleHit = await sideCdp.evaluate(`(() => {
      const b = document.querySelector('[data-role="panel-translate-toggle"]');
      const r = b ? b.getBoundingClientRect() : null;
      const x = r ? r.x + r.width / 2 : 0;
      const y = r ? r.y + r.height / 2 : 0;
      const hit = r ? document.elementFromPoint(x, y) : null;
      return {
        w: window.innerWidth,
        h: window.innerHeight,
        rect: r ? { x: r.x, y: r.y, w: r.width, h: r.height } : null,
        hit: !!hit && b.contains(hit),
        hitDesc: hit ? (hit.tagName + '#' + (hit.id || '') + '[data-role=' + (hit.getAttribute('data-role') || '') + '].' + (hit.className || '')) : null,
      };
    })()`);
    check(toggleHit.hit, 'Translate toggle blocked/offscreen: ' + JSON.stringify(toggleHit));

    const initialTranslate = await sideCdp.evaluate(`(() => {
      const p = document.querySelector('[data-role="panel-page-translate"]');
      const b = document.querySelector('[data-role="panel-translate-toggle"]');
      return { hidden: !!p.hidden, expanded: b.getAttribute('aria-expanded') };
    })()`);
    check(
      initialTranslate.hidden === true && initialTranslate.expanded === 'false',
      'Initial translate bar state invalid: ' + JSON.stringify(initialTranslate)
    );

    await sideCdp.click('[data-role="panel-translate-toggle"]');
    await until(
      'Translate bar opened',
      () => sideCdp.evaluate(`(() => {
        const p = document.querySelector('[data-role="panel-page-translate"]');
        const b = document.querySelector('[data-role="panel-translate-toggle"]');
        return p.hidden === false && b.getAttribute('aria-expanded') === 'true';
      })()`),
      5_000,
      100
    );
    await captureShot(sideCdp, screenshotsDir, '02-sidepanel-translate-open.png', { width: 420, height: 800 });

    await sideCdp.click('[data-role="panel-translate-toggle"]');
    await until(
      'Translate bar closed',
      () => sideCdp.evaluate(`(() => {
        const p = document.querySelector('[data-role="panel-page-translate"]');
        const b = document.querySelector('[data-role="panel-translate-toggle"]');
        return p.hidden === true && b.getAttribute('aria-expanded') === 'false';
      })()`),
      5_000,
      100
    );

    // Switch to "비교" tab and verify .rc-panel
    const compareTabRole = await sideCdp.evaluate(`(() => {
      const btn = [...document.querySelectorAll('[role="tab"]')].find(el => (el.textContent || '').trim() === '비교');
      return btn ? (btn.getAttribute('data-role') || btn.id || '') : null;
    })()`);
    check(compareTabRole, 'Missing "비교" tab button in sidepanel');
    await sideCdp.click('[data-role="panel-view-compare"]');
    await until(
      'Research compare panel visible',
      () => sideCdp.evaluate(`(() => {
        const rc = document.querySelector('.rc-panel');
        return !!rc && rc.getClientRects().length > 0 && !rc.closest('[hidden]');
      })()`),
      10_000,
      100
    );

    // Return to default chat tab and capture clean state
    await sideCdp.click('[data-role="panel-view-chat"]');
    await until(
      'SidePanel returned to chat tab',
      () => sideCdp.evaluate(`(() => {
        const chat = document.querySelector('[data-role="panel-chat"]');
        return !!chat && !chat.hidden;
      })()`),
      5_000,
      100
    );
    await captureShot(sideCdp, screenshotsDir, '03-sidepanel-default.png', { width: 420, height: 800 });
    await postSidepanelOpen(false);
    console.log('PASS [2/4] SidePanel Translate Toggle & Compare Tab');

    // -------------------------------------------------------------------------
    // Scenario 3: Settings #accounts BYOK & Local Disclosure
    // -------------------------------------------------------------------------
    const settingsUrl = extOrigin + '/settings.html#accounts';
    const settingsAttached = await attachAnyTarget(
      port,
      t => typeof t.url === 'string' && t.url.includes('/newtab.html'),
      'Initial newtab target',
      20_000
    );
    open.push(settingsAttached.cdp);
    const settingsCdp = settingsAttached.cdp;
    await settingsCdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await settingsCdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1100,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await settingsCdp.send('Page.navigate', { url: settingsUrl });

    await until(
      'Settings accounts section ready',
      () => settingsCdp.evaluate(`(() => {
        const grp = document.querySelector('[data-role="account-group-local"]');
        const k = document.querySelector('[data-role="byok-key-gemini-api"]');
        const m = document.querySelector('[data-role="byok-models-gemini-api"]');
        const s = document.querySelector('[data-role="byok-save-gemini-api"]');
        return location.href.includes('settings.html')
          && !!grp
          && !!k && !k.disabled && k.getClientRects().length > 0
          && !!m && !m.disabled && m.getClientRects().length > 0
          && !!s && !s.disabled && s.getClientRects().length > 0;
      })()`),
      15_000,
      100
    );

    const localDetailsClosed = await settingsCdp.evaluate(`(() => {
      const grp = document.querySelector('[data-role="account-group-local"]');
      return !!grp && grp.tagName === 'DETAILS' && grp.open === false;
    })()`);
    check(localDetailsClosed, 'Expected [data-role="account-group-local"] <details> with open === false');

    await settingsCdp.typeInto('[data-role="byok-key-gemini-api"]', 'AIzaTestLiveE2EKey1234');
    await settingsCdp.typeInto('[data-role="byok-models-gemini-api"]', 'gemini-2.5-pro');
    await settingsCdp.click('[data-role="byok-save-gemini-api"]');

    const keyClearedImmediately = await settingsCdp.evaluate(
      `document.querySelector('[data-role="byok-key-gemini-api"]').value === ''`
    );
    check(keyClearedImmediately, 'BYOK key input did not clear immediately on save');

    await until(
      'Gemini BYOK masked status',
      () => settingsCdp.evaluate(`(() => {
        const s = document.querySelector('[data-role="status-gemini-api"]');
        return s && (s.textContent || '').includes('••••1234');
      })()`),
      15_000,
      150
    );
    await captureShot(settingsCdp, screenshotsDir, '04-settings-accounts.png', { width: 1100, height: 900 });

    // Reload and verify custom models restored
    await settingsCdp.send('Page.reload', {});
    await delay(300);
    await until(
      'Settings accounts restored after reload',
      () => settingsCdp.evaluate(`(() => {
        const m = document.querySelector('[data-role="byok-models-gemini-api"]');
        const s = document.querySelector('[data-role="status-gemini-api"]');
        return !!m && !!s && m.value === 'gemini-2.5-pro' && (s.textContent || '').includes('••••1234');
      })()`),
      15_000,
      150
    );

    // Clear custom models and re-save
    await settingsCdp.evaluate(`(() => {
      const m = document.querySelector('[data-role="byok-models-gemini-api"]');
      m.focus();
      m.value = '';
      m.dispatchEvent(new Event('input', { bubbles: true }));
      m.dispatchEvent(new Event('change', { bubbles: true }));
    })()`);
    await settingsCdp.click('[data-role="byok-save-gemini-api"]');
    await until(
      'Gemini BYOK custom models cleared',
      () => settingsCdp.evaluate(`(async () => {
        const m = document.querySelector('[data-role="byok-models-gemini-api"]');
        if (!m || m.value !== '') return false;
        const r = await fetch('https://naru-api.localhost/v1/state?since=0');
        const st = await r.json().catch(() => null);
        const info = st && st.ai && Array.isArray(st.ai.providers)
          ? st.ai.providers.find(p => p.id === 'gemini-api' || p.provider === 'gemini-api')
          : null;
        if (!info) return true;
        const cm = info.custom_models || info.customModels;
        return !Array.isArray(cm) || cm.length === 0;
      })()`),
      15_000,
      150
    );

    // Disconnect Gemini BYOK
    await until(
      'Disconnect button visible',
      () => settingsCdp.evaluate(`(() => {
        const b = document.querySelector('[data-role="disconnect-gemini-api"]');
        return !!b && !b.hidden && !b.disabled;
      })()`),
      5_000,
      100
    );
    await settingsCdp.click('[data-role="disconnect-gemini-api"]');
    await until(
      'Gemini BYOK disconnected',
      () => settingsCdp.evaluate(`(() => {
        const s = document.querySelector('[data-role="status-gemini-api"]');
        const txt = s ? (s.textContent || '') : '';
        return txt.includes('API 키 미설정') || txt.includes('연결되지 않음');
      })()`),
      15_000,
      150
    );
    console.log('PASS [3/4] Settings #accounts BYOK & Local Disclosure');

    // -------------------------------------------------------------------------
    // Scenario 4: Vault Typo & Card Polish
    // -------------------------------------------------------------------------
    const vaultUrl = extOrigin + '/vault.html';
    const vaultCdp = settingsCdp;
    await vaultCdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1200,
      height: 800,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await vaultCdp.send('Page.navigate', { url: vaultUrl });

    const railText = await until(
      'Vault rail sections',
      () => vaultCdp.evaluate(`(() => {
        if (!location.href.includes('vault.html')) return null;
        const nav = document.getElementById('vault-rail-sections');
        return nav ? (nav.textContent || '') : null;
      })()`),
      15_000,
      100
    );
    check(
      railText.includes('카드 결제 금고') && !railText.includes('1카드 결제 금고'),
      'Vault rail text invalid: ' + JSON.stringify(railText)
    );
    await captureShot(vaultCdp, screenshotsDir, '05-vault.png', { width: 1200, height: 800 });
    console.log('PASS [4/4] Vault Typo & Card Polish');
  } finally {
    for (const cdp of open) cdp.close();
  }
}

async function main() {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const opts = parseArgs(process.argv.slice(2));
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const appExe = resolveAppPath(project, opts.app);
  const screenshotsDir = opts.screenshots ? path.resolve(opts.screenshots) : null;

  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'p3-live-'));
  const port = await reservePort();
  const record = startApp(project, appExe, profile, port);

  let passed = false;
  try {
    await until(
      'Debug endpoint',
      () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version', {
        signal: AbortSignal.timeout(1000),
      }).then(r => r.ok),
      30_000
    );
    await runScenarios(port, screenshotsDir);
    passed = true;
  } finally {
    const clean = await stopApp(record);
    const logFile = path.join(profile, 'naru-host.log');
    const logLines = fs.existsSync(logFile) ? fs.readFileSync(logFile, 'utf8').trim().split('\n') : [];
    const cleanShutdown = clean && logLines.length > 0 && /clean shutdown/.test(logLines[logLines.length - 1]);
    if (passed && !opts.keep) {
      removeOwn(root, profile, /^p3-live-[A-Za-z0-9_-]+$/);
    }
    if (passed && !cleanShutdown) {
      throw new CheckFailure(
        'App did not shut down cleanly (exitCode=' + record.exitCode + ', tail=' + logLines.slice(-3).join(' | ') + ')'
      );
    }
  }
  console.log('ALL P3 LIVE E2E CHECKS PASSED');
}

if (require.main === module) {
  main().catch(err => {
    console.error('FAILED:', err instanceof CheckFailure ? err.message : (err && err.stack) || err);
    process.exit(1);
  });
}
