'use strict';

const {attach, check, listTargets, openTab, until} = require('./cef-cdp.cjs');

const SITES_URL = 'chrome://settings/content/all';
const CLEAR_URL = 'chrome://settings/clearBrowserData';
const RULES_URL = 'chrome://settings/content/siteData';
const FIXTURE_PATH = '/native-tabs/zoom';
const STORAGE_KEY = 'naru_site_data_fixture';

function findInShadow(selector) {
  const roots = [document];
  for (const root of roots) {
    const match = root.querySelector(selector);
    if (match) return match;
    for (const element of root.querySelectorAll('*')) {
      if (element.shadowRoot) roots.push(element.shadowRoot);
    }
  }
  return null;
}

function evaluateWebUi(cdp, callback, ...args) {
  return cdp.evaluate(`(() => {
    const findInShadow = ${findInShadow};
    const isFixtureGroup = ${isFixtureGroup};
    return (${callback})(...${JSON.stringify(args)});
  })()`);
}

function isFixtureGroup(group, site) {
  // Chromium can list host-scoped cookies separately from port-scoped storage.
  return group?.etldPlus1 === site.domain && group.numCookies > 0 &&
    group.origins.some(entry => entry.origin === site.origin) &&
    group.origins.every(entry => !entry.isPartitioned &&
      (entry.origin === site.origin || entry.origin === 'http://' + site.host + '/'));
}

function siteRemovalCommand(action, site) {
  if (location.href !== 'chrome://settings/content/all') return false;
  const all = findInShadow('all-sites#siteSettingsAll');
  if (!all?.shadowRoot) return false;

  if (action === 'listed') {
    return [...all.shadowRoot.querySelectorAll('site-entry')].some(row =>
      row.getClientRects().length && isFixtureGroup(row.siteGroup, site));
  }
  if (action === 'open') {
    const rows = [...all.shadowRoot.querySelectorAll('site-entry')].filter(row =>
      row.getClientRects().length && isFixtureGroup(row.siteGroup, site));
    if (rows.length !== 1) return false;
    const button = rows[0].shadowRoot?.querySelector('#removeSiteButton');
    if (!button?.getClientRects().length || button.disabled) return false;
    button.click();
    return true;
  }

  const title = all.shadowRoot.querySelector('#removeSiteTitle');
  const dialog = title?.closest('cr-dialog');
  if (action === 'closed') return !dialog?.open;

  // The native confirmation reads the current filtered-list item by index.
  // Reject stale or unexpected selections before clicking either dialog button.
  const selection = all.actionMenuModel_;
  if (!dialog?.open || !title.textContent.includes(site.domain) ||
      !isFixtureGroup(selection?.item, site) || selection.origin ||
      selection.actionScope || !isFixtureGroup(all.filteredList_?.[selection.index], site)) return false;
  if (action === 'pending') return true;

  if (action !== 'cancel' && action !== 'confirm') return false;
  const button = dialog.querySelector(action === 'cancel' ? '.cancel-button' : '.action-button');
  if (!button?.getClientRects().length || button.disabled) return false;
  button.click();
  return true;
}

function globalClearCommand(action) {
  const surface = findInShadow('settings-clear-browsing-data-dialog');
  const dialog = surface?.shadowRoot?.querySelector('#deleteBrowsingDataDialog');
  if (action === 'closed') return !dialog?.open;
  const cancel = dialog?.querySelector('#cancelButton');
  if (location.href !== 'chrome://settings/clearBrowserData' ||
      !dialog?.open || !cancel?.getClientRects().length || cancel.disabled) return false;
  if (action === 'cancel') cancel.click();
  return true;
}

