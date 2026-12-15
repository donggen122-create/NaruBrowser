'use strict';

const { attach, check, delay, until } = require('./cef-cdp.cjs');
const prepareForegroundApp = require('./cef-context-app.cjs');

const ALLOWED = '127.0.0.1';
const EXCLUDED = 'localhost';
const PATH_MARKER = 'activity-path-marker';
const QUERY_MARKER = 'activity-query-marker';
const TITLE = 'Naru activity fixture';
const SETTINGS_ROUTE = '/v1/context-activity';
const STABLE_MS = 1_500;

function ready(cdp, selector) {
  return cdp.evaluate(`(() => {
    const element = document.querySelector(${JSON.stringify(selector)});
    const rect = element?.getBoundingClientRect();
    return Boolean(rect?.width && rect.height && !element.disabled);
  })()`);
}

async function click(cdp, selector) {
  await until('Activity control ready ' + selector, () => ready(cdp, selector));
  await cdp.click(selector);
}

function assertNoFixtureDetails(text) {
  check(![PATH_MARKER, QUERY_MARKER, TITLE].some(marker => text.includes(marker)),
    'Activity report exposed fixture page details');
}

function countOnlyAllowed(view) {
  const entries = view.days.flatMap(day => day.entries);
  check(entries.every(entry => entry.kind === 'domain' && entry.name === ALLOWED &&
    Number.isSafeInteger(entry.count) && entry.count > 0), 'Unexpected activity source or count');
  return entries.reduce((total, entry) => total + entry.count, 0);
}

