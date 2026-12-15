'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');
const { createRequest, start } = require('../../cef-host/extension/vault.js');
const catalog = require('../../cef-host/extension/settings-catalog.js');
const settingsUI = require('../../cef-host/extension/settings-ui.js');
const portability = require('../../cef-host/extension/vault_portability.js');
const html = fs.readFileSync(path.join(__dirname, '../../cef-host/extension/vault.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '../../cef-host/extension/vault.css'), 'utf8');

function snapshot(state, overrides = {}) {
  return {
    state,
    hasMasterPassword: state !== 'uninitialized',
    hasWindowsHello: false,
    hasRecoveryKey: state !== 'uninitialized',
    remainingIdleSecs: state === 'unlocked' ? 1795 : null,
    backoffRemainingSecs: 0,
    failedAttempts: 0,
    ...overrides,
  };
}

async function mountLockPage(handler, { hash = '', topLevel = true, managementViews = false, localStorage = null } = {}) {
  const doc = D.makeDoc();
  const flags = new Set();
  const create = doc.createElement;
  doc.createElement = (tag) => {
    const node = Object.assign(create(tag), {
      classList: {
        add(name) { node.className += ' ' + name; },
        toggle(name, force) { if (force) flags.add(name); else flags.delete(name); },
      },
      append(...children) { children.forEach((child) => this.appendChild(child)); },
      replaceChildren() { for (const child of [...this.children]) this.removeChild(child); },
      querySelectorAll(selector) {
        const tags = selector.split(',').map((item) => item.trim().toUpperCase());
        return D.all(this, (node) => node !== this && tags.includes(node.tagName));
      },
      showModal() { this.open = true; },
      close() { this.open = false; },
      getBoundingClientRect() { return { top: 0, left: 0, width: 40 }; },
      capture: {},
      addEventListener(name, callback, useCapture) {
        if (useCapture === true) (this.capture[name] ||= []).push(callback);
        else D.Element.prototype.addEventListener.call(this, name, callback);
      },
      fire(name, extra = {}) {
        const event = { target: this, stopPropagation() {}, ...extra };
        const path = [];
        for (let parent = this.parentNode; parent; parent = parent.parentNode) path.unshift(parent);
        for (const parent of path) for (const listener of parent.capture[name] || []) listener(event);
        return D.Element.prototype.fire.call(this, name, event);
      },
    });
    Object.defineProperty(node, 'firstChild', { get: () => node.children[0] || null });
    return node;
  };
  const nodes = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g),
    ([, tag, id]) => [id, Object.assign(doc.createElement(tag), { id })]));
  doc.getElementById = (id) => nodes.get(id);
  const element = (id) => doc.getElementById(id);
  element('vault-settings').hidden = element('vault-management').hidden = true;
  element('vault-management').remove = () => nodes.delete('vault-management');
  const form = element('vault-add');
  form.append(element('vault-name'), element('vault-generate'), element('vault-add-totp'));
  if (managementViews) {
    const views = Array.from(html.matchAll(/id="(vault-view-[\w-]+)" data-vault-view="([\w-]+)"/g), ([, id, name]) => {
      const node = element(id);
      node.setAttribute('data-vault-view', name);
      return node;
    });
    const links = Array.from(html.matchAll(/<a class="[^"]+" href="(#[\w-]+)" data-vault-view="([\w-]+)"([^>]*)>/g), ([, href, view, attrs]) => {
      const link = doc.createElement('a');
      link.setAttribute('href', href);
      link.setAttribute('data-vault-view', view);
      if (attrs.includes('data-vault-requires-unlock')) link.setAttribute('data-vault-requires-unlock', 'true');
      return link;
    });
    element('vault-rail-sections').append(...links);
    doc.querySelectorAll = (selector) => selector.startsWith('.vault-view') ? views : links;
  }

  const calls = [];
  const userActivation = { isActive: true };
  const chrome = D.fakeChrome();
  const assigned = [];
  const history = [];
  let reloads = 0;
  let now = 1_800_000_010_000;
  const win = Object.assign(D.fakeWin(), {
    document: doc,
    chrome,
    localStorage,
    NaruSettingsCatalog: catalog,
    NaruSettingsUI: settingsUI,
    NaruVaultPortability: portability,
    location: { pathname: '/vault.html', hash, assign: (url) => assigned.push(url), reload: () => { reloads += 1; } },
    history: {
      state: null,
      pushState(state, _, nextHash) {
        this.state = state;
        history.push(state);
        win.location.hash = nextHash;
      },
    },
    fire: async (name, event = {}) => {
      for (const listener of win.listeners[name] || []) await listener(event);
    },
    Date: { now: () => now },
    navigator: { userActivation },
    naruApi: async (method, url, body) => {
      calls.push({ method, url, body });
      return { json: await handler(body) };
    },
  });
  win.top = topLevel ? win : {};
  start(win);
  await new Promise((resolve) => setImmediate(resolve));

  const click = (id, isTrusted = true) => (typeof id === 'string' ? element(id) : id).fire('click', { isTrusted });
  const submit = (id, isTrusted = true) => form.fire('submit', { isTrusted, submitter: element(id) });
  const setHidden = (hidden) => { doc.hidden = hidden; return doc.fire('visibilitychange'); };
  const flush = () => new Promise((resolve) => setImmediate(resolve));
  return { element, calls, click, submit, setHidden, flush, win, userActivation, flags, assigned, history, reloads: () => reloads };
}

