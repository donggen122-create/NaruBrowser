'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const extension = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const { mount, start } = require(path.join(extension, 'context-activity.js'));
const html = readFileSync(path.join(extension, 'context-activity.html'), 'utf8');

function fixture(initial = {}) {
  const doc = D.makeDoc();
  const chrome = D.fakeChrome();
  const byId = new Map();
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const element = createElement(tag);
    element.append = (...children) => children.forEach((child) => element.appendChild(child));
    element.replaceChildren = (...children) => {
      for (const child of [...element.children]) element.removeChild(child);
      element.append(...children);
    };
    element.querySelectorAll = (tagName) => D.all(element, (node) => node.tagName === tagName.toUpperCase());
    element.select = () => {};
    return element;
  };
  for (const [, tag, id] of html.matchAll(/<(\w+)[^>]* id="(activity-[^"]+)"/g)) byId.set(id, doc.createElement(tag));
  doc.getElementById = (id) => byId.get(id);
  const get = (id) => doc.getElementById(`activity-${id}`);
  const dialog = get('confirm');
  dialog.showModal = () => { dialog.open = true; };
  const review = get('review-dialog');
  review.showModal = () => { review.open = true; };
  review.close = () => { review.open = false; return review.fire('close'); };
  const confirm = async (answer = 'accept') => {
    assert.equal(dialog.open, true);
    dialog.open = false;
    dialog.returnValue = answer;
    await dialog.fire('close');
  };
  const state = {
    view: { ok: true, enabled: false, collecting: false, busy: false, revision: '1', domains: [], apps: [], retention_days: 7, days: [], error: null, ...initial },
    commands: [], failView: false,
  };
  const api = async (method, url, body) => {
    assert.equal(method, 'POST');
    assert.equal(url, '/v1/context-activity');
    state.commands.push(body);
    const view = state.view;
    if (body.op === 'view') return { json: state.failView ? null : view };
    if (body.revision !== view.revision) return { json: { ok: false, error: '설정이 변경되었습니다.' } };
    if (body.op === 'set_enabled' && body.enabled && view.busy) {
      return { json: { ok: false, error: '다른 프로필이 수집하고 있습니다.' } };
    }
    const patch = {};
    if (body.op === 'configure') {
      patch.domains = body.domains;
      patch.apps = body.apps;
      patch.retention_days = body.retention_days;
    } else if (body.op === 'set_enabled') {
      patch.enabled = body.enabled;
      patch.collecting = body.enabled && !view.busy;
    } else if (body.op === 'set_ocr_enabled') {
      patch.ocr_enabled = body.enabled;
    } else if (body.op === 'delete') {
      patch.days = [];
    }
    state.view = { ...view, ...patch, revision: String(Number(view.revision) + 1) };
    return { json: state.view };
  };
  const source = async (kind, value) => {
    get(`${kind}-input`).value = value;
    await get(`${kind}-form`).fire('submit');
  };
  const chooseRetention = async (days) => {
    get('retention').value = String(days);
    await get('retention').fire('change');
  };
  return { doc, get, state, api, chrome, confirm, source, chooseRetention };
}

async function open(initial, openReviewDraft) {
  const activity = fixture(initial);
  await mount(activity.doc, activity.api, activity.chrome, openReviewDraft);
  return activity;
}

