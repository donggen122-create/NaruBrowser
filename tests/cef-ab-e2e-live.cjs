'use strict';

// Live CDP E2E verification for A+B 4-Feature Track:
//   1. MRU Tab Stack, cycle_mru_tab & Switcher UI
//   2. usage-report.html BYOK Custom Pricing Persistence & Report API
//   3. sidepanel.html Research Compare PDF [p.N] Jump
//   4. settings.html#downloads BITS Retry Handoff & #devices Channel Webhook Ceiling/Presets
//
// Usage:
//   node tests/cef-ab-e2e-live.cjs [--app=<path>] [--keep]

const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { once } = require('node:events');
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
  const opts = { app: null, keep: false };
  for (const arg of argv) {
    if (arg.startsWith('--app=')) opts.app = arg.slice('--app='.length);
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

function startApp(appExe, profile, port, spawnedPids) {
  const temp = path.join(profile, 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_STRIP) delete env[name];
  env.NARU_AGENT_RT = '1';
  env.NARU_TEST_RT_FIXTURE = 'echo';

  const child = H.spawnApp(
    appExe,
    ['--profile=' + profile, '--naru-debug-port=' + port, '--disable-background-networking', '--url=chrome://newtab/'],
    { cwd: path.dirname(appExe), stdio: 'ignore', env }
  );
  if (child.pid) spawnedPids.add(child.pid);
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

// Frame chrome / Views pane targets (`frame-shell.html`, `sidepanel.html`) may report
// `type: "other"` instead of `type: "page"`, so match across all target types.
async function attachAnyTarget(port, predicate, label, timeout = 25_000) {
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
  fs.rmSync(real, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  return !fs.existsSync(real);
}

async function clickControl(cdp, selector) {
  try {
    await cdp.click(selector);
  } catch (err) {
    if (!/Pointer would not hit element|Element not clickable/.test(String(err && err.message))) throw err;
    const ok = await cdp.evaluate(`(() => {
      const e = document.querySelector(${JSON.stringify(selector)});
      if (!e || e.disabled) return false;
      e.click();
      return true;
    })()`, { gesture: true });
    check(ok, 'Control click failed for ' + selector);
  }
}

async function setFieldValue(cdp, selector, value) {
  const ok = await cdp.evaluate(`(() => {
    const e = document.querySelector(${JSON.stringify(selector)});
    if (!e) return false;
    e.focus?.();
    e.value = ${JSON.stringify(String(value))};
    e.dispatchEvent(new Event('input', { bubbles: true }));
    e.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  })()`, { gesture: true });
  check(ok, 'Failed to set field value for ' + selector);
}

async function startFixtureServer() {
  const hits = new Map();
  const makePageHtml = n => `<!doctype html>
<html lang="ko">
<head><meta charset="utf-8"><title>Naru E2E Page ${n}</title></head>
<body><main><h1>Naru AB E2E Page ${n}</h1><p>Test fixture page ${n}.</p></main></body>
</html>`;
  const docHtml = `<!doctype html>
<html lang="ko">
<head><meta charset="utf-8"><title>Naru E2E Doc PDF</title></head>
<body><main><h1>Naru Research Compare PDF Target</h1><p>Page 14 citation target fixture.</p></main></body>
</html>`;

  const server = http.createServer((req, res) => {
    const parsed = new URL(req.url, 'http://127.0.0.1');
    const key = parsed.pathname + parsed.search;
    hits.set(key, (hits.get(key) || 0) + 1);
    if (parsed.pathname === '/favicon.ico') {
      res.writeHead(404).end();
      return;
    }
    if (parsed.pathname === '/page') {
      const n = parsed.searchParams.get('n') || '1';
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(makePageHtml(n));
      return;
    }
    if (parsed.pathname === '/doc.pdf') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(docHtml);
      return;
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

async function runScenarios(port, fixture) {
  const open = [];
  try {
    // Attach to topbar frame-shell target (`type: "other"` Views pane or page)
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

    await until(
      'frame-shell naruApi & overflow button ready',
      () => frameCdp.evaluate(`Boolean(
        typeof window.naruApi === 'function' &&
        document.querySelector('[data-role="frame-overflow-btn"]')
      )`),
      15_000
    );

    const framePost = payload => frameCdp.evaluate(`window.naruApi("POST", "/v1/frame", ${JSON.stringify(payload)})`);
    const frameGet = () => frameCdp.evaluate('window.naruApi("GET", "/v1/frame")');

    // -------------------------------------------------------------------------
    // Scenario 1: MRU Tab Stack, cycle_mru_tab & Switcher UI
    // -------------------------------------------------------------------------
    const page1Url = fixture.origin + '/page?n=1';
    const page2Url = fixture.origin + '/page?n=2';
    const page3Url = fixture.origin + '/page?n=3';

    const create1 = await framePost({ action: 'create_tab', url: page1Url, activate: true });
    check(create1 && create1.status === 200, 'create_tab page 1 failed: ' + JSON.stringify(create1));
    const create2 = await framePost({ action: 'create_tab', url: page2Url, activate: true });
    check(create2 && create2.status === 200, 'create_tab page 2 failed: ' + JSON.stringify(create2));

    const tabsReady = await until('Pages 1 and 2 created in frame', async () => {
      const rep = await frameGet();
      const win = rep?.json?.window;
      const tabs = win?.tabs || [];
      const t1 = tabs.find(t => t.url === page1Url);
      const t2 = tabs.find(t => t.url === page2Url);
      return (t1 && t2 && win.active_tab_id === t2.id) ? { win, t1, t2 } : null;
    }, 15_000, 150);

    // Switch back to tab 1 so MRU stack becomes [tab1, tab2, ...]
    const act1 = await framePost({ action: 'activate_tab', tab_id: tabsReady.t1.id });
    check(act1 && act1.status === 200, 'activate_tab page 1 failed: ' + JSON.stringify(act1));

    const mruBeforeCycle = await until('window.mru_tab_ids reflects tab1 -> tab2 order', async () => {
      const rep = await frameGet();
      const win = rep?.json?.window;
      const mru = win?.mru_tab_ids;
      return (
        win?.active_tab_id === tabsReady.t1.id &&
        Array.isArray(mru) &&
        mru.length >= 2 &&
        mru[0] === tabsReady.t1.id &&
        mru[1] === tabsReady.t2.id
      ) ? mru : null;
    }, 10_000, 100);
    check(mruBeforeCycle[0] === tabsReady.t1.id && mruBeforeCycle[1] === tabsReady.t2.id, 'Unexpected MRU stack');

    // Invoke cycle_mru_tab with offset: 1 -> active tab switches cleanly back to tab 2
    const cycleRes = await framePost({ action: 'cycle_mru_tab', offset: 1 });
    check(cycleRes && cycleRes.status === 200, 'cycle_mru_tab failed: ' + JSON.stringify(cycleRes));
    await until('cycle_mru_tab activated tab 2', async () => {
      const rep = await frameGet();
      const win = rep?.json?.window;
      return win?.active_tab_id === tabsReady.t2.id && Array.isArray(win?.mru_tab_ids) && win.mru_tab_ids[0] === tabsReady.t2.id;
    }, 10_000, 100);

    // Open overflow bar -> click MRU button -> verify switcher & list items render
    await clickControl(frameCdp, '[data-role="frame-overflow-btn"]');
    await until('Overflow bar visible', () => frameCdp.evaluate(`(() => {
      const bar = document.querySelector('[data-role="frame-overflow-bar"]');
      const btn = document.querySelector('[data-role="frame-mru-btn"]');
      return Boolean(bar && !bar.hidden && btn);
    })()`), 5_000, 100);

    await clickControl(frameCdp, '[data-role="frame-mru-btn"]');
    const mruUiCount = await until('MRU switcher and list rendered', () => frameCdp.evaluate(`(() => {
      const sw = document.querySelector('[data-role="frame-mru-switcher"]');
      const list = document.querySelector('[data-role="frame-mru-list"]');
      const items = list ? list.querySelectorAll('[data-role="frame-mru-item"]') : [];
      return (sw && !sw.hidden && list && items.length >= 2) ? items.length : 0;
    })()`), 5_000, 100);
    check(mruUiCount >= 2, 'Expected >= 2 MRU switcher items, got ' + mruUiCount);

    // Close MRU switcher and overflow bar cleanly
    await clickControl(frameCdp, '[data-role="frame-mru-close"]');
    await until('MRU switcher closed', () => frameCdp.evaluate(`(() => {
      const sw = document.querySelector('[data-role="frame-mru-switcher"]');
      return !sw || sw.hidden;
    })()`), 5_000, 100);
    const overflowStillOpen = await frameCdp.evaluate(`(() => {
      const bar = document.querySelector('[data-role="frame-overflow-bar"]');
      return Boolean(bar && !bar.hidden);
    })()`);
    if (overflowStillOpen) {
      await clickControl(frameCdp, '[data-role="frame-overflow-close"]');
      await until('Overflow bar closed', () => frameCdp.evaluate(`(() => {
        const bar = document.querySelector('[data-role="frame-overflow-bar"]');
        return !bar || bar.hidden;
      })()`), 5_000, 100);
    }
    console.log('PASS [1/4] MRU Tab Stack, cycle_mru_tab & Switcher UI');

    // -------------------------------------------------------------------------
    // Scenario 2: usage-report.html BYOK Custom Pricing Persistence & Report API
    // -------------------------------------------------------------------------
    const openUsage = await framePost({ action: 'open_naru_page', page: 'usage-report.html' });
    check(openUsage && openUsage.status === 200, 'open_naru_page usage-report.html failed: ' + JSON.stringify(openUsage));

    const usageAttached = await attachAnyTarget(
      port,
      t => typeof t.url === 'string' && t.url.startsWith(extOrigin + '/usage-report.html'),
      'usage-report.html target',
      20_000
    );
    open.push(usageAttached.cdp);
    const usageCdp = usageAttached.cdp;
    await usageCdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });

    await until('usage-report custom pricing box ready', () => usageCdp.evaluate(`Boolean(
      document.getElementById('usage-custom-pricing-box') &&
      document.getElementById('usage-custom-pricing-form') &&
      document.getElementById('usage-custom-save')
    )`), 15_000, 100);

    await usageCdp.evaluate(`(() => {
      const box = document.getElementById('usage-custom-pricing-box');
      if (box && !box.open) box.open = true;
    })()`);
    await setFieldValue(usageCdp, '#usage-custom-provider', 'openai-api');
    await setFieldValue(usageCdp, '#usage-custom-model', 'gpt-e2e-custom');
    await setFieldValue(usageCdp, '#usage-custom-input', '3.5');
    await setFieldValue(usageCdp, '#usage-custom-output', '14');
    await setFieldValue(usageCdp, '#usage-custom-cache-read', '0.35');
    await setFieldValue(usageCdp, '#usage-custom-cache-write', '0');
    await clickControl(usageCdp, '#usage-custom-save');

    await until('Custom pricing entry saved and rendered', () => usageCdp.evaluate(`(() => {
      const status = document.getElementById('usage-custom-status')?.textContent || '';
      const item = document.querySelector('[data-custom-key="openai-api::gpt-e2e-custom"]');
      return status.includes('저장') && Boolean(item);
    })()`), 10_000, 100);

    // Reload page to prove chrome.storage.local persistence
    await usageCdp.send('Page.reload', {});
    await delay(250);
    await until('Custom pricing restored from chrome.storage.local after reload', () => usageCdp.evaluate(`(() => {
      const item = document.querySelector('[data-custom-key="openai-api::gpt-e2e-custom"]');
      return Boolean(item && (item.textContent || '').includes('gpt-e2e-custom'));
    })()`), 15_000, 150);

    // Submit #usage-form and verify /v1/usage-report returns 200 OK
    const apiReportRes = await usageCdp.evaluate(`(async () => {
      const from = document.getElementById('usage-from').value;
      const to = document.getElementById('usage-to').value;
      const fromMs = Date.parse(from + 'T00:00:00Z');
      const untilMs = Date.parse(to + 'T00:00:00Z') + 86400000;
      const r = await window.naruApi('POST', '/v1/usage-report', { from_ms: fromMs, until_ms: untilMs });
      return { status: r.status, hasRows: Array.isArray(r.json?.rows) };
    })()`);
    check(apiReportRes && apiReportRes.status === 200 && apiReportRes.hasRows, 'POST /v1/usage-report failed: ' + JSON.stringify(apiReportRes));

    await clickControl(usageCdp, '#usage-read');
    await until('#usage-form submission finished cleanly', () => usageCdp.evaluate(`(() => {
      const btn = document.getElementById('usage-read');
      const st = document.getElementById('usage-status')?.textContent || '';
      return Boolean(btn && !btn.disabled && (st.includes('집계 항목') || st.includes('집계할 응답이 없습니다')));
    })()`), 15_000, 150);

    // Remove custom pricing entry cleanly
    await usageCdp.evaluate(`(() => {
      const box = document.getElementById('usage-custom-pricing-box');
      if (box && !box.open) box.open = true;
    })()`);
    await clickControl(usageCdp, '[data-role="usage-custom-remove"][data-key="openai-api::gpt-e2e-custom"]');
    await until('Custom pricing entry removed from UI & storage', () => usageCdp.evaluate(`(async () => {
      const item = document.querySelector('[data-custom-key="openai-api::gpt-e2e-custom"]');
      if (item) return false;
      const stored = await chrome.storage.local.get(['naru.usage.customPricing.v1']);
      const map = stored?.['naru.usage.customPricing.v1'] || {};
      return !Object.prototype.hasOwnProperty.call(map, 'openai-api::gpt-e2e-custom');
    })()`), 10_000, 100);
    console.log('PASS [2/4] usage-report.html BYOK Custom Pricing Persistence & Report API');

    // -------------------------------------------------------------------------
    // Scenario 3: sidepanel.html Research Compare PDF [p.N] Jump
    // -------------------------------------------------------------------------
    const openSideRes = await framePost({ action: 'set_sidepanel_open', open: true });
    check(openSideRes && openSideRes.status === 200, 'set_sidepanel_open(true) failed: ' + JSON.stringify(openSideRes));

    const sideAttached = await attachAnyTarget(
      port,
      t => typeof t.url === 'string' && t.url.includes('/sidepanel.html'),
      'SidePanel target',
      20_000
    );
    open.push(sideAttached.cdp);
    const sideCdp = sideAttached.cdp;
    await sideCdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });

    const compareTabSelector = '[data-role="panel-tab-compare"], [data-role="panel-view-compare"]';
    await until('Sidepanel compare tab button ready', () => sideCdp.evaluate(`Boolean(
      document.querySelector(${JSON.stringify(compareTabSelector)})
    )`), 15_000, 100);
    await clickControl(sideCdp, compareTabSelector);

    await until('Research Compare panel visible', () => sideCdp.evaluate(`(() => {
      const rc = document.querySelector('.rc-panel');
      return Boolean(rc && !rc.closest('[hidden]') && document.querySelector('[data-role="rc-kind"]'));
    })()`), 10_000, 100);

    const pdfUrl = fixture.origin + '/doc.pdf';
    const expectedJumpUrl = pdfUrl + '#page=14';
    await setFieldValue(sideCdp, '[data-role="rc-kind"]', 'pdf_document');
    await setFieldValue(sideCdp, '[data-role="rc-title"]', 'E2E Research PDF');
    await setFieldValue(sideCdp, '[data-role="rc-url"]', pdfUrl);
    await setFieldValue(sideCdp, '[data-role="rc-page-label"]', 'p.14');
    await setFieldValue(sideCdp, '[data-role="rc-content"]', '지연 시간은 15ms 이하이며 인증 방식은 Ed25519 서명을 사용합니다.');
    await clickControl(sideCdp, '[data-role="rc-add-source"]');

    await until('PDF source added to Research Compare list', () => sideCdp.evaluate(`(() => {
      const items = document.querySelectorAll('[data-role="rc-source-list"] > li');
      return items.length >= 1 && (items[0].textContent || '').includes('E2E Research PDF');
    })()`), 5_000, 100);

    const runBtnSelector = '[data-role="rc-run"], [data-role="rc-run-btn"]';
    await clickControl(sideCdp, runBtnSelector);

    await until('Research Compare citation jump button rendered', () => sideCdp.evaluate(`(() => {
      const res = document.querySelector('[data-role="rc-results"]');
      const btn = document.querySelector('[data-role="rc-citation-jump"]');
      return Boolean(res && !res.hidden && btn && btn.getAttribute('data-jump-url') === ${JSON.stringify(expectedJumpUrl)});
    })()`), 15_000, 150);

    await clickControl(sideCdp, '[data-role="rc-citation-jump"]');

    const jumpedTab = await until('PDF citation jump opened tab at #page=14', async () => {
      const rep = await frameGet();
      const tabs = rep?.json?.window?.tabs || [];
      return tabs.find(t => t.url === expectedJumpUrl) || null;
    }, 15_000, 150);
    check(Boolean(jumpedTab), 'Expected new tab at ' + expectedJumpUrl);

    await framePost({ action: 'set_sidepanel_open', open: false });
    console.log('PASS [3/4] sidepanel.html Research Compare PDF [p.N] Jump');

    // -------------------------------------------------------------------------
    // Scenario 4: settings.html#downloads BITS Retry Handoff & #devices Channel Webhook Ceiling/Presets
    // -------------------------------------------------------------------------
    const hitsBeforeSettings = fixture.hits.get('/page?n=3') || 0;
    await usageCdp.evaluate(`chrome.storage.session.set({ naru_pending_durable_url: ${JSON.stringify(page3Url)} })`);
    const storedBefore = await usageCdp.evaluate(`chrome.storage.session.get('naru_pending_durable_url')`);
    check(storedBefore && storedBefore.naru_pending_durable_url === page3Url, 'Failed to seed chrome.storage.session naru_pending_durable_url');

    await usageCdp.send('Page.navigate', { url: extOrigin + '/settings.html#downloads' });
    await until('settings.html#downloads durable URL pre-filled and consumed', () => usageCdp.evaluate(`(async () => {
      if (!location.href.includes('settings.html')) return false;
      const input = document.querySelector('[data-role="durable-download-url"]');
      if (!input || input.closest('[hidden]') || input.value !== ${JSON.stringify(page3Url)}) return false;
      const after = await chrome.storage.session.get('naru_pending_durable_url');
      return !after || after.naru_pending_durable_url === undefined;
    })()`), 15_000, 150);

    // Ensure durable handoff pre-filled without auto-downloading/fetching page3Url
    await delay(300);
    check((fixture.hits.get('/page?n=3') || 0) === hitsBeforeSettings, 'Durable download URL auto-fetched unexpectedly');

    // Switch to #devices section and verify webhook ceiling & preset hints
    await usageCdp.evaluate(`(() => {
      const link = document.querySelector('a[href="#devices"]');
      if (link) link.click();
      else location.hash = '#devices';
    })()`);

    const initialCeilingAndHint = await until('settings.html#devices webhook ceiling & preset controls ready', () => usageCdp.evaluate(`(() => {
      const ceiling = document.querySelector('[data-role="webhook-section-ceiling"]');
      const select = document.querySelector('[data-role="webhook-preset-select"]');
      const hint = document.querySelector('[data-role="webhook-preset-hint"]');
      if (!ceiling || ceiling.closest('[hidden]') || !select || !hint) return null;
      const ceilingText = (ceiling.textContent || '').trim();
      const hintText = (hint.textContent || '').trim();
      return ceilingText && hintText ? { ceilingText, hintText, value: select.value } : null;
    })()`), 15_000, 150);
    check(initialCeilingAndHint.ceilingText.includes('실행 권한 상한'), 'Unexpected webhook ceiling text: ' + initialCeilingAndHint.ceilingText);

    await setFieldValue(usageCdp, '[data-role="webhook-preset-select"]', 'slack');
    const slackHint = await until('Webhook preset hint updated for slack', () => usageCdp.evaluate(`(() => {
      const select = document.querySelector('[data-role="webhook-preset-select"]');
      const hint = document.querySelector('[data-role="webhook-preset-hint"]');
      const txt = hint ? (hint.textContent || '').trim() : '';
      return select && select.value === 'slack' && txt && txt !== ${JSON.stringify(initialCeilingAndHint.hintText)} ? txt : null;
    })()`), 5_000, 100);

    await setFieldValue(usageCdp, '[data-role="webhook-preset-select"]', 'telegram');
    const telegramHint = await until('Webhook preset hint updated for telegram', () => usageCdp.evaluate(`(() => {
      const select = document.querySelector('[data-role="webhook-preset-select"]');
      const hint = document.querySelector('[data-role="webhook-preset-hint"]');
      const txt = hint ? (hint.textContent || '').trim() : '';
      return select && select.value === 'telegram' && txt && txt !== ${JSON.stringify(slackHint)} ? txt : null;
    })()`), 5_000, 100);
    check(slackHint !== telegramHint, 'Webhook preset hints did not differ across presets');
    console.log('PASS [4/4] settings.html#downloads BITS Retry Handoff & #devices Channel Webhook Ceiling/Presets');
  } finally {
    for (const cdp of open) cdp.close();
  }
}

async function main() {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const opts = parseArgs(process.argv.slice(2));
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const appExe = resolveAppPath(project, opts.app);

  const tmpRoot = os.tmpdir();
  const profile = fs.mkdtempSync(path.join(tmpRoot, 'naru-ab-e2e-'));
  const port = await reservePort();
  const fixture = await startFixtureServer();
  const spawnedPids = new Set();
  const record = startApp(appExe, profile, port, spawnedPids);

  let passed = false;
  try {
    await until(
      'Debug endpoint',
      () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version', {
        signal: AbortSignal.timeout(1000),
      }).then(r => r.ok),
      30_000
    );
    await runScenarios(port, fixture);
    passed = true;
  } finally {
    await fixture.close().catch(() => {});
    const clean = await stopApp(record);
    const logFile = path.join(profile, 'naru-host.log');
    const logLines = fs.existsSync(logFile) ? fs.readFileSync(logFile, 'utf8').trim().split(/\r?\n/) : [];
    const cleanShutdown = clean && logLines.length > 0 && /clean shutdown/.test(logLines[logLines.length - 1]);

    if (passed && !opts.keep) {
      removeOwn(tmpRoot, profile, /^naru-ab-e2e-[A-Za-z0-9_-]+$/);
    }

    const pidList = Array.from(spawnedPids).filter(p => Number.isInteger(p) && p > 0);
    let strayProcessCount = 0;
    if (pidList.length > 0) {
      const strayCheck = spawnSync('powershell.exe', [
        '-NoProfile', '-Command',
        `@(Get-Process -Id ${pidList.join(',')} -ErrorAction SilentlyContinue).Count`,
      ], { encoding: 'utf8', windowsHide: true });
      strayProcessCount = strayCheck.status === 0
        ? Number.parseInt((strayCheck.stdout || '').trim(), 10)
        : -1;
    }

    if (passed && !cleanShutdown) {
      throw new CheckFailure(
        'App did not shut down cleanly (exitCode=' + record.exitCode + ', tail=' + logLines.slice(-3).join(' | ') + ')'
      );
    }
    if (passed && strayProcessCount !== 0) {
      throw new CheckFailure('Stray spawned processes remain: strayProcessCount=' + strayProcessCount);
    }
  }
  console.log('ALL AB LIVE E2E CHECKS PASSED');
}

if (require.main === module) {
  main().catch(err => {
    console.error('FAILED:', err instanceof CheckFailure ? err.message : (err && err.stack) || err);
    process.exit(1);
  });
}