function settingsFind(page, attr, value) {
  return D.all(page.element('vault-settings'), (node) => node.getAttribute(attr) === value)[0];
}
const settingsRow = (page, id) => settingsFind(page, 'data-settings-row', id);
const buttonNamed = (root, label) => D.all(root, (node) => node.tagName === 'BUTTON' && node.textContent === label)[0];
const settingsRoot = (page) => page.element('vault-settings');
const settingsHash = '#settings-passwords';

test('only visible password settings use the regular settings rem base', () => {
  const styles = css.replace(/\/\*[\s\S]*?\*\//g, '');
  assert.match(styles, /(?:^|})\s*html,\s*body\.vault-page\s*\{[^}]*\bfont-size:\s*var\(--text-md\)\s*;/);
  assert.match(styles, /(?:^|})\s*html:has\(#vault-settings:not\(\[hidden\]\)\)\s*\{[^}]*\bfont-size:\s*medium\s*;/);
});

test('the exact protected hash mounts shared settings, keeps search on that hash, and assigns other top-level pages', async () => {
  const page = await mountLockPage(() => ({ ok: true, lock: snapshot('unlocked', { idleTimeoutSecs: 726 }) }), { hash: settingsHash });
  assert.equal(page.element('vault-management'), undefined);
  assert.equal(settingsRoot(page).hidden, false);
  assert.equal(settingsFind(page, 'aria-current', 'page').getAttribute('data-page'), 'passwords');
  const headings = D.all(settingsRoot(page), (node) => node.className === 'settings-content-heading');
  assert.deepEqual(headings.map((node) => node.textContent), ['나루 금고', '일반', '데이터 관리']);
  const row = settingsRow(page, 'vault-auto-lock');
  const select = D.all(row, (node) => node.getAttribute('aria-haspopup') === 'listbox')[0];
  assert.equal(select.getAttribute('aria-label'), '자동 잠금, 726초');
  const search = settingsFind(page, 'role', 'combobox');
  search.value = '백업 복원';
  await search.fire('input');
  await search.fire('keydown', { key: 'Enter', isTrusted: true });
  assert.equal(page.win.location.hash, settingsHash);
  assert.equal(settingsRow(page, 'restore-vault').getAttribute('data-highlighted'), 'true');
  assert.equal(page.win.document.activeElement, settingsRow(page, 'restore-vault'));
  const [restoreRoute] = page.history;
  await page.click(settingsFind(page, 'data-page', 'passwords'));
  assert.equal(settingsRow(page, 'restore-vault').getAttribute('data-highlighted'), null);
  page.win.history.state = restoreRoute;
  await page.win.fire('popstate');
  assert.equal(settingsRow(page, 'restore-vault').getAttribute('data-highlighted'), 'true');
  assert.deepEqual(page.calls.map((call) => call.body), [{ action: 'lock_status' }]);
  assert.equal(settingsFind(page, 'href', 'chrome-extension://naru/vault.html#passwords').textContent, '금고 열기');
  await page.click(settingsFind(page, 'data-page', 'general'));
  await page.click(settingsFind(page, 'data-page', 'context-awareness'));
  assert.deepEqual(page.assigned, [
    'chrome-extension://naru/settings.html#general',
    'chrome-extension://naru/context-activity.html#settings-context',
  ]);
  const iframe = await mountLockPage(() => assert.fail('iframe request'), { hash: settingsHash, topLevel: false });
  assert.equal(settingsRoot(iframe).children.length, 0);
  const independent = await mountLockPage(({ action }) => action === 'lock_status'
    ? { ok: true, lock: snapshot('uninitialized') }
    : { ok: true, names: [] }, { hash: '#settings-passwords/restore-vault' });
  assert.equal(independent.element('vault-management').hidden, false);
  assert.equal(settingsRoot(independent).hidden, true);
  assert.equal(settingsRoot(independent).children.length, 0);
  await page.win.setHash('passwords');
  assert.equal(settingsRoot(page).hidden, true);
  assert.equal(settingsRoot(page).children.length, 0);
  assert.equal(page.reloads(), 1);
});

test('vault settings search excludes mini-popup shortcuts unless mirrored enabled and tracks lock state', async () => {
  const store = new Map([['naru.settings.miniPopupEnabled', '0']]);
  const storage = { getItem: (key) => (store.has(key) ? store.get(key) : null), setItem: (key, val) => store.set(key, String(val)) };
  const pageOff = await mountLockPage(
    () => ({ ok: true, lock: snapshot('uninitialized') }),
    { hash: settingsHash, localStorage: storage },
  );
  const searchOff = settingsFind(pageOff, 'role', 'combobox');
  const listOff = settingsFind(pageOff, 'role', 'listbox');
  const texts = (list) => D.all(list, (node) => node.getAttribute('role') === 'option').map(D.text);
  searchOff.focus();
  searchOff.value = '미니 팝업';
  await searchOff.fire('input');
  assert.ok(!texts(listOff).some((label) => label.includes('키보드 단축키') || label.includes('기본값으로 복원')));
  searchOff.value = '금고 설정';
  await searchOff.fire('input');
  assert.ok(texts(listOff).some((label) => label.includes('금고 설정')));
  searchOff.value = '잠금 해제';
  await searchOff.fire('input');
  assert.equal(texts(listOff).length, 0);

  store.set('naru.settings.miniPopupEnabled', '1');
  const pageOn = await mountLockPage(
    () => ({ ok: true, lock: snapshot('locked', { hasWindowsHello: true, windowsHelloAvailable: true, idleTimeoutSecs: 600 }) }),
    { hash: settingsHash, localStorage: storage },
  );
  const searchOn = settingsFind(pageOn, 'role', 'combobox');
  const listOn = settingsFind(pageOn, 'role', 'listbox');
  searchOn.focus();
  searchOn.value = '기본값으로 복원';
  await searchOn.fire('input');
  assert.ok(texts(listOn).some((label) => label.includes('미니 팝업')));
  searchOn.value = '잠금 해제';
  await searchOn.fire('input');
  assert.ok(texts(listOn).some((label) => label.includes('잠금 해제')));

  store.set('naru.settings.miniPopupEnabled', '1');
  await pageOff.win.fire('storage', { key: 'naru.settings.miniPopupEnabled', newValue: '1' });
  searchOff.value = '기본값으로 복원';
  await searchOff.fire('input');
  assert.ok(texts(listOff).some((label) => label.includes('미니 팝업')));

  store.set('naru.settings.miniPopupEnabled', '0');
  await pageOff.win.fire('storage', { key: 'naru.settings.miniPopupEnabled', newValue: '0' });
  searchOff.value = '기본값으로 복원';
  await searchOff.fire('input');
  assert.ok(!texts(listOff).some((label) => label.includes('미니 팝업')));
});

test('settings lock states and native unlock methods only send the selected trusted command', async () => {
  let lock = snapshot('uninitialized', { idleTimeoutSecs: 600 });
  const page = await mountLockPage(({ action }) => {
    if (action === 'enroll_lock' || action === 'unlock_recovery') lock = snapshot('unlocked', { idleTimeoutSecs: 600 });
    if (action === 'lock_now') lock = snapshot('locked', { hasWindowsHello: true, windowsHelloAvailable: true, idleTimeoutSecs: 600 });
    return { ok: true, lock, recoveryKey: 'should-stay-native', password: 'should-stay-native' };
  }, { hash: settingsHash });
  assert.equal(settingsRow(page, 'enroll-vault').hidden, false);
  assert.equal(settingsRow(page, 'unlock-vault').hidden, true);
  const enroll = buttonNamed(settingsRoot(page), '금고 설정');
  await page.click(enroll, false);
  await page.click(enroll);
  assert.equal(settingsRow(page, 'open-vault').hidden, false);
  await page.click(buttonNamed(settingsRoot(page), '지금 잠그기'));
  assert.equal(settingsRow(page, 'unlock-vault').hidden, false);
  assert.equal(settingsRow(page, 'open-vault').hidden, true);
  assert.equal(buttonNamed(settingsRow(page, 'import-passwords'), '가져오기').disabled, true);
  await page.click(buttonNamed(settingsRow(page, 'unlock-vault'), '잠금 해제'));
  for (const method of ['Windows Hello로 열기', '금고 암호로 열기', '복구 키로 열기']) {
    assert.equal(buttonNamed(settingsRoot(page), method).hidden, false);
  }
  page.userActivation.isActive = false;
  await page.click(buttonNamed(settingsRoot(page), 'Windows Hello로 열기'));
  page.userActivation.isActive = true;
  await page.click(buttonNamed(settingsRoot(page), '복구 키로 열기'));
  assert.equal(settingsRow(page, 'open-vault').hidden, false);
  assert.doesNotMatch(D.text(settingsRoot(page)), /should-stay-native/);
  assert.deepEqual(page.calls.map((call) => call.body), [
    { action: 'lock_status' }, { action: 'enroll_lock' }, { action: 'lock_now' }, { action: 'unlock_recovery' },
  ]);
});

test('settings auto-lock displays the exact existing value and applies only a trusted preset reported by the host', async () => {
  let lock = snapshot('unlocked', { idleTimeoutSecs: 600 });
  let reject = true;
  const page = await mountLockPage(({ action, idle_secs }) => {
    if (action === 'set_auto_lock_timeout') {
      assert.equal(idle_secs, 900);
      if (reject) return { ok: false, error: 'could not save' };
      lock = snapshot('unlocked', { idleTimeoutSecs: 900 });
    }
    return { ok: true, lock };
  }, { hash: settingsHash });
  const row = settingsRow(page, 'vault-auto-lock');
  const trigger = D.all(row, (node) => node.getAttribute('aria-haspopup') === 'listbox')[0];
  const options = () => D.all(row, (node) => node.getAttribute('role') === 'option');
  const writeCalls = () => page.calls.filter((c) => c.body.action === 'set_auto_lock_timeout').map((c) => c.body);
  assert.equal(trigger.getAttribute('aria-label'), '자동 잠금, 10분');
  assert.deepEqual(options().map(D.text), ['5분', '15분', '30분', '1시간', '10분']);
  await page.click(trigger);
  await page.click(options()[1], false);
  assert.deepEqual(writeCalls(), []);
  await page.click(trigger);
  await options()[1].fire('keydown', { key: 'Enter', isTrusted: true });
  await page.flush();
  assert.equal(trigger.getAttribute('aria-label'), '자동 잠금, 10분');
  assert.match(D.text(row), /바꾸지 못했습니다/);
  reject = false;
  await page.click(trigger);
  await page.click(options()[1]);
  await page.flush();
  assert.equal(trigger.getAttribute('aria-label'), '자동 잠금, 15분');
  assert.deepEqual(options().map(D.text), ['5분', '15분', '30분', '1시간']);
  assert.deepEqual(writeCalls(), [
    { action: 'set_auto_lock_timeout', idle_secs: 900 },
    { action: 'set_auto_lock_timeout', idle_secs: 900 },
  ]);
});

test('settings import preview and backup require separate confirmation and render counts without entry data', async () => {
  const token = 'imp_0123456789abcdef0123456789abcdef';
  const page = await mountLockPage((body) => {
    if (body.action === 'lock_status') return { ok: true, lock: snapshot('unlocked', { idleTimeoutSecs: 1800 }) };
    if (body.action === 'preview_import') {
      return { ok: true, preview: {
        importToken: token, format: body.format, summary: { total: 1, ready: 1, duplicate: 0, invalid: 0, overLimit: 0 },
        rows: [{ index: 0, name: 'private-entry', origin: 'https://private.example', usernameLabel: 'private-user',
          hasTotp: false, status: 'ready', reasonCode: null, password: 'private-password' }],
      } };
    }
    if (body.action === 'commit_import') {
      return { ok: true, imported: 1, totpImported: 0, skippedDuplicates: 0, invalid: 0, overLimit: 0 };
    }
    if (body.action === 'restore_backup') return { ok: true, cancelled: true, names: ['private-entry'] };
    if (body.action === 'export_backup') return { ok: true, exported: 1, names: ['private-entry'] };
    assert.fail(`unexpected action ${body.action}`);
  }, { hash: settingsHash });
  const calls = () => page.calls.map((c) => c.body);
  const openDialog = () => D.all(settingsRoot(page), (node) => node.tagName === 'DIALOG' && !node.hidden)[0];
  const openImport = buttonNamed(settingsRow(page, 'import-passwords'), '가져오기');
  await page.click(openImport);
  let dialog = openDialog();
  const formats = D.all(dialog, (node) => node.getAttribute('role') === 'option');
  assert.deepEqual(formats.map(D.text), ['Bitwarden JSON', 'Bitwarden CSV', '1Password CSV', '브라우저 CSV']);
  await page.click(D.all(dialog, (node) => node.getAttribute('aria-haspopup') === 'listbox')[0]);
  await page.click(formats[3]);
  const confirm = buttonNamed(dialog, '가져오기');
  assert.equal(confirm.hidden, true);
  await page.click(buttonNamed(dialog, '파일 선택'));
  assert.equal(confirm.hidden, false);
  assert.match(D.text(dialog), /가져오기 가능 1개/);
  assert.doesNotMatch(D.text(dialog), /private-|imp_0123/);
  await page.click(confirm, false);
  assert.deepEqual(calls(), [{ action: 'lock_status' }, { action: 'preview_import', format: 'browser_csv' }]);
  await page.click(confirm);
  assert.equal(confirm.hidden, true);
  assert.deepEqual(calls().at(-1), { action: 'commit_import', import_token: token });
  await page.click(buttonNamed(dialog, '닫기'));

  for (const [id, label, confirmLabel, action] of [
    ['restore-vault', '백업 복원', '복원 확인', 'restore_backup'],
    ['export-vault', '내보내기', '백업 저장 확인', 'export_backup'],
  ]) {
    const row = settingsRow(page, id);
    await page.click(buttonNamed(row, label));
    dialog = openDialog();
    assert.equal(calls().some((body) => body.action === action), false);
    await page.click(buttonNamed(dialog, confirmLabel), false);
    assert.equal(calls().some((body) => body.action === action), false);
    await page.click(buttonNamed(dialog, confirmLabel));
    assert.deepEqual(calls().at(-1), { action });
    assert.doesNotMatch(D.text(row), /private-/);
  }
  assert.match(D.text(settingsRow(page, 'restore-vault')), /복원을 취소/);
  assert.match(D.text(settingsRow(page, 'export-vault')), /항목 1개를 암호화/);
});

test('standalone hash transitions keep the six views and anchors and clear a revealed TOTP', async () => {
  const views = ['passwords', 'passkeys', 'cards', 'sync', 'backup', 'security'];
  const page = await mountLockPage(({ action }) => {
    if (action === 'lock_status') return { ok: true, lock: snapshot('unlocked') };
    const result = { ok: true, names: ['otp'], totpNames: ['otp'] };
    if (action === 'show_totp') return { ...result, code: '314159', expiresAt: 1_800_000_040 };
    assert.equal(action, 'list');
    return result;
  }, { managementViews: true });
  const assertView = (view) => {
    for (const name of views) assert.equal(page.element('vault-view-' + name).hidden, name !== view);
    assert.equal(page.element('vault-management').hidden, false);
    assert.equal(settingsRoot(page).hidden, true);
    assert.equal(settingsRoot(page).children.length, 0);
  };
  assertView('passwords');
  const reveal = D.all(page.element('vault-items'), (node) => node.getAttribute('data-vault-action') === 'show_totp')[0];
  await page.click(reveal);
  assert.match(D.text(page.element('vault-items')), /314159/);
  for (const view of views.slice(1)) {
    await page.win.setHash(view);
    assertView(view);
  }
  assert.doesNotMatch(D.text(page.element('vault-items')), /314159/);
  await page.win.setHash('vault-backup-header-container');
  assertView('backup');
  assert.equal(page.element('vault-backup-header-container').scrolledIntoView, 1);
  await page.win.setHash('passwords');
  await page.click(reveal);
  assert.match(D.text(page.element('vault-items')), /314159/);
  await page.win.setHash('settings-passwords');
  assert.equal(page.element('vault-management').hidden, true);
  assert.equal(settingsRoot(page).hidden, true);
  assert.equal(page.element('vault-items').children.length, 0);
  assert.equal(page.reloads(), 1);
});

test('locked state hides vault items/forms/backups, shows lock gate, and unlocks into list load', async () => {
  let lock = snapshot('locked', { backoffRemainingSecs: 15, failedAttempts: 5 });
  const { element, calls, click, submit } = await mountLockPage(async (body) => {
    if (body.action === 'lock_status') return { ok: true, lock };
    if (body.action === 'unlock_password') {
      lock = snapshot('unlocked');
      return { ok: true, cancelled: false, lock };
    }
    if (body.action === 'list') {
      return { ok: true, names: ['alpha', 'otp-item'], totpNames: ['otp-item'], cancelled: false };
    }
    throw new Error(`unexpected action ${body.action}`);
  });

  // Initial load stops at lock_status and never fetches list while locked
  assert.deepEqual(calls.map((c) => c.body), [{ action: 'lock_status' }]);
  assert.equal(element('vault-lock-gate').hidden, false);
  assert.equal(element('vault-add').hidden, true);
  assert.equal(element('vault-backup-section').hidden, true);
  assert.equal(element('vault-items-section').hidden, true);
  assert.equal(element('vault-items').children.length, 0);
  assert.match(element('vault-lock-gate-detail').textContent, /15초/);

  // Attempts to add or open backup while locked are completely blocked
  element('vault-name').value = 'blocked-item';
  await submit('vault-generate');
  await click('vault-restore');
  assert.equal(calls.length, 1);

  // Unlocking via trusted click loads the item list and reveals workspace
  await click('vault-unlock-password');
  assert.deepEqual(
    calls.map((c) => c.body),
    [{ action: 'lock_status' }, { action: 'unlock_password' }, { action: 'list' }],
  );
  assert.equal(element('vault-lock-gate').hidden, true);
  assert.equal(element('vault-lock-now').hidden, false);
  assert.equal(element('vault-add').hidden, false);
  assert.equal(element('vault-backup-section').hidden, false);
  assert.equal(element('vault-items-section').hidden, false);
  assert.equal(element('vault-items').children.length, 2);
  assert.match(element('vault-lock-detail').textContent, /잠금 해제됨 · 자동 잠금까지 약 30분/);
});

test('lock_now immediately clears revealed TOTP and items DOM and transitions to lock gate', async () => {
  let lock = snapshot('unlocked');
  const { element, calls, click } = await mountLockPage(async (body) => {
    if (body.action === 'lock_status') return { ok: true, lock };
    if (body.action === 'list') return { ok: true, names: ['totp-entry'], totpNames: ['totp-entry'], cancelled: false };
    if (body.action === 'show_totp') {
      return { ok: true, names: ['totp-entry'], totpNames: ['totp-entry'], cancelled: false, code: '654321', expiresAt: 1_800_000_040 };
    }
    if (body.action === 'lock_now') {
      lock = snapshot('locked');
      return { ok: true, lock };
    }
    throw new Error(`unexpected action ${body.action}`);
  });

  const row = element('vault-items').children[0];
  const toggle = D.all(row, (node) => node.getAttribute('data-vault-action') === 'show_totp')[0];
  await click(toggle);
  assert.match(D.text(element('vault-items')), /654321/);

  await click('vault-lock-now');
  assert.equal(element('vault-lock-gate').hidden, false);
  assert.equal(element('vault-items').children.length, 0);
  assert.doesNotMatch(D.text(element('vault-items')), /654321/);
  assert.equal(element('vault-add').hidden, true);
  assert.deepEqual(calls.at(-1).body, { action: 'lock_now' });
});

test('viewGeneration discards a late-arriving list response after lock_now transition', async () => {
  let lock = snapshot('unlocked');
  let resolveLateList;
  const { element, click, flush } = await mountLockPage(async (body) => {
    if (body.action === 'lock_status') return { ok: true, lock };
    if (body.action === 'list') {
      return new Promise((resolve) => { resolveLateList = resolve; });
    }
    if (body.action === 'lock_now') {
      lock = snapshot('locked');
      return { ok: true, lock };
    }
    throw new Error(`unexpected action ${body.action}`);
  });

  assert.equal(typeof resolveLateList, 'function', 'initial list request should be in flight');

  // User clicks lock_now BEFORE the in-flight list resolves
  await click('vault-lock-now');
  assert.equal(element('vault-lock-gate').hidden, false);
  assert.equal(element('vault-items').children.length, 0);

  // Now the stale list response arrives late; viewGeneration MUST discard it!
  resolveLateList({ ok: true, names: ['secret-after-lock'], totpNames: [], cancelled: false });
  await flush();
  assert.equal(element('vault-items').children.length, 0);
  assert.doesNotMatch(D.text(element('vault-items')), /secret-after-lock/);
  assert.equal(element('vault-lock-gate').hidden, false);
});

test('lock requests strip plaintext fields (Zero-Plaintext-JS) and enroll_lock keeps DOM clean', async () => {
  const sent = [];
  const send = createRequest(async (_method, _url, body) => {
    sent.push(body);
    return {
      json: {
        ok: true,
        cancelled: false,
        recoveryKeyShownNatively: true,
        recoveryKey: 'SHOULD_BE_STRIPPED_FROM_CLIENT_OBJECT',
        password: 'SHOULD_BE_STRIPPED',
        lock: snapshot('unlocked'),
      },
    };
  });

  const enrolled = await send({
    action: 'enroll_lock',
    password: 'synthetic-master-password',
    recovery_key: 'synthetic-recovery-key',
    value: 'synthetic-value',
  });
  assert.deepEqual(sent, [{ action: 'enroll_lock' }]);
  assert.deepEqual(enrolled, {
    lock: snapshot('unlocked'),
    cancelled: false,
    recoveryKeyShownNatively: true,
  });
  assert.equal('recoveryKey' in enrolled, false);
  assert.equal('password' in enrolled, false);

  // Backup locked error message is surfaced accurately without masking
  const lockedMsg = 'Vault가 잠겨 있습니다. 먼저 잠금을 해제해 주세요.';
  await assert.rejects(
    createRequest(async () => ({ json: { ok: false, error: lockedMsg } }))({ action: 'export_backup' }),
    { message: lockedMsg },
  );
});

test('all lock buttons ignore untrusted events and inactive userActivation', async () => {
  let lock = snapshot('uninitialized');
  const { calls, click, userActivation } = await mountLockPage(async (body) => {
    if (body.action === 'lock_status') return { ok: true, lock };
    if (body.action === 'list') return { ok: true, names: [], totpNames: [], cancelled: false };
    return { ok: true, cancelled: false, recoveryKeyShownNatively: true, lock };
  });
  const baseline = calls.length;

  const buttons = [
    'vault-enroll-lock',
    'vault-lock-now',
    'vault-unlock-password',
    'vault-unlock-recovery',
    'vault-reset-password',
  ];
  for (const id of buttons) {
    await click(id, false);
    userActivation.isActive = false;
    await click(id, true);
    userActivation.isActive = true;
  }
  assert.equal(calls.length, baseline, 'no lock action should execute without trusted active gesture');
});

test('periodic idle poll and visibilitychange immediately clear DOM when session auto-locks', async () => {
  let lock = snapshot('unlocked');
  const { element, win, setHidden, flush } = await mountLockPage(async (body) => {
    if (body.action === 'lock_status') return { ok: true, lock };
    if (body.action === 'list') return { ok: true, names: ['bank-login'], totpNames: [], cancelled: false };
    throw new Error(`unexpected action ${body.action}`);
  });

  assert.equal(element('vault-items').children.length, 1);

  // Simulate 30-minute idle expiration occurring on the host side
  lock = snapshot('locked');
  win.runTimers();
  await flush();
  assert.equal(element('vault-items').children.length, 0);
  assert.equal(element('vault-lock-gate').hidden, false);

  // Re-unlock on host side and verify visibilitychange restores state and reloads list cleanly
  lock = snapshot('unlocked');
  await setHidden(true);
  await setHidden(false);
  await flush();
  assert.equal(element('vault-lock-gate').hidden, true);
  assert.equal(element('vault-lock-now').hidden, false);
  assert.equal(element('vault-items').children.length, 1);
});

test('createRequest validates verify_autofill_target schema and rejects locked+allowed inconsistency', async () => {
  const sent = [];
  const send = createRequest(async (_method, _url, body) => {
    sent.push(body);
    return {
      json: {
        ok: true,
        allowed: true,
        decision: 'allow',
        vaultLocked: false,
        extraSecret: 'ignored',
      },
    };
  });

  const payload = {
    action: 'verify_autofill_target',
    saved_origin: 'https://login.example.com',
    ancestors_top_to_target: ['https://login.example.com/signin'],
    target_is_main: true,
    target_sandboxed_opaque: false,
    field_type: 'password',
    password: 'must-never-be-sent',
  };
  const reply = await send(payload);
  assert.deepEqual(reply, { allowed: true, decision: 'allow', vaultLocked: false });
  assert.equal('password' in sent[0], false);

  // Fail-closed: vaultLocked === true && allowed === true MUST be rejected
  await assert.rejects(
    createRequest(async () => ({
      json: { ok: true, allowed: true, decision: 'allow', vaultLocked: true },
    }))(payload),
    /자동완성 검증 응답/,
  );

  // Unknown decision code MUST be rejected
  await assert.rejects(
    createRequest(async () => ({
      json: { ok: true, allowed: false, decision: 'unknown_code', vaultLocked: false },
    }))(payload),
    /자동완성 검증 응답/,
  );

  // Invalid field_type rejected before API call
  await assert.rejects(
    send({ ...payload, field_type: 'credit_card' }),
    /자동완성 오리진 요청 형식/,
  );
});

test('createRequest supports host-verified verify_tab_autofill and enforces tab_id / locked guards', async () => {
  const sent = [];
  const send = createRequest(async (_method, _url, body) => {
    sent.push(body);
    return {
      json: {
        ok: true,
        allowed: true,
        decision: 'allow',
        vaultLocked: false,
        verifiedBy: 'cef_frame_and_cdp_origin',
      },
    };
  });

  const reply = await send({
    action: 'verify_tab_autofill',
    saved_origin: 'https://login.example.com',
    field_type: 'password',
    tab_id: 7,
    spoofed: 'ignored',
  });
  assert.deepEqual(sent[0], {
    action: 'verify_tab_autofill',
    saved_origin: 'https://login.example.com',
    field_type: 'password',
    tab_id: 7,
  });
  assert.deepEqual(reply, {
    allowed: true,
    decision: 'allow',
    vaultLocked: false,
    verifiedBy: 'cef_frame_and_cdp_origin',
  });

  await assert.rejects(
    send({
      action: 'verify_tab_autofill',
      saved_origin: 'https://login.example.com',
      field_type: 'password',
      tab_id: 0,
    }),
    /자동완성 오리진 요청 형식/,
  );

  await assert.rejects(
    createRequest(async () => ({
      json: {
        ok: true,
        allowed: true,
        decision: 'allow',
        vaultLocked: true,
        verifiedBy: 'cef_frame_and_cdp_origin',
      },
    }))({
      action: 'verify_tab_autofill',
      saved_origin: 'https://login.example.com',
      field_type: 'password',
    }),
    /자동완성 검증 응답/,
  );
});

test('P2 locked state marks requires-unlock rail links aria-disabled and restores them upon unlock', async () => {
  const doc = D.makeDoc();
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => Object.assign(origCreate(tag), {
    classList: { toggle() {} },
    append(...children) { children.forEach((c) => this.appendChild(c)); },
    replaceChildren(...children) {
      for (const c of [...this.children]) this.removeChild(c);
      this.append(...children);
    },
    querySelectorAll() { return []; },
  });
  const nodes = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g),
    ([, tag, id]) => [id, Object.assign(doc.createElement(tag), { id })]));
  const lockLink = doc.createElement('a');
  lockLink.setAttribute('href', '#vault-lock-bar');
  lockLink.className = 'ui-row is-selected';
  const itemsLink = doc.createElement('a');
  itemsLink.setAttribute('href', '#vault-items-section');
  itemsLink.setAttribute('data-vault-requires-unlock', 'true');
  itemsLink.className = 'ui-row';
  const railSections = nodes.get('vault-rail-sections');
  railSections.appendChild(lockLink);
  railSections.appendChild(itemsLink);
  doc.getElementById = (id) => nodes.get(id);
  doc.querySelectorAll = (sel) => (sel.includes('vault-rail-sections') ? railSections.children : []);

  let state = 'locked';
  const userActivation = { isActive: true };
  const win = Object.assign(D.fakeWin(), {
    document: doc,
    chrome: D.fakeChrome(),
    Date: { now: () => 1_800_000_010_000 },
    navigator: { userActivation },
    naruApi: async (_m, _u, body) => {
      if (body.action === 'lock_status') return { json: { ok: true, lock: snapshot(state) } };
      if (body.action === 'unlock_password') { state = 'unlocked'; return { json: { ok: true, cancelled: false, lock: snapshot('unlocked') } }; }
      if (body.action === 'list') return { json: { ok: true, names: [], totpNames: [] } };
      return { json: { ok: true } };
    },
  });
  win.top = win;
  start(win);
  await new Promise((r) => setImmediate(r));

  assert.equal(itemsLink.getAttribute('aria-disabled'), 'true');
  assert.equal(itemsLink.getAttribute('tabindex'), '-1');

  await nodes.get('vault-unlock-password').fire('click', { isTrusted: true });
  await new Promise((r) => setImmediate(r));
  assert.equal(itemsLink.getAttribute('aria-disabled'), null);
  assert.equal(itemsLink.getAttribute('tabindex'), null);
});