function settingsFixture(initial, { embedded = false, localStorage = null } = {}) {
  const activity = fixture(initial);
  const { doc, chrome, get, api } = activity;
  const win = D.fakeWin();
  const assigned = [];
  const reloads = [];
  win.document = doc;
  win.chrome = chrome;
  win.localStorage = localStorage;
  win.top = embedded ? {} : win;
  win.location = {
    pathname: '/context-activity.html', hash: '#settings-context',
    assign: (href) => assigned.push(href), reload: () => reloads.push(win.location.hash),
  };
  win.navigator = { userActivation: { isActive: true } };
  win.naruApi = {
    contextActivity: async (body) => (await api('POST', '/v1/context-activity', body)).json,
    activityDigest: () => assert.fail('settings requested an activity digest'),
  };
  function allowRemoval(target) {
    target.removeEventListener = (name, handler) => {
      target.listeners[name] = (target.listeners[name] || []).filter((fn) => fn !== handler);
    };
  }
  allowRemoval(win);
  allowRemoval(doc);
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const node = createElement(tag);
    allowRemoval(node);
    node.clientWidth = 800;
    node.getBoundingClientRect = () => ({ top: 0 });
    const add = node.addEventListener.bind(node);
    node.addEventListener = (name, handler, capture) => {
      if (capture === true) (node.listeners[name] ||= []).unshift(handler);
      else add(name, handler);
    };
    node.fire = async (name, extra = {}) => {
      const event = {
        isTrusted: true, preventDefault() {}, stopPropagation() {},
        stopImmediatePropagation() { this.stopped = true; }, ...extra,
      };
      for (const handler of node.listeners[name] || []) {
        await handler(event);
        if (event.stopped) break;
      }
    };
    if (tag === 'dialog') {
      node.showModal = () => { node.open = true; };
      node.close = () => { node.open = false; };
    }
    return node;
  };
  doc.body.classList = { add() {} };
  const target = get('settings-root');
  const management = get('management');
  management.remove = () => management.parentNode.removeChild(management);
  target.hidden = management.hidden = true;
  for (const node of [target, management, get('confirm')]) doc.body.appendChild(node);
  const editor = get('source-editor');
  const actions = get('editor-actions');
  management.append(editor, actions);
  for (const id of ['domains', 'apps', 'domain-form', 'app-form']) editor.appendChild(get(id));
  for (const id of ['save', 'reset', 'settings-message']) actions.appendChild(get(id));
  allowRemoval(get('confirm'));

  const find = (node, name, value) => D.all(node, (el) => el.getAttribute(name) === value);
  const row = (id) => find(target, 'data-settings-row', id)[0];
  const button = (id) => D.all(row(id), (el) => el.tagName === 'BUTTON')[0];
  const modal = () => D.all(target, (el) => el.tagName === 'DIALOG' && el.open)[0];
  const clickRetention = async (days) => {
    const retention = row('context-retention');
    await button('context-retention').click();
    await find(retention, 'data-id', String(days))[0].click();
    await new Promise((resolve) => setImmediate(resolve));
  };
  return { ...activity, win, assigned, reloads, target, management, find, row, button, modal, clickRetention, ready: start(win) };
}

const dayReport = (date, entries) => ({ day: Date.parse(date) / 86_400_000, entries });
const entry = (kind, name, count) => ({ kind, name, count });

test('settings hash mounts the catalog rail only in the top-level protected document', async () => {
  const embedded = settingsFixture({}, { embedded: true });
  assert.equal(embedded.ready, undefined);
  assert.deepEqual(embedded.state.commands, []);
  assert.equal(embedded.target.hidden, true);

  const f = settingsFixture({ ocr_available: false });
  await f.ready;
  assert.deepEqual(f.state.commands, [{ op: 'view' }]);
  assert.equal(f.target.hidden, false);
  assert.equal(f.management.parentNode, null);
  const activeLinks = f.find(f.target, 'aria-current', 'page')
    .filter((link) => link.parentNode.getAttribute('aria-hidden') !== 'true');
  assert.deepEqual(activeLinks.map(D.text), ['상황 인식']);
  assert.equal(f.find(f.target, 'data-page', 'memory')[0].getAttribute('aria-expanded'), 'true');
  assert.deepEqual(D.all(f.target, (node) => node.tagName === 'SECTION')
    .map((section) => section.children.find((child) => child.tagName === 'H2')?.textContent),
  ['수집', undefined, '기록']);
  assert.match(D.text(f.row('context-enabled')), /허용한 사이트와 앱의 활동을 이 기기에 기록합니다\./);
  assert.match(D.text(f.row('context-allowlist')), /이 목록의 사이트와 앱만 기록합니다\./);
  assert.equal(f.row('context-ocr'), undefined);
  assert.doesNotMatch(D.text(f.target), /AI와 활동 돌아보기|날짜별 활성화 횟수|로컬 OCR 및 활동 요약/);
  for (const [pageId, href] of [['general', 'settings.html#general'], ['passwords', 'vault.html#settings-passwords']]) {
    const link = f.find(f.target, 'data-page', pageId)[0];
    assert.equal(link.getAttribute('target'), '_top');
    assert.equal(link.getAttribute('href'), href);
    await link.click();
  }
  assert.deepEqual(f.assigned, ['settings.html#general', 'vault.html#settings-passwords']);
  await f.win.setHash('');
  assert.deepEqual(f.reloads, ['']);
  assert.equal(f.target.children.length, 0);
  await f.doc.fire('visibilitychange');
  assert.equal(f.state.commands.length, 1);
});