module.exports = async function contextActivity({ page, getPort, restart, fixtureEndpoint, fixtureRoot, activityUrl, clients }) {
  const endpoint = new URL(fixtureEndpoint);
  check(endpoint.protocol === 'http:' && endpoint.hostname === ALLOWED && endpoint.origin === fixtureEndpoint,
    'Activity fixture must be on the disposable loopback server');

  const openActivity = async () => {
    const settings = await page('settings');
    await settings.send('Page.bringToFront');
    await settings.send('Page.navigate', {url: new URL('settings.html#devices', activityUrl).href});
    await click(settings, '#devices a[href="context-activity.html"]');
    await until('Activity report opened from Settings', () =>
      settings.evaluate(`location.href === ${JSON.stringify(activityUrl)} && typeof window.naruApi === 'function'`));
    return settings;
  };

  let activity = await openActivity();
  const readView = async () => {
    const reply = await activity.evaluate(`window.naruApi('POST', ${JSON.stringify(SETTINGS_ROUTE)}, {op:'view'})`);
    check(reply.status === 200 && reply.json?.ok && Array.isArray(reply.json.days), 'Could not read the native activity view');
    assertNoFixtureDetails(JSON.stringify(reply.json));
    return reply.json;
  };
  const waitView = (label, match) => until(label, async () => {
    const view = await readView();
    return !view.busy && !view.error && match(view) && view;
  });

  const initial = await waitView('Fresh activity configuration', () => true);
  check(initial.enabled === false && initial.collecting === false && initial.domains.length === 0 &&
    initial.apps.length === 0 && countOnlyAllowed(initial) === 0, 'Activity collection was not off and empty by default');

  await until('Default start control', () => activity.evaluate(
    "document.querySelector('#activity-toggle:enabled')?.textContent.trim() === '수집 시작'"));
  await activity.typeInto('#activity-domain-input', ALLOWED);
  await click(activity, '#activity-add-domain');
  await activity.evaluate(`(() => {
    const select = document.querySelector('#activity-retention');
    select.value = '30';
    select.dispatchEvent(new Event('change', { bubbles:true }));
  })()`);
  await click(activity, '#activity-save');
  const configured = await waitView('Activity allowlist saved by Settings', view =>
    view.retention_days === 30 && view.domains.join() === ALLOWED && !view.enabled && !view.collecting);
  check(countOnlyAllowed(configured) === 0, 'Saving an allowlist started collection');

  const makeFixtureTab = async host => {
    const url = new URL('/context-activity-fixture/' + PATH_MARKER + '?fixture=' + QUERY_MARKER, endpoint);
    url.hostname = host;
    const tab = await activity.evaluate(`(async () => {
      const owner = await chrome.tabs.getCurrent();
      const tab = await chrome.tabs.create({windowId:owner.windowId, active:false, url:${JSON.stringify(url.href)}});
      return {id:tab.id, windowId:tab.windowId};
    })()`);
    const { cdp } = await attach(getPort(), target => target.url === url.href, 'Activity fixture tab for ' + host);
    clients.push(cdp);
    await until('Loopback fixture loaded for ' + host, () =>
      cdp.evaluate(`document.readyState === 'complete' && document.title === ${JSON.stringify(TITLE)}`));
    return { ...tab, cdp, host };
  };
  const allowed = await makeFixtureTab(ALLOWED);
  const excluded = await makeFixtureTab(EXCLUDED);

  async function foreground(tab) {
    // Activate an actual fixture tab. The installed worker must discover it through Chrome events.
    await activity.evaluate(`(async () => {
      await chrome.windows.update(${tab.windowId}, {focused:true});
      await chrome.tabs.update(${tab.id}, {active:true});
    })()`);
    await until('Focused browser window and active tab for ' + tab.host, async () => {
      const state = await activity.evaluate(`(async () => {
        const window = await chrome.windows.get(${tab.windowId});
        const [tab] = await chrome.tabs.query({active:true, windowId:window.id});
        return {focused:window.focused, active:tab?.id === ${tab.id}};
      })()`);
      const visible = await tab.cdp.evaluate("document.visibilityState === 'visible'");
      check(state.focused && state.active && visible,
        'Fixture window focused=' + state.focused + ', active tab=' + state.active + ', visible document=' + visible);
      return true;
    });
  }

  async function stableCount(label, expected) {
    const deadline = performance.now() + STABLE_MS;
    do {
      check(countOnlyAllowed(await readView()) === expected, label);
      await delay(150);
    } while (performance.now() < deadline);
  }

  await foreground(allowed);
  await stableCount('Activity counted a foreground tab before consent', 0);

  await activity.send('Page.bringToFront');
  await click(activity, '#activity-toggle');
  await waitView('Collection explicitly started by Settings', view => view.enabled && view.collecting);
  await foreground(excluded);
  await stableCount('Activity counted the unlisted localhost tab', 0);

  await foreground(allowed);
  const first = await waitView('Worker counted the allowlisted foreground tab', view => countOnlyAllowed(view) > 0);
  const firstCount = countOnlyAllowed(first);
  check(firstCount === 1, 'A single foreground transition was counted more than once');

  await foreground(excluded);
  await stableCount('Activity changed after the unlisted tab took foreground', firstCount);
  const privateUrl = new URL('/context-activity-fixture/private-window', endpoint).href;
  await activity.evaluate(`(async () => { await chrome.windows.create({incognito:true, focused:true, url:${JSON.stringify(privateUrl)}}); return true; })()`);
  const {cdp: privatePage} = await attach(getPort(), t => t.url === privateUrl, 'Private activity fixture');
  clients.push(privatePage);
  await privatePage.send('Page.bringToFront');
  await until('Private allowlisted document is active', () =>
    privatePage.evaluate("document.readyState === 'complete' && document.hasFocus()"));
  check(await activity.evaluate(`(async () => !(await chrome.tabs.query({})).some(t => t.url === ${JSON.stringify(privateUrl)}))()`),
    'The private fixture was visible to the normal profile');
  await stableCount('Activity changed while the private allowlisted site was active', firstCount);
  await privatePage.send('Page.close');
  await foreground(allowed);
  const returned = await waitView('Worker counted returning to the allowlisted tab', view => countOnlyAllowed(view) > firstCount);
  const returnedCount = countOnlyAllowed(returned);
  check(returnedCount === firstCount + 1, 'Returning to the allowed tab was counted more than once');

  await activity.send('Page.bringToFront');
  await click(activity, '#activity-refresh');
  await until('Activity summary shows only the allowed domain', async () => {
    const rows = await activity.evaluate(`Array.from(document.querySelectorAll('#activity-summary-rows tr'),
      row => Array.from(row.cells, cell => cell.textContent.trim()))`);
    assertNoFixtureDetails(JSON.stringify(rows));
    return rows.length > 0 && rows.every(row => /^\d{4}-\d{2}-\d{2}$/.test(row[0]) &&
      row[1] === '사이트' && row[2] === ALLOWED) &&
      rows.reduce((total, row) => total + Number(row[3].replaceAll(',', '')), 0) === returnedCount;
  });
  await click(activity, '#activity-toggle');
  const paused = await waitView('Collection paused with a retained report', view => !view.enabled && !view.collecting);
  check(countOnlyAllowed(paused) === returnedCount, 'Pausing changed the retained activity count');
  await foreground(allowed);
  await stableCount('Activity counted a foreground tab while paused', returnedCount);
  const review = await require('./cef-activity-review.cjs')({ page, activity, getPort, clients, returnedCount });

  await restart();
  activity = await openActivity();
  const retained = await waitView('Activity report resumed in paused state after relaunch', view =>
    !view.enabled && !view.collecting && view.domains.join() === ALLOWED && view.retention_days === 30 &&
    countOnlyAllowed(view) === returnedCount);
  check(JSON.stringify(retained.days) === JSON.stringify(paused.days), 'Relaunch changed the retained activity report');

  await click(activity, '#activity-delete-all');
  await until('Activity deletion requires confirmation', () => ready(activity, '#activity-confirm[open] #activity-confirm-accept'));
  check(countOnlyAllowed(await readView()) === returnedCount, 'Opening the deletion dialog erased the report');
  await click(activity, '#activity-confirm-cancel');
  await until('Activity deletion cancelled', () => activity.evaluate("!document.querySelector('#activity-confirm').open"));
  check(countOnlyAllowed(await readView()) === returnedCount, 'Cancelling deletion erased the report');
  await click(activity, '#activity-delete-all');
  await click(activity, '#activity-confirm-accept');
  await waitView('Confirmed deletion erased the retained report', view =>
    view.days.length === 0 && !view.enabled && !view.collecting && view.domains.join() === ALLOWED);

  await restart();
  activity = await openActivity();
  await waitView('Deleted activity remains absent after relaunch', view =>
    view.days.length === 0 && !view.enabled && view.domains.join() === ALLOWED && view.retention_days === 30);

  const app = await prepareForegroundApp(fixtureRoot);
  const appCount = view => {
    const entries = view.days.flatMap(day => day.entries);
    check(entries.every(entry => entry.kind === 'app' && entry.name === app.name &&
      Number.isSafeInteger(entry.count) && entry.count > 0), 'Unexpected name or count in Windows app activity');
    return entries.reduce((total, entry) => total + entry.count, 0);
  };
  await until('Windows app field ready', () => ready(activity, '#activity-app-input'));
  await activity.typeInto('#activity-app-input', app.name);
  await click(activity, '#activity-add-app');
  await click(activity, '#activity-save');
  await waitView('Only the synthetic executable is allowed while collection remains paused', view =>
    view.apps.join() === app.name && !view.enabled && !view.collecting && view.days.length === 0);
  await click(activity, '#activity-toggle');
  await waitView('Collection enabled for the Windows app', view => view.enabled && view.collecting);
  // CDP reads the background settings page while the helper verifies actual Win32 foreground.
  const windowsApp = await app.measure(async () => appCount(await readView()));

  await activity.send('Page.bringToFront');
  await click(activity, '#activity-toggle');
  const appPaused = await waitView('Pausing retained the foreground Windows app count', view =>
    !view.enabled && !view.collecting && appCount(view) === windowsApp.count);
  await click(activity, '#activity-apps button[aria-label=' + JSON.stringify(app.name + ' 빼기') + ']');
  await click(activity, '#activity-save');
  await until('Removing a recorded Windows app requires confirmation', () =>
    ready(activity, '#activity-confirm[open] #activity-confirm-accept'));
  check(appCount(await readView()) === appCount(appPaused), 'Opening the removal dialog erased the app count');
  await click(activity, '#activity-confirm-accept');
  await waitView('Confirmed removal deleted the app count and allowlist entry', view =>
    view.days.length === 0 && view.apps.length === 0 && !view.enabled && view.domains.join() === ALLOWED);

  return {
    defaultOff: true,
    allowedDomain: ALLOWED,
    excludedDomain: EXCLUDED,
    firstForegroundCount: firstCount,
    returnForegroundCount: returnedCount,
    summaryContainsOnlyDomainAndCounts: true,
    privateAllowedDomainExcluded: true,
    pauseAndRetentionPersisted: true,
    cancelPreservedReport: true,
    confirmedDeletionPersisted: true,
    windowsApp,
    review,
    appRuleRemovalConfirmed: true,
  };
};