test('Audit M-07: locking relocates focus to visible unlock button and unlocking restores focus to rail link', async () => {
  const doc = D.makeDoc();
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => Object.assign(origCreate(tag), {
    classList: { toggle() {} },
    append(...children) { children.forEach((c) => this.appendChild(c)); },
    replaceChildren(...children) {
      for (const c of [...this.children]) this.removeChild(c);
      this.append(...children);
    },
    querySelectorAll() { return []; },
  });
  const nodes = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g),
    ([, tag, id]) => [id, Object.assign(doc.createElement(tag), { id })]));
  const lockLink = doc.createElement('a');
  lockLink.setAttribute('href', '#vault-lock-bar');
  lockLink.className = 'ui-row is-selected';
  const itemsLink = doc.createElement('a');
  itemsLink.setAttribute('href', '#vault-items-section');
  itemsLink.setAttribute('data-vault-requires-unlock', 'true');
  itemsLink.className = 'ui-row';
  const railSections = nodes.get('vault-rail-sections');
  railSections.appendChild(lockLink);
  railSections.appendChild(itemsLink);
  nodes.get('vault-lock-gate').appendChild(nodes.get('vault-unlock-password'));
  doc.getElementById = (id) => nodes.get(id);
  doc.querySelectorAll = (sel) => (sel.includes('vault-rail-sections') ? railSections.children : []);

  let state = 'unlocked';
  const win = Object.assign(D.fakeWin(), {
    document: doc,
    chrome: D.fakeChrome(),
    Date: { now: () => 1_800_000_010_000 },
    navigator: { userActivation: { isActive: true } },
    naruApi: async (_m, _u, body) => {
      if (body.action === 'lock_status') return { json: { ok: true, lock: snapshot(state) } };
      if (body.action === 'lock_now') { state = 'locked'; return { json: { ok: true, lock: snapshot('locked') } }; }
      if (body.action === 'unlock_password') { state = 'unlocked'; return { json: { ok: true, cancelled: false, lock: snapshot('unlocked') } }; }
      if (body.action === 'list') return { json: { ok: true, names: [], totpNames: [] } };
      return { json: { ok: true } };
    },
  });
  win.top = win;
  start(win);
  await new Promise((r) => setImmediate(r));

  itemsLink.focus();
  assert.equal(doc.activeElement, itemsLink);
  await nodes.get('vault-lock-now').fire('click', { isTrusted: true });
  await new Promise((r) => setImmediate(r));
  assert.equal(doc.activeElement, nodes.get('vault-unlock-password'));

  await nodes.get('vault-unlock-password').fire('click', { isTrusted: true });
  await new Promise((r) => setImmediate(r));
  assert.equal(doc.activeElement, lockLink);
});
