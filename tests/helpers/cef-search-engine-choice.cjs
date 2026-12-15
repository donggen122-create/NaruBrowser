'use strict';

const {attach, check, listTargets, until} = require('./cef-cdp.cjs');

const NATIVE_SETTINGS = 'chrome://settings/searchEngines';
const SEARCH_SETTINGS = 'chrome://settings/search';
const RESULT_PATH = '/search-engine-result';
const RESULT_TITLE = 'Naru search engine fixture';
const INPUT = '[data-role="start-input"]';
const SUBMIT = '[data-role="start-submit"]';
const FORM = '[data-role="start-form"]';
const MODE = '[data-role="mode-search"]';
const CURRENT_TAB = 'chrome.tabs.getCurrent().then(({id, windowId, index, url, active}) => ({id, windowId, index, url, active}))';

function findInShadow(scope, selector) {
  const roots = [scope];
  for (const root of roots) {
    const match = root.querySelector(selector);
    if (match) return match;
    for (const element of root.querySelectorAll('*')) {
      if (element.shadowRoot) roots.push(element.shadowRoot);
    }
  }
  return null;
}

function nativeSearchControl(action, engine, fieldId) {
  const matches = item => item?.name === engine.searchEngine && item.keyword === engine.keyword &&
    item.url === engine.queryUrl;
  const usable = element => element?.getClientRects().length > 0 && !element.disabled;
  const click = element => {
    if (!usable(element)) return false;
    element.click();
    return true;
  };

  if (location.href === 'chrome://settings/search' && action === 'selected') {
    const page = findInShadow(document, 'settings-search-page');
    return matches(page?.defaultSearchEngine_) && page.defaultSearchEngine_.default === true;
  }
  if (location.href !== 'chrome://settings/searchEngines') return false;
  const page = findInShadow(document, 'settings-search-engines-page');
  const root = page?.shadowRoot;
  if (!root || !page.defaultEngines?.some(item => item.default === true)) return false;
  const fixture = [...page.defaultEngines, ...page.activeEngines, ...page.otherEngines].filter(matches);
  if (action === 'initial') return {count: fixture.length};
  if (action === 'selected') return fixture.length === 1 && fixture[0].default === true;
  if (action === 'add') return !fixture.length && click(root.querySelector('#addSearchEngine'));

  if (action === 'focus' || action === 'submit') {
    const form = root.querySelector('settings-search-engine-edit-dialog');
    const contents = form?.shadowRoot;
    if (!contents?.querySelector('#dialog')?.open || form.model !== null) return false;
    if (action === 'focus') {
      const field = contents.querySelector('#' + fieldId)?.shadowRoot?.querySelector('input');
      if (!usable(field) || field.readOnly || field.value) return false;
      field.focus();
      return field.getRootNode().activeElement === field;
    }
    return Object.entries(engine).every(([id, value]) => contents.querySelector('#' + id)?.value === value) &&
      click(contents.querySelector('#actionButton'));
  }

  if (fixture.length !== 1 || fixture[0].default || !fixture[0].canBeDefault) return false;
  for (const list of root.querySelectorAll('settings-search-engines-list')) {
    for (const row of list.shadowRoot?.querySelectorAll('settings-search-engine-entry') ?? []) {
      if (!matches(row.engine) || !usable(row)) continue;
      const entry = row.shadowRoot;
      if (action === 'menu') return click(entry.querySelector('cr-icon-button.icon-more-vert'));
      if (action === 'make-default' && entry.querySelector('cr-action-menu')?.open) {
        return click(entry.querySelector('#makeDefault, #makeDefaultOption'));
      }
    }
  }
  return false;
}