test('context settings search excludes mini-popup shortcuts unless mirrored enabled and tracks OCR availability', async () => {
  const store = new Map();
  const storage = { getItem: (key) => (store.has(key) ? store.get(key) : null), setItem: (key, val) => store.set(key, String(val)) };
  const fOff = settingsFixture({ ocr_available: false }, { localStorage: storage });
  await fOff.ready;
  const searchOff = fOff.find(fOff.target, 'role', 'combobox')[0];
  const listOff = fOff.find(fOff.target, 'role', 'listbox')[0];
  const texts = (list) => D.all(list, (node) => node.getAttribute('role') === 'option').map(D.text);
  searchOff.focus();
  searchOff.value = '미니 팝업';
  await searchOff.fire('input');
  assert.ok(!texts(listOff).some((label) => label.includes('키보드 단축키') || label.includes('기본값으로 복원')));
  searchOff.value = 'OCR';
  await searchOff.fire('input');
  assert.equal(texts(listOff).length, 0);

  store.set('naru.settings.miniPopupEnabled', '1');
  const fOn = settingsFixture({ ocr_available: true }, { localStorage: storage });
  await fOn.ready;
  const searchOn = fOn.find(fOn.target, 'role', 'combobox')[0];
  const listOn = fOn.find(fOn.target, 'role', 'listbox')[0];
  searchOn.focus();
  searchOn.value = '기본값으로 복원';
  await searchOn.fire('input');
  assert.ok(texts(listOn).some((label) => label.includes('미니 팝업')));
  searchOn.value = 'OCR';
  await searchOn.fire('input');
  assert.ok(texts(listOn).some((label) => label.includes('상황 인식')));

  const fireStorage = async (event) => {
    for (const listener of [...(fOff.win.listeners.storage || [])]) await listener(event);
  };
  store.set('naru.settings.miniPopupEnabled', '1');
  await fireStorage({ key: 'naru.settings.miniPopupEnabled', newValue: '1' });
  searchOff.value = '기본값으로 복원';
  await searchOff.fire('input');
  assert.ok(texts(listOff).some((label) => label.includes('미니 팝업')));

  store.set('naru.settings.miniPopupEnabled', '0');
  await fireStorage({ key: 'naru.settings.miniPopupEnabled', newValue: '0' });
  searchOff.value = '기본값으로 복원';
  await searchOff.fire('input');
  assert.ok(!texts(listOff).some((label) => label.includes('미니 팝업')));

  await fOff.win.setHash('');
  assert.equal((fOff.win.listeners.storage || []).length, 0);
});