function sessionRuleCommand(action, pattern) {
  if (location.href !== 'chrome://settings/content/siteData') return false;
  const surface = findInShadow('settings-site-data#siteSettingsSiteData')?.shadowRoot;
  const list = surface?.querySelector('#sessionOnlyExceptionsList');
  if (list?.category !== 'cookies' || list.categorySubtype !== 'session_only' ||
      list.cookiesExceptionType !== 'site-data' || list.readOnlyList || !list.getClientRects().length) return false;
  const root = list.shadowRoot;
  const matches = model => model?.origin === pattern && !model.incognito &&
    (!model.embeddingOrigin || model.embeddingOrigin === '*') && model.setting === 'session_only';
  const rows = [...root.querySelectorAll('site-list-entry')].filter(row =>
    matches(row.model) && row.getClientRects().length);
  const click = button => {
    if (!button?.getClientRects().length || button.disabled) return false;
    button.click();
    return true;
  };

  if (action === 'state') {
    const value = surface.querySelector('#defaultGroup')?.pref?.value;
    if (typeof value !== 'number' && typeof value !== 'string') return false;
    return {defaultValue: value, listed: rows.length === 1, exists: list.sites.some(matches)};
  }
  if (action === 'add') return !list.sites.some(matches) && click(root.querySelector('#addSite'));
  if (action === 'focus' || action === 'submit') {
    const form = root.querySelector('add-site-dialog');
    if (form?.contentSetting !== 'session_only' || form.category !== 'cookies' ||
        form.cookiesExceptionType !== 'site-data' || !form.shadowRoot.querySelector('#dialog')?.open ||
        form.shadowRoot.querySelector('#incognito')?.checked) return false;
    const input = form.shadowRoot.querySelector('cr-input#site');
    if (action === 'focus') {
      const field = input?.shadowRoot?.querySelector('input');
      if (!field?.getClientRects().length || field.value) return false;
      field.focus();
      return field.getRootNode().activeElement === field;
    }
    return form.site_ === pattern && input?.value === pattern &&
      click(form.shadowRoot.querySelector('#add'));
  }
  if (action === 'remove-menu' && rows.length === 1) {
    return click(rows[0].shadowRoot?.querySelector('#actionMenuButton'));
  }
  if (action === 'remove' && rows.length === 1) {
    if (!matches(list.actionMenuSite_) || !root.querySelector('cr-action-menu')?.open) return false;
    return click(root.querySelector('cr-action-menu #reset'));
  }
  return false;
}