module.exports = async function searchEngineChoice({page, getPort, restart, fixtureEndpoint, clients, report, nativeMenuAction}) {
  const endpoint = new URL(fixtureEndpoint);
  check(endpoint.origin === fixtureEndpoint && endpoint.protocol === 'http:' &&
    endpoint.hostname === '127.0.0.1' && endpoint.port, 'Expected the disposable loopback search fixture');
  const engine = {searchEngine: 'Naru fixture search', keyword: 'naru-fixture-search',
    queryUrl: endpoint.origin + RESULT_PATH + '?q=%s'};
  const resultUrl = (url, query) => {
    try {
      const actual = new URL(url);
      return actual.origin === endpoint.origin && actual.pathname === RESULT_PATH &&
        !actual.hash && actual.searchParams.size === 1 && actual.searchParams.get('q') === query;
    } catch { return false; }
  };
  const visible = (cdp, selector) => cdp.evaluate(
    'Boolean(document.querySelector(' + JSON.stringify(selector) + ')?.getClientRects().length)');
  const resultReady = (cdp, query) => until('Loopback search result for ' + query, async () => {
    const state = await cdp.evaluate('({url: location.href, title: document.title, ready: document.readyState})');
    return state.ready === 'complete' && state.title === RESULT_TITLE && resultUrl(state.url, query);
  });
  const attachTab = async (matcher, label) => {
    const {cdp} = await attach(getPort(), matcher, label);
    clients.push(cdp);
    return cdp;
  };
  const openNative = async (settings, role, destination) => {
    const existing = new Set((await listTargets(getPort())).map(tab => tab.id));
    const selector = '[data-role="' + role + '"]';
    await settings.send('Page.bringToFront');
    await until('Naru settings link to ' + destination, () => visible(settings, selector));
    await settings.click(selector);
    return attachTab(tab => !existing.has(tab.id) && tab.url === destination, destination);
  };
  const openSettings = async () => {
    const settings = await page('settings');
    const general = 'a[href="#general"]';
    await until('General settings link', () => visible(settings, general));
    await settings.click(general);
    return settings;
  };
  const control = (native, action, field) => native.evaluate(
    '(() => { const findInShadow = ' + findInShadow + '; return (' + nativeSearchControl + ')(...' +
    JSON.stringify([action, engine, field]) + '); })()');

  const settings = await openSettings();
  const management = await openNative(settings, 'open-native-search-engines', NATIVE_SETTINGS);
  const initial = await until('Chromium search engines loaded', () => control(management, 'initial'));
  check(initial.count === 0, 'Fixture search engine already present in this profile');
  await until('Native search engine Add button', () => control(management, 'add'));
  for (const [id, text] of Object.entries(engine)) {
    await until('Native search engine field ' + id, () => control(management, 'focus', id));
    await management.send('Input.insertText', {text});
  }
  await until('Native search engine form validated', () => control(management, 'submit'));
  await until('Fixture search engine options menu', () => control(management, 'menu'));
  check(await control(management, 'make-default'), 'Could not make the fixture engine the native default');
  await until('Fixture search engine selected in Chromium', () => control(management, 'selected'));

  const openSearch = async query => {
    const start = await page('newtab');
    await until('Naru start search form', () => visible(start, INPUT));
    await start.click(MODE);
    await start.typeInto(INPUT, query);
    return start;
  };
  const query = '나루 fixture + 검색';
  const start = await openSearch(query);
  const source = await start.evaluate(CURRENT_TAB);
  await settings.send('Page.bringToFront');
  const observer = await settings.evaluate(CURRENT_TAB);
  await until('A different tab is active in the source window', () => settings.evaluate(
    '(async () => (await chrome.tabs.query({active:true, windowId:' + source.windowId +
    '}))[0]?.id === ' + observer.id + ' && !(await chrome.tabs.get(' + source.id + ')).active)()'));
  // Run the ordinary form submission after focus moved to the settings tab.
  await start.evaluate('document.querySelector(' + JSON.stringify(FORM) + ').requestSubmit()', {gesture: true});
  await resultReady(start, query);
  const observerAfterSubmit = await settings.evaluate(CURRENT_TAB);
  check(observerAfterSubmit.active && observerAfterSubmit.url === observer.url,
    'Ordinary search changed the active decoy tab');

  const altQuery = '나루 fixture alt enter';
  const altStart = await openSearch(altQuery);
  const altSource = await altStart.evaluate(CURRENT_TAB);
  const priorTargets = new Set((await listTargets(getPort())).map(tab => tab.id));
  for (const type of ['rawKeyDown', 'keyUp']) {
    await altStart.send('Input.dispatchKeyEvent', {type, key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, modifiers: 1});
  }
  const altResult = await attachTab(tab => !priorTargets.has(tab.id) && resultUrl(tab.url, altQuery),
    'Alt+Enter opened a fresh loopback result tab');
  await resultReady(altResult, altQuery);
  await until('Alt+Enter foreground neighbor in the source window', async () => {
    const tab = await settings.evaluate('chrome.tabs.query({active:true, windowId:' + altSource.windowId +
      '}).then(([tab]) => tab ? {id:tab.id, index:tab.index, url:tab.url} : null)');
    return tab && tab.id !== altSource.id && tab.index === altSource.index + 1 && resultUrl(tab.url, altQuery);
  });
  const altSourceAfter = await altStart.evaluate(CURRENT_TAB);
  check(altSourceAfter.id === altSource.id && altSourceAfter.url === altSource.url &&
    altSourceAfter.windowId === altSource.windowId &&
    await altStart.evaluate('document.querySelector(' + JSON.stringify(INPUT) + ').value') === altQuery,
  'Alt+Enter changed the source tab or cleared its search text');

  await restart();
  const reopened = await openSettings();
  const retained = await openNative(reopened, 'open-native-search-engines', NATIVE_SETTINGS);
  await until('Fixture engine remains selected after restart', () => control(retained, 'selected'));
  const defaultSearch = await openNative(reopened, 'open-native-default-search', SEARCH_SETTINGS);
  await until('Native default search setting reflects the retained fixture engine', () => control(defaultSearch, 'selected'));

  const persistedQuery = '나루 fixture restart';
  const restartedStart = await openSearch(persistedQuery);
  await restartedStart.click(SUBMIT);
  await resultReady(restartedStart, persistedQuery);

  await restartedStart.send('Page.bringToFront');
  const nativeResult = await nativeMenuAction(restartedStart, 'OmniboxSearchFixture');
  check(nativeResult === 'invoked', 'Native omnibox fixture: ' + nativeResult);
  await resultReady(restartedStart, 'naru omnibox fixture');

  report.searchEngineChoice = {
    nativeManagement: NATIVE_SETTINGS,
    nativeDefaultSearch: SEARCH_SETTINGS,
    engine: engine.searchEngine,
    loopbackResultPath: RESULT_PATH,
    formSearchedSourceTabWithDecoyActive: true,
    altEnterOpenedForegroundNeighborAndKeptSourceQuery: true,
    engineAndFormSearchPersistedAfterRestart: true,
    nativeOmniboxUsedTheSameEngine: true,
  };
};