test('settings keeps collection, Windows OCR consent, and deleting each supported range independent', async () => {
  const f = settingsFixture({
    enabled: true, collecting: true, ocr_available: true,
    days: [dayReport('2026-11-21', [entry('app', 'notes.exe', 3)])],
  });
  await f.ready;
  const collection = f.button('context-enabled');
  const ocr = f.button('context-ocr');
  assert.match(D.text(f.row('context-ocr')), /허용한 Windows 앱에서 텍스트를 읽습니다\./);
  assert.equal(ocr.getAttribute('aria-checked'), 'false');
  await ocr.fire('click', { isTrusted: false });
  f.win.navigator.userActivation.isActive = false;
  await ocr.click();
  assert.equal(f.state.commands.length, 1);
  f.win.navigator.userActivation.isActive = true;
  await ocr.click();
  await collection.click();
  assert.equal(ocr.getAttribute('aria-checked'), 'true');
  assert.equal(collection.getAttribute('aria-checked'), 'false');
  assert.equal(f.state.view.days.length, 1);
  await ocr.click();
  assert.equal(ocr.getAttribute('aria-checked'), 'false');
  assert.equal(f.state.view.days.length, 1);
  await collection.click();
  const deleteHistory = f.button('clear-context-history');
  await deleteHistory.click();
  const cancel = D.all(f.modal(), (node) => node.tagName === 'BUTTON' && node.textContent === '취소')[0];
  assert.equal(f.doc.activeElement, cancel);
  await cancel.click();
  assert.equal(f.doc.activeElement, deleteHistory);
  assert.equal(f.state.view.days.length, 1);
  for (const [index, range] of ['today', '7d', 'all'].entries()) {
    await deleteHistory.click();
    const dialog = f.modal();
    const choices = D.all(dialog, (node) => node.tagName === 'LABEL');
    assert.deepEqual(choices.map(D.text), ['오늘', '최근 7일', '전체 기록']);
    choices.forEach((choice, i) => { choice.children[0].checked = i === index; });
    await D.all(dialog, (node) => node.tagName === 'BUTTON' && node.textContent === '삭제')[0].click();
    assert.deepEqual(f.state.commands.at(-1), { op: 'delete', range, revision: String(5 + index) });
    assert.equal(f.doc.activeElement, deleteHistory);
  }
  assert.deepEqual(f.state.commands.slice(1, 5), [
    { op: 'set_ocr_enabled', enabled: true, revision: '1' },
    { op: 'set_enabled', enabled: false, revision: '2' },
    { op: 'set_ocr_enabled', enabled: false, revision: '3' },
    { op: 'set_enabled', enabled: true, revision: '4' },
  ]);
  assert.equal(collection.getAttribute('aria-checked'), 'true');
  assert.deepEqual(f.chrome.log.messages, Array(7).fill({ type: 'naru-context-activity-changed' }));
});

test('settings retention saves only its choice and allowlist removal confirms again after a conflict', async () => {
  const f = settingsFixture({ domains: ['old.test'], apps: ['notes.exe'] });
  await f.ready;
  const get = f.get;
  await f.button('context-allowlist').click();
  await D.all(get('domains'), (node) => node.textContent === '빼기')[0].click();
  await f.source('domain', 'new.test');
  await D.all(f.modal(), (node) => node.textContent === '닫기')[0].click();

  const retention = f.row('context-retention');
  const description = () => D.all(retention, (node) => node.className === 'ui-settings-row-desc')[0].textContent;
  assert.equal(description(), '7일');
  await f.clickRetention(1);
  assert.match(get('confirm-detail').textContent, /새 보관 기간\(1일\)/);
  assert.equal(description(), '7일');
  await f.confirm('cancel');
  assert.deepEqual(f.state.commands, [{ op: 'view' }]);
  await f.clickRetention(30);
  assert.equal(description(), '30일');
  assert.deepEqual(f.state.commands.at(-1), { op: 'configure', revision: '1', domains: ['old.test'], apps: ['notes.exe'], retention_days: 30 });

  await f.button('context-allowlist').click();
  await get('save').click();
  assert.match(get('confirm-detail').textContent, /항목의 기록이 모두 삭제됩니다\.\nold\.test/);
  f.state.view = { ...f.state.view, revision: '3', apps: ['notes.exe', 'calc.exe'] };
  await f.confirm();
  assert.deepEqual(f.state.commands.slice(-2), [
    { op: 'configure', revision: '2', domains: ['new.test'], apps: ['notes.exe'], retention_days: 30 },
    { op: 'view' },
  ]);
  assert.match(get('settings-message').textContent, /설정이 변경되었습니다/);
  assert.equal(f.modal().open, true);
  await get('save').click();
  await f.confirm();
  assert.deepEqual(f.state.commands.at(-1), {
    op: 'configure', revision: '3', domains: ['new.test'], apps: ['notes.exe', 'calc.exe'], retention_days: 30,
  });
  assert.equal(f.modal(), undefined);
  assert.equal(f.doc.activeElement, f.button('context-allowlist'));
});

