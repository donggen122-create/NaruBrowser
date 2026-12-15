'use strict';

const { Cdp, attach, check, listTargets, openTab, until } = require('./cef-cdp.cjs');

module.exports = async function installedWebApp({ page, restart, getPort, fixtureUrl, nativeMenuAction, clients, report }) {
  const url = new URL(fixtureUrl);
  check(url.protocol === 'http:' && url.hostname === '127.0.0.1' && url.port &&
    url.pathname === '/pwa/' && !url.username && !url.password && !url.search && !url.hash,
    'Expected the disposable loopback web app fixture');
  const manifestId = url.href;
  const managerUrl = 'chrome://apps/';
  const fixtureName = 'Naru fixture app';
  const result = report.installedWebApp = {};

  async function browserClient() {
    const port = getPort();
    const response = await fetch('http://127.0.0.1:' + port + '/json/version', { signal: AbortSignal.timeout(2000) });
    check(response.ok, 'Fixture browser debugger unavailable');
    const version = await response.json();
    const browser = await Cdp.connect(version.webSocketDebuggerUrl, port);
    clients.push(browser);
    return browser;
  }

  async function appManager() {
    const port = getPort();
    const opened = await openTab(port, managerUrl);
    const { cdp } = await attach(port, target => target.id === opened.id && target.url === managerUrl, 'native app manager');
    clients.push(cdp);
    await until('Native app manager loaded', () => cdp.evaluate(
      "document.readyState === 'complete' && !!document.querySelector('app-list')?.shadowRoot"));
    return cdp;
  }

  async function fixtureApp(manager) {
    // Ask the same backend the app list uses so an empty list means the load finished.
    const apps = await manager.evaluate(`(async () => {
      const { browserProxyFactory } = await import('./app_home.mojom-webui.js');
      const { appList } = await browserProxyFactory.getInstance().handler.getApps();
      return appList.filter(app => (app.startUrl?.url ?? app.startUrl) === ${JSON.stringify(url.href)});
    })()`);
    check(apps.length <= 1, 'Multiple apps have the disposable fixture start URL');
    const [app] = apps;
    if (app) check(app.name === fixtureName && /^[a-p]{32}$/.test(app.id), 'Unexpected fixture app entry');
    return app;
  }

  async function uninstallFixture(manager, app) {
    check(app.isLocallyInstalled && app.mayUninstall, 'Fixture app has no uninstall action');
    await manager.send('Page.bringToFront');
    await until('Fixture uninstall command in the native app manager', () => manager.evaluate(`(() => {
      const tile = document.querySelector('app-list')?.shadowRoot?.getElementById(${JSON.stringify(app.id)});
      if ((tile?.appInfo?.startUrl?.url ?? tile?.appInfo?.startUrl) !== ${JSON.stringify(url.href)}) return false;
      const button = tile.shadowRoot?.getElementById('uninstall');
      if (!button || button.hidden || button.disabled) return false;
      if (!tile.shadowRoot?.getElementById('menu')?.open) tile.dispatchEvent(new CustomEvent('contextmenu'));
      if (!tile.shadowRoot?.getElementById('menu')?.open) return false;
      button.click();
      return true;
    })()`, { gesture: true }));
    const removed = await nativeMenuAction(manager, 'UninstallPwa');
    check(removed === 'invoked', 'UninstallPwa: ' + removed);
  }

  async function windowId(browser, targetId) {
    const result = await browser.send('Browser.getWindowForTarget', { targetId }, 5000);
    check(Number.isInteger(result.windowId), 'Missing browser window ID for fixture target');
    return result.windowId;
  }

  async function ordinaryFixture(browser) {
    const settings = await page('settings');
    const { targetInfo } = await settings.send('Target.getTargetInfo');
    const settingsWindowId = await windowId(browser, targetInfo.targetId);
    const regular = await settings.evaluate('chrome.windows.getCurrent()');
    check(regular.type === 'normal', 'Expected settings to be in an ordinary browser window');
    const port = getPort();
    const known = new Set((await listTargets(port)).map(target => target.id));
    await settings.evaluate(`chrome.tabs.create({url:${JSON.stringify(url.href)},windowId:${regular.id},active:true})`);
    const { target, cdp } = await attach(port, item => item.url === url.href && !known.has(item.id), 'ordinary web app fixture tab');
    clients.push(cdp);
    await until('Fixture service worker controls the ordinary tab', () => cdp.evaluate(
      "document.readyState === 'complete' && document.title === 'Naru fixture app' && !!navigator.serviceWorker?.controller"));
    check(await windowId(browser, target.id) === settingsWindowId, 'Fixture tab is outside the ordinary settings window');
    check(await cdp.evaluate("matchMedia('(display-mode: browser)').matches"), 'Fixture tab is already in an app window');
    await cdp.send('Page.bringToFront');
    return { cdp, settingsWindowId };
  }

  async function standaloneFixture(browser, settingsWindowId, label) {
    const port = getPort();
    return until(label, async () => {
      const targets = (await listTargets(port)).filter(target => target.type === 'page' && target.url === url.href);
      for (const target of targets) {
        const id = await windowId(browser, target.id);
        if (id === settingsWindowId) continue;
        const app = await Cdp.connect(target.webSocketDebuggerUrl, port);
        try {
          if (await app.evaluate(`location.href === ${JSON.stringify(url.href)} && document.readyState === 'complete' &&
            matchMedia('(display-mode: standalone)').matches`)) {
            return { targetId: target.id, windowId: id };
          }
        } finally {
          app.close();
        }
      }
      return false;
    });
  }

  let cleanupRequired = false;
  let failure;
  let installedAppId;
  try {
    let browser = await browserClient();
    let manager = await appManager();
    check(!await fixtureApp(manager), 'Disposable fixture app already installed before the test');
    let fixture = await ordinaryFixture(browser);
    const { data } = await fixture.cdp.send('Page.getAppManifest');
    const manifest = JSON.parse(data);
    check(manifest.name === fixtureName && manifest.display === 'standalone' &&
      new URL(manifest.id, url).href === manifestId && new URL(manifest.start_url, url).href === url.href,
      'Unexpected disposable fixture manifest');

    for (const [action, expected, rightClick] of [['PwaMenu', 'invoked', true], ['PwaDialog', 'found', false]]) {
      const outcome = await nativeMenuAction(fixture.cdp, action, rightClick);
      check(outcome === expected, action + ': ' + outcome);
    }
    cleanupRequired = true;
    const confirmed = await nativeMenuAction(fixture.cdp, 'ConfirmPwa');
    check(confirmed === 'invoked', 'ConfirmPwa: ' + confirmed);
    const installedApp = await until('Confirmed fixture app appears in the native app manager', async () => {
      const app = await fixtureApp(manager);
      return app?.isLocallyInstalled && app;
    });
    installedAppId = installedApp.id;
    const installed = await standaloneFixture(browser, fixture.settingsWindowId, 'Installed fixture opens in a standalone window');
    result.install = { confirmed: true, registered: true, standalone: true,
      appWindowId: installed.windowId, ordinaryWindowId: fixture.settingsWindowId };

    const closed = await browser.send('Target.closeTarget', { targetId: installed.targetId });
    check(closed.success, 'Could not close the fixture app before restarting');
    await until('Fixture app window closed before restart', async () => !(await listTargets(getPort()))
      .some(target => target.id === installed.targetId));
    await restart();

    browser = await browserClient();
    manager = await appManager();
    const restored = await until('Fixture app registration is available after restart', () => fixtureApp(manager));
    check(restored.id === installedAppId && restored.isLocallyInstalled, 'Fixture app registration changed after restart');
    fixture = await ordinaryFixture(browser);
    const opened = await nativeMenuAction(fixture.cdp, 'OpenPwa', true);
    check(opened === 'invoked', 'OpenPwa: ' + opened);
    const launched = await standaloneFixture(browser, fixture.settingsWindowId, 'Installed fixture reopens in a standalone window');
    result.relaunch = { afterRestart: true, registered: true, fromNativeContextMenu: true, sameUrl: true,
      standalone: true, appWindowId: launched.windowId, ordinaryWindowId: fixture.settingsWindowId };
  } catch (error) {
    failure = error;
    throw error;
  } finally {
    if (cleanupRequired) {
      try {
        const manager = await appManager();
        const app = await fixtureApp(manager);
        if (app) {
          check(!installedAppId || app.id === installedAppId, 'Fixture app ID changed before cleanup');
          await uninstallFixture(manager, app);
          await until('Fixture app removed from native app manager', async () => !await fixtureApp(manager));
        }
        result.cleanup = { nativeAppManager: true, uninstallInvoked: !!app, verifiedAbsent: true };
      } catch (error) {
        result.cleanup = { verifiedAbsent: false, error: error.message };
        if (!failure) throw error;
      }
    }
  }
};
