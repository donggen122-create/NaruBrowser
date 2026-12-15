'use strict';

// Focused CEF run with a new profile. No service sign-in or external page navigation.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const G = require('./cef-settings-live.cjs');

async function exercise(exe, out) {
  assert.ok(exe && fs.existsSync(exe), 'Pass the debug bundle naru-cef.exe');
  if (out) fs.mkdirSync(out, { recursive: true });
  const reserve = http.createServer();
  await new Promise((resolve, reject) => reserve.once('error', reject).listen(0, '127.0.0.1', resolve));
  const port = reserve.address().port;
  await new Promise(resolve => reserve.close(resolve));
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'naru-navigation-'));
  const profile = path.join(tmp, 'profile');
  fs.mkdirSync(profile);
  const child = H.spawnApp(path.resolve(exe),
    ['--profile=' + profile, '--naru-debug-port=' + port, '--disable-background-networking'],
    { cwd: path.dirname(path.resolve(exe)), stdio: 'ignore', env: { ...process.env, NARU_NATIVE_CHROME: '0' } });
  const clients = [];
  const attach = part => H.until('target ' + part, async () => {
    const target = (await H.listTargets(port)).find(t => t.webSocketDebuggerUrl && t.url.includes(part));
    if (!target) return null;
    const client = await H.Cdp.connect(target.webSocketDebuggerUrl, port);
    clients.push(client);
    return client;
  });
  const wait = (page, expr) => H.until(expr, () => page.evaluate(expr), 9000);
  const size = async (page, width, height, dark = false) => {
    await page.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
    await page.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: dark ? 'dark' : 'light' }] });
    await page.evaluate('document.fonts.ready.then(() => true)');
    await H.delay(120);
  };
  const capture = async (page, name) => {
    const overflow = await page.evaluate(`[document.documentElement, ...document.querySelectorAll(
      '.settings-rail, .settings-rail-nav, .settings-scroller, .settings-content, .frame-ctx-menu, .start-inner, .start-tools'
    )].filter(el => el.clientWidth && el.scrollWidth > el.clientWidth + 1).map(el => el.className || el.tagName)`);
    assert.deepEqual(overflow, [], name + ' horizontal overflow');
    if (out) fs.writeFileSync(path.join(out, name + '.png'), await H.screenshot(page));
  };
  try {
    const side = await attach('pane=sidebar');
    const start = await attach('/newtab.html');
    const options = '[data-role=start-options-button]';
    await wait(start, 'document.querySelector("[data-role=start-options-button]")?.offsetWidth > 0');
    await size(start, 940, 670);
    await capture(start, 'newtab');
    await size(start, 320, 670, true);
    await capture(start, 'newtab-narrow-dark');
    await start.click(options);
    await wait(start, '!!document.querySelector(".start-options-panel:popover-open")');
    await capture(start, 'newtab-options-narrow-dark');
    await start.key('Escape', 'Escape', 27);
    await size(start, 920, 720);
    await start.evaluate(`(async () => {
      await chrome.storage.local.set({ 'naru.newtab.shortcuts.v1': ['문서 보관함', '나루 프로젝트', '자료실'].map(
        (title, i) => ({ id: 'test' + i, title, url: 'https://link' + i + '.example.test/' })) });
      for (const site of ['notes', 'design', 'news']) {
        for (const n of [1, 2]) await chrome.history.addUrl({ url: 'https://' + site + '.example.test/page' + n });
      }
    })()`);
    const sites = 'document.querySelectorAll("[data-role=start-top-site]").length';
    await wait(start, sites + ' === 3 && document.querySelectorAll("[data-role=shortcut-open]").length === 3');
    await capture(start, 'newtab-sites');
    await start.click(options);
    await capture(start, 'newtab-options');
    const position = () => start.evaluate(`(() => {
      const r = document.querySelector('[data-role=start-top-sites-toggle]').getBoundingClientRect();
      return [Math.round(r.x), Math.round(r.y)];
    })()`);
    const before = await position();
    for (const kind of ['top-sites', 'suggest']) {
      const selector = '[data-role=start-' + kind + '-toggle]';
      for (const on of [false, true]) {
        await start.click(selector);
        await wait(start, `document.querySelector("${selector}").getAttribute("aria-pressed") === "${on}"`);
        if (kind === 'top-sites') await wait(start, sites + (on ? ' === 3' : ' === 0'));
        assert.deepEqual(await position(), before, 'Keep the switch under the pointer');
      }
    }
    await start.key('Escape', 'Escape', 27);
    await start.click('[data-role=open-settings]');

    const page = await attach('/settings.html');
    const directory = '.settings-directory-toggle';
    const route = suffix => wait(page, `location.href.endsWith("${suffix}") && !!document.querySelector(".settings-content-title")`);
    const openPage = async (id, suffix) => {
      await page.click(directory);
      await page.click(`.settings-rail-link[data-page="${id}"]:not([inert] *)`);
      await route(suffix);
      assert.equal(await page.evaluate('document.querySelector(".settings-directory-toggle").getAttribute("aria-expanded")'), 'false');
    };
    await wait(page, '!!document.querySelector(".settings-content-section")');
    for (const [width, color] of [[1280, 'light'], [720, 'dark']]) {
      const viewport = { width, height: 860 };
      await G.metrics(page, viewport, color);
      assert.deepEqual(G.layoutFailures(await G.measure(page), viewport, color, 'general'), []);
    }
    await size(page, 1190, 775);
    await capture(page, 'settings');
    await page.click(directory);
    await capture(page, 'settings-directory');
    await page.key('Escape', 'Escape', 27);
    await wait(page, 'document.activeElement.matches(".settings-directory-toggle[aria-expanded=false]")');
    await page.click('.settings-topic[data-topic=shield]');
    await route('#privacy');
    await page.click('[data-page=passwords]');
    await route('vault.html#settings-passwords');
    await size(page, 540, 740, true);
    await capture(page, 'settings-passwords');
    await openPage('general', 'settings.html#general');
    await size(page, 375, 740, true);
    await capture(page, 'settings-narrow-dark');
    await page.click('input[aria-label="설정 검색"]');
    await page.send('Input.insertText', { text: '상황 인식 사용' });
    await wait(page, '!!document.querySelector(".settings-search-option")');
    await capture(page, 'settings-search-narrow-dark');
    await page.key('ArrowDown', 'ArrowDown', 40);
    await page.key('Enter', 'Enter', 13);
    await route('context-activity.html#settings-context');
    await wait(page, '!!document.querySelector("#settings-row-context-enabled[data-highlighted]")');
    await size(page, 780, 740);
    await capture(page, 'settings-context');
    await openPage('memory-history', 'settings.html#memory-history');
    await page.evaluate('history.back()');
    await route('context-activity.html#settings-context');
    await page.evaluate('history.forward()');
    await route('settings.html#memory-history');
    await page.click(directory);
    await page.click('.settings-rail-extension');
    await wait(page, 'location.hash === "#extensions"');
    await openPage('general', 'settings.html#general');

    await size(side, 256, 740);
    await side.click('[data-role=frame-tabs] [data-tab-id]:first-child .frame-item-btn', 'right');
    await wait(side, 'document.querySelectorAll(".frame-ctx-quick button").length === 3');
    await H.delay(200);
    await capture(side, 'sidebar-menu');
    await side.click('[data-role=tab-op-pin]');
    await wait(side, '!!document.querySelector("[data-role=frame-pinned-tab]")');
    await capture(side, 'sidebar');
    const summary = '.frame-pinned-disclosure summary';
    await side.click(summary);
    await wait(side, '!document.querySelector(".frame-pinned-disclosure").open');
    await side.click(summary);
    await side.click('[data-role=frame-pinned-tab]');
    await wait(side, '!!document.querySelector(".frame-pinned-tile.is-active")');
    await size(side, 188, 534, true);
    await side.click('[data-role=frame-pinned-tab]', 'right');
    await H.delay(220);
    assert.ok(await side.evaluate(`(() => {
      const r = document.querySelector('.frame-ctx-menu').getBoundingClientRect();
      return r.left >= 0 && r.top >= 0 && r.right <= innerWidth && r.bottom <= innerHeight;
    })()`), 'Context menu must fit the narrow sidebar');
    await capture(side, 'sidebar-menu-narrow-dark');
    await side.click('[data-role=tab-op-pin]');
    await wait(side, '!document.querySelector("[data-role=frame-pinned-tab]")');
    await side.click('[data-role=frame-side-mode-chats]');
    await side.key('ArrowLeft', 'ArrowLeft', 37);
    await wait(side, 'document.querySelector("[data-role=frame-side-mode-tabs]").getAttribute("aria-selected") === "true"');
    console.log('PASS new tab display, settings topics and protected routes, pinned tabs and narrow menu');
  } finally {
    clients.forEach(client => client.close());
    if (child.exitCode === null) await H.browserClose(port).catch(() => {});
    await H.until('close', () => child.exitCode !== null, 7000).catch(() => child.kill());
    if (child.exitCode !== null && path.dirname(tmp) === path.resolve(os.tmpdir()) &&
        /^naru-navigation-[a-zA-Z0-9]+$/.test(path.basename(tmp)) && !fs.lstatSync(tmp).isSymbolicLink()) {
      fs.rmSync(tmp, { recursive: true, force: true, maxRetries: 4, retryDelay: 250 });
    }
  }
}

if (require.main === module) exercise(process.argv[2], process.argv[3]).catch(error => {
  console.error(error);
  process.exitCode = 1;
});