test('activity review previews selected UTC days, aggregates sources, and hands off only the edited draft', async () => {
  const sent = [];
  const days = [
    dayReport('2026-11-21', [entry('domain', 'allowed.test', 3), entry('app', 'notes.exe', 2)]),
    dayReport('2026-11-20', [entry('domain', 'allowed.test', 4)]),
    dayReport('2026-11-19', [entry('app', 'older.exe', 1)]),
  ];
  const { get, state } = await open({ days }, async (text) => { sent.push(text); return true; });
  await get('review').click();
  assert.equal(get('review-from').value, '2026-11-21');
  get('review-from').value = '2026-11-20';
  await get('review-from').fire('change');
  const text = get('review-prompt').value;
  assert.match(text, /allowed\.test  7회/);
  assert.match(text, /notes\.exe  2회/);
  assert.match(text, /2026-11-20  사이트 4회, 앱 0회/);
  assert.doesNotMatch(text, /older\.exe/);
  await get('review-cancel').click();
  assert.deepEqual(sent, []);
  assert.equal(get('review-prompt').value, '');
  await get('review').click();
  get('review-prompt').value = '오늘 사이트 3회만 요약해 줘';
  await get('review-prompt').fire('input');
  await get('review-open').click();
  assert.deepEqual(sent, ['오늘 사이트 3회만 요약해 줘']);
  assert.deepEqual(state.commands.map(c => c.op), ['view', 'view']);
  assert.equal(get('review-dialog').open, false);
});

test('activity review protects changed or deleted data, enforces the prompt limit, and keeps a failed handoff editable', async () => {
  const sent = [];
  const days = [dayReport('2026-11-21', [entry('domain', 'allowed.test', 3)])];
  const { get, state } = await open({ days }, async (text) => { sent.push(text); return false; });
  await get('review').click();
  get('review-prompt').value = '가'.repeat(8001);
  await get('review-prompt').fire('input');
  assert.equal(get('review-open').disabled, true);
  get('review-prompt').value = '사용자가 확인한 초안';
  await get('review-prompt').fire('input');
  await get('review-open').click();
  assert.deepEqual(sent, ['사용자가 확인한 초안']);
  assert.equal(get('review-prompt').value, sent[0]);
  assert.equal(get('review-dialog').open, true);
  state.view = { ...state.view, days: [dayReport('2026-11-21', [entry('domain', 'updated.test', 1)])] };
  await get('review-open').click();
  assert.doesNotMatch(get('review-prompt').value, /allowed/);
  assert.match(get('review-prompt').value, /updated\.test/);
  assert.equal(sent.length, 1);
  state.view = { ...state.view, days: [] };
  await get('review-open').click();
  assert.equal(get('review-open').disabled, true);
  assert.equal(get('review-prompt').value, '');
  assert.equal(sent.length, 1);
});