module.exports = async function siteData({page, getPort, restart, fixtureEndpoint, clients, report, onExit = false}) {
  const endpoint = new URL(fixtureEndpoint);
  check(endpoint.origin === fixtureEndpoint && endpoint.protocol === 'http:' &&
    endpoint.hostname === '127.0.0.1' && endpoint.port, 'Expected the disposable loopback fixture server');
  const sites = ['alpha.naru-data-one.test', 'beta.naru-data-two.test'].map(host => {
    const url = new URL(FIXTURE_PATH, endpoint);
    url.hostname = host;
    return {host, domain: host.slice(host.indexOf('.') + 1), url: url.href, origin: url.origin + '/'};
  });
  const [removed, kept] = sites;

  const attachTab = async (predicate, label) => {
    const {cdp} = await attach(getPort(), predicate, label);
    clients.push(cdp);
    return cdp;
  };
  const fixtureTab = async site => {
    const opened = await openTab(getPort(), 'about:blank');
    const cdp = await attachTab(tab => tab.id === opened.id, 'Site data fixture tab');
    let response;
    cdp.listeners.push(({method, params}) => {
      if (method === 'Network.responseReceived' && params.type === 'Document' &&
          params.response.url === site.url) response = params.response;
    });
    await cdp.send('Network.enable');
    const navigation = await cdp.send('Page.navigate', {url: site.url});
    check(!navigation.errorText, 'Could not navigate to ' + site.host);
    await until('Loopback fixture loaded for ' + site.host, async () =>
      response?.remoteIPAddress === '127.0.0.1' &&
      response.remotePort === Number(endpoint.port) && response.status === 200 &&
      await cdp.evaluate(`location.href === ${JSON.stringify(site.url)} &&
        document.readyState === 'complete' && document.title === 'Naru zoom'`));
    await cdp.send('Network.disable');
    return cdp;
  };
  const storage = (cdp, site, seed = false) => cdp.evaluate(`(() => {
    const {url, host} = ${JSON.stringify(site)};
    if (location.href !== url || document.title !== 'Naru zoom') throw new Error('Unexpected fixture document');
    const key = ${JSON.stringify(STORAGE_KEY)};
    if (${seed}) {
      document.cookie = key + '=' + host + '; Max-Age=86400; Path=/; SameSite=Lax';
      localStorage.setItem(key, host);
    }
    const cookie = document.cookie.split('; ').find(item => item.startsWith(key + '='));
    return {cookie: cookie?.slice(key.length + 1) ?? null, localStorage: localStorage.getItem(key)};
  })()`);
  const stateMatches = (state, expected) => state.cookie === expected && state.localStorage === expected;
  const checkStoredPair = async (label, removedValue) => {
    for (const [site, expected] of [[removed, removedValue], [kept, kept.host]]) {
      const cdp = await fixtureTab(site);
      await until(label + ' for ' + site.host, async () => {
        const state = await storage(cdp, site);
        const mismatches = Object.keys(state).filter(key => state[key] !== expected);
        check(mismatches.length === 0, 'Unexpected ' + mismatches.join(' and ') +
          (expected === null ? ' after expected removal' : ' after expected preservation'));
        return true;
      });
    }
  };

  const seedSites = async () => {
    for (const site of sites) {
      const cdp = await fixtureTab(site);
      check(stateMatches(await storage(cdp, site, true), site.host), 'Could not seed cookie and local storage for ' + site.host);
    }
  };
  await seedSites();

  const visible = (cdp, selector) => cdp.evaluate(
    `Boolean(document.querySelector(${JSON.stringify(selector)})?.getClientRects().length)`);
  const clickToOpen = async (cdp, selector, url) => {
    const existing = new Set((await listTargets(getPort())).map(tab => tab.id));
    await cdp.send('Page.bringToFront');
    await until('Control for ' + url, () => visible(cdp, selector));
    await cdp.click(selector);
    return attachTab(tab => !existing.has(tab.id) && tab.url === url, url);
  };

  const openBrowserDataSettings = async () => {
    const settings = await page('settings');
    const nav = 'a[href="#browser-data"]';
    await until('Browser data setting available', () => visible(settings, nav));
    await settings.click(nav);
    await until('Browser data setting selected', () => settings.evaluate("location.hash === '#browser-data'"));
    return settings;
  };

  if (onExit) {
    const openRules = async () => clickToOpen(await openBrowserDataSettings(),
      '[data-role="open-native-site-data-rules"]', RULES_URL);
    // Chromium matches both host-scoped cookies and storage under the bare hostname.
    const pattern = removed.host;
    let rules = await openRules();
    const ruleAction = action => evaluateWebUi(rules, sessionRuleCommand, action, pattern);
    const initial = await until('Native on-exit exceptions loaded', () => ruleAction('state'));
    check(!initial.exists, 'Fixture on-exit rule already exists');
    const checkRule = (label, expected) => until(label, async () => {
      const state = await ruleAction('state');
      return state && state.defaultValue === initial.defaultValue &&
        state.exists === expected && state.listed === expected;
    });

    await until('Native on-exit Add button available', () => ruleAction('add'));
    await until('Fixture rule field focused', () => ruleAction('focus'));
    await rules.send('Input.insertText', {text: pattern});
    await until('Exact fixture hostname accepted by Chromium', () => ruleAction('submit'));
    await checkRule('Clear-on-exit exception listed', true);
    await checkStoredPair('Data before shutdown', removed.host);

    await restart();
    await checkStoredPair('Data after restarting with on-exit rule', null);
    rules = await openRules();
    await checkRule('Clear-on-exit exception retained after restart', true);
    await until('Exact fixture exception menu opened', () => ruleAction('remove-menu'));
    check(await ruleAction('remove'), 'Could not remove exact fixture exception');
    await checkRule('Fixture clear-on-exit exception removed', false);
    await seedSites();

    await restart();
    await checkStoredPair('Data after restarting without on-exit rule', removed.host);
    rules = await openRules();
    await checkRule('Fixture exception still absent after restart', false);
    report.siteDataOnExit = {
      nativeSettings: RULES_URL,
      fixtureRule: removed.host,
      pattern,
      globalDefaultPreserved: true,
      bothSitesSeededBeforeExit: true,
      selectedSiteClearedAfterExit: true,
      otherSitePreserved: kept.host,
      rulePersistedAfterRestart: true,
      ruleRemovalPersisted: true,
      bothSitesPreservedAfterRuleRemoval: true,
    };
    return;
  }

  const settings = await openBrowserDataSettings();
  const all = await clickToOpen(settings, '[data-role="open-native-site-data"]', SITES_URL);
  const siteAction = (action, site = removed) => evaluateWebUi(all, siteRemovalCommand, action, site);
  for (const site of sites) {
    await until('Native site group listed for ' + site.host, () => siteAction('listed', site));
  }

  const removeSelectedSite = async action => {
    await all.send('Page.bringToFront');
    await until('Target fixture remove control', () => siteAction('open'));
    await until('Target fixture removal dialog', () => siteAction('pending'));
    check(await siteAction(action), 'Could not ' + action + ' target fixture removal');
    await until('Target fixture removal dialog closed', () => siteAction('closed'));
  };
  await removeSelectedSite('cancel');
  await checkStoredPair('Data preserved after cancellation', removed.host);
  await removeSelectedSite('confirm');
  await checkStoredPair('Data after confirmed removal', null);

  const clear = await clickToOpen(settings, '[data-role="open-native-clear"]', CLEAR_URL);
  await until('Native global clear browsing data dialog', () => evaluateWebUi(clear, globalClearCommand, 'pending'));
  check(await evaluateWebUi(clear, globalClearCommand, 'cancel'), 'Could not cancel the global clear browsing data dialog');
  await until('Global clear browsing data dialog closed', () => evaluateWebUi(clear, globalClearCommand, 'closed'));
  await checkStoredPair('Data after cancelling global clear', null);

  const visits = await page('history-visits');
  await until('History visits filter', () => visible(visits, '#hv-today'));
  await visits.click('#hv-today');
  const visit = '#hv-results button[data-url=' + JSON.stringify(kept.url) + ']';
  await until('Exact control fixture visit listed in history', () => visible(visits, visit));
  const visitCount = () => visits.evaluate(
    `chrome.history.getVisits({url:${JSON.stringify(kept.url)}}).then(entries => entries.length)`);
  const priorCount = await visitCount();
  check(priorCount > 0, 'Expected existing control fixture history');
  await visits.click(visit);
  await until('Control fixture selected in visit detail', () => visits.evaluate(
    `document.querySelector('#hv-open')?.href === ${JSON.stringify(kept.url)}`));
  const detailUrl = 'chrome://settings/content/siteDetails?site=' + encodeURIComponent(new URL(kept.origin).origin);
  const detail = await clickToOpen(visits, '#hv-site-data', detailUrl);
  await until('Native fixture site details ready', () => evaluateWebUi(detail, () =>
    document.readyState === 'complete' && Boolean(findInShadow('site-details')?.getClientRects().length)));
  check(await visitCount() === priorCount && await visible(visits, visit), 'Opening site data changed the selected visit history');

  await restart();
  await checkStoredPair('Data after browser restart', null);
  report.siteData = {
    siteSettings: SITES_URL,
    globalClearSettings: CLEAR_URL,
    listedFixtureGroups: sites.map(site => site.domain),
    cancelPreservedBoth: true,
    confirmedCookieAndLocalStorageRemoval: removed.host,
    otherSitePreserved: kept.host,
    globalClearCancelled: true,
    historySiteDetail: {origin: new URL(kept.origin).origin, visitPreserved: true},
    verifiedAfterRestart: true,
  };
};