test('validates names and saves the allowlists before starting, pausing or retrying the owner', async () => {
  const { get, state, chrome, source } = await open();
  await source('domain', 'https://example.com/articles');
  assert.match(get('settings-message').textContent, /도메인만/);
  await source('app', 'C:\\Apps\\notepad.exe');
  assert.match(get('settings-message').textContent, /경로 없이/);
  await source('domain', ' Docs.Example.COM. ');
  await source('domain', 'localhost');
  await source('app', ' Notepad.EXE ');
  assert.equal(state.commands.length, 1);
  await get('save').click();
  assert.deepEqual(state.commands.at(-1), {
    op: 'configure', revision: '1', domains: ['docs.example.com', 'localhost'], apps: ['notepad.exe'], retention_days: 7,
  });
  await get('toggle').click();
  assert.match(get('status').textContent, /이 프로필에서 수집 중/);
  state.view = { ...state.view, collecting: false, busy: true };
  await get('refresh').click();
  assert.equal(get('retry').hidden, false);
  assert.match(get('status').textContent, /다른 나루 프로필/);
  await get('retry').click();
  assert.match(get('collection-message').textContent, /다른 프로필이 수집/);
  state.view = { ...state.view, busy: false };
  await get('retry').click();
  assert.equal(get('retry').hidden, true);
  assert.match(get('status').textContent, /이 프로필에서 수집 중/);
  await get('toggle').click();
  assert.match(get('status').textContent, /꺼져 있습니다/);
  assert.deepEqual(chrome.log.messages, Array.from({ length: 4 }, () => ({ type: 'naru-context-activity-changed' })));
});

test('confirms replacing a saved source and shortening retention before persisting either', async () => {
  const { get, source, state, confirm, chooseRetention } = await open({ apps: ['notepad.exe'] });
  await get('apps').children[0].children[1].click();
  assert.equal(get('app-input').value, 'notepad.exe');
  await source('app', 'calc.exe');
  await chooseRetention(1);
  await get('save').click();
  assert.match(get('confirm-detail').textContent, /notepad\.exe/);
  assert.match(get('confirm-detail').textContent, /1일/);
  await confirm('cancel');
  assert.equal(state.commands.length, 1);
  await get('save').click();
  await confirm();
  assert.deepEqual(state.view.apps, ['calc.exe']);
  assert.equal(state.view.retention_days, 1);
});

test('refreshes a stale mutation and keeps draft removals and additions alongside concurrent additions', async () => {
  const { get, state, source, confirm } = await open({ domains: ['example.com'] });
  await get('domains').children[0].children[2].click();
  await source('domain', 'docs.example.com');
  state.view = { ...state.view, revision: '2', domains: ['example.com', 'another.example.com'], retention_days: 30 };
  await get('save').click();
  await confirm();
  assert.deepEqual(state.commands.map(({ op }) => op), ['view', 'configure', 'view']);
  assert.deepEqual(get('domains').children.map(({ children }) => children[0].textContent), ['another.example.com', 'docs.example.com']);
  assert.equal(get('retention').value, '30');
  assert.match(get('settings-message').textContent, /현재 설정을 불러왔습니다/);
  await get('save').click();
  await confirm();
  assert.deepEqual(state.commands.at(-1), {
    op: 'configure', revision: '2', domains: ['another.example.com', 'docs.example.com'], apps: [], retention_days: 30,
  });
});

test('keeps the draft when a stale request also fails to refresh, and waits for a fresh revision', async () => {
  const { get, state, source } = await open();
  await source('app', '도구.exe');
  state.view = { ...state.view, revision: '2' };
  state.failView = true;
  await get('save').click();
  assert.equal(get('save').disabled, true);
  assert.equal(get('apps').children[0].children[0].textContent, '도구.exe');
  assert.match(get('settings-message').textContent, /새로 고침/);
  state.failView = false;
  await get('refresh').click();
  assert.equal(get('save').disabled, false);
  await get('save').click();
  assert.deepEqual(state.view.apps, ['도구.exe']);
});

test('renders UTC date, source and count, and deletes only after confirmation for each range', async () => {
  const days = [{ day: Date.UTC(2026, 10, 22) / 86_400_000, entries: [
    { kind: 'domain', name: 'example.com', count: 2 }, { kind: 'app', name: 'notepad.exe', count: 1234 },
  ] }];
  const { get, state, confirm, doc } = await open({ days });
  const rows = get('summary-rows').children.map(({ children }) => children.map(({ textContent }) => textContent));
  assert.deepEqual(rows, [['2026-11-22', '사이트', 'example.com', '2'], ['2026-11-22', 'Windows 앱', 'notepad.exe', '1,234']]);
  doc.hidden = true;
  await doc.fire('visibilitychange');
  await get('refresh').click();
  assert.equal(state.commands.length, 1);
  doc.hidden = false;
  await doc.fire('visibilitychange');
  assert.equal(state.commands.length, 2);
  for (const range of ['today', '7d', 'all']) {
    const count = state.commands.length;
    await get(`delete-${range}`).click();
    assert.equal(state.commands.length, count);
    await confirm();
    assert.equal(state.commands.at(-1).range, range);
  }
  assert.equal(get('summary').hidden, true);
  assert.match(get('summary-empty').textContent, /기록이 없습니다/);
});


test('v1.4.0 context-activity mounts NaruActivitySummary when api.activityDigest is provided and prefers api.contextActivity', async () => {
  const settingsCalls = [];
  const digestCalls = [];
  const doc = D.makeDoc();
  const baseCreate = doc.createElement;
  doc.createElement = (tag) => Object.assign(baseCreate(tag), {
    append(...children) { for (const c of children) this.appendChild(c); },
    replaceChildren(...children) {
      for (const c of [...this.children]) this.removeChild(c);
      for (const c of children) this.appendChild(c);
    },
    querySelectorAll(sel) {
      const upper = sel.toUpperCase();
      return D.all(this, (n) => n.tagName === upper);
    },
  });
  const nodeFs = require('node:fs');
  const nodePath = require('node:path');
  const html = nodeFs.readFileSync(nodePath.join(__dirname, '..', '..', 'cef-host', 'extension', 'context-activity.html'), 'utf8');
  const byId = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g), ([, tag, id]) => {
    const el = doc.createElement(tag);
    el.id = id;
    if (tag.toLowerCase() === 'dialog') {
      el.open = false;
      el.showModal = () => { el.open = true; };
      el.close = () => { el.open = false; };
    }
    return [id, el];
  }));
  doc.getElementById = (id) => byId.get(id) ?? null;

  const view = { ok: true, enabled: false, collecting: false, busy: false, revision: '1', domains: [], apps: [], retention_days: 7, days: [], ocr_enabled: false, ocr_available: true, ocr_snippet_count: 0 };
  const api = Object.assign(async () => {
    throw new Error('legacy fetch route must not be used when api.contextActivity exists');
  }, {
    contextActivity: async (body) => {
      settingsCalls.push(body);
      return view;
    },
    activityDigest: async (body) => {
      digestCalls.push(body);
      return { ok: true, generated_at_unix: 1795500000, included_count: 0, excluded_private_count: 0, excluded_sensitive_count: 0, truncated: false, items: [] };
    },
  });

  const navDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  try {
    Object.defineProperty(globalThis, 'navigator', {
      value: { userActivation: { isActive: true } },
      configurable: true,
    });
    const { mount } = require('../../cef-host/extension/context-activity.js');
    mount(doc, api, async () => true);
    await new Promise((r) => setImmediate(r));
    assert.ok(settingsCalls.some((c) => c.op === 'view'));
    const mountEl = byId.get('activity-summary-mount');
    assert.ok(mountEl.children.length > 0, 'mounts NaruActivitySummary panel');
    const refreshBtn = D.all(mountEl, (n) => n.getAttribute('data-action') === 'refresh-digest')[0];
    assert.ok(refreshBtn, 'has refresh-digest button');
    await refreshBtn.fire('click', { isTrusted: true });
    assert.equal(digestCalls.length, 1);
    assert.equal(digestCalls[0].action, 'build_digest');
    assert.equal(digestCalls[0].include_ocr, false);
  } finally {
    if (navDesc) {
      Object.defineProperty(globalThis, 'navigator', navDesc);
    } else {
      delete globalThis.navigator;
    }
  }
});

test('v1.4.0 context-activity and NaruActivitySummary share synchronized revision across toggles', async () => {
  const settingsCalls = [];
  const doc = D.makeDoc();
  const baseCreate = doc.createElement;
  doc.createElement = (tag) => Object.assign(baseCreate(tag), {
    append(...children) { for (const c of children) this.appendChild(c); },
    replaceChildren(...children) {
      for (const c of [...this.children]) this.removeChild(c);
      for (const c of children) this.appendChild(c);
    },
    querySelectorAll(sel) {
      const upper = sel.toUpperCase();
      return D.all(this, (n) => n.tagName === upper);
    },
  });
  const nodeFs = require('node:fs');
  const nodePath = require('node:path');
  const html = nodeFs.readFileSync(nodePath.join(__dirname, '..', '..', 'cef-host', 'extension', 'context-activity.html'), 'utf8');
  const byId = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g), ([, tag, id]) => {
    const el = doc.createElement(tag);
    el.id = id;
    if (tag.toLowerCase() === 'dialog') {
      el.open = false;
      el.showModal = () => { el.open = true; };
      el.close = () => { el.open = false; };
    }
    return [id, el];
  }));
  doc.getElementById = (id) => byId.get(id) ?? null;

  let hostView = {
    ok: true,
    enabled: false,
    collecting: false,
    busy: false,
    revision: '1',
    domains: [],
    apps: [],
    retention_days: 7,
    days: [],
    ocr_enabled: false,
    ocr_available: true,
    ocr_snippet_count: 1,
  };
  const api = Object.assign(async () => {
    throw new Error('legacy fetch must not be used');
  }, {
    contextActivity: async (body) => {
      settingsCalls.push(body);
      if (body.op === 'view') return { ...hostView };
      if (body.revision !== hostView.revision) {
        return { ok: false, error: '설정이 변경되었습니다.' };
      }
      const nextRev = String(Number(hostView.revision) + 1);
      if (body.op === 'set_enabled') {
        hostView = { ...hostView, enabled: Boolean(body.enabled), revision: nextRev };
      } else if (body.op === 'set_ocr_enabled') {
        hostView = { ...hostView, ocr_enabled: Boolean(body.enabled), ocr_snippet_count: body.enabled ? 1 : 0, revision: nextRev };
      }
      return { ...hostView };
    },
    activityDigest: async () => ({
      ok: true,
      generated_at_unix: 1795500000,
      included_count: 0,
      excluded_private_count: 0,
      excluded_sensitive_count: 0,
      truncated: false,
      items: [],
    }),
  });

  const navDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  try {
    Object.defineProperty(globalThis, 'navigator', {
      value: { userActivation: { isActive: true } },
      configurable: true,
    });
    const { mount } = require('../../cef-host/extension/context-activity.js');
    mount(doc, api, async () => true);
    await new Promise((r) => setImmediate(r));

    // Toggle main activity collection first -> advances hostView.revision to '2'.
    await byId.get('activity-toggle').click();
    assert.equal(hostView.revision, '2');

    // Toggle OCR via mounted summary controller -> must send revision '2' (not stale '1') and advance to '3'.
    const mountEl = byId.get('activity-summary-mount');
    const ocrCheckbox = D.all(mountEl, (n) => n.getAttribute('data-action') === 'toggle-ocr-enabled')[0];
    assert.ok(ocrCheckbox, 'has ocr-collection-toggle checkbox');
    ocrCheckbox.checked = true;
    await ocrCheckbox.fire('change', { isTrusted: true });

    const setOcrCall = settingsCalls.find((c) => c.op === 'set_ocr_enabled');
    assert.ok(setOcrCall);
    assert.equal(setOcrCall.revision, '2');
    assert.equal(hostView.revision, '3');
    assert.equal(hostView.ocr_enabled, true);

    // Next context-activity toggle uses '3' propagated back via onSettingsChanged -> advances to '4'.
    await byId.get('activity-toggle').click();
    assert.equal(settingsCalls.at(-1).op, 'set_enabled');
    assert.equal(settingsCalls.at(-1).revision, '3');
    assert.equal(hostView.revision, '4');
  } finally {
    if (navDesc) {
      Object.defineProperty(globalThis, 'navigator', navDesc);
    } else {
      delete globalThis.navigator;
    }
  }
});
