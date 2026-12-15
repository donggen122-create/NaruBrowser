'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const D = require('./fake-dom.cjs');
const C = require('../../cef-host/extension/settings-catalog.js');
const UI = require('../../cef-host/extension/settings-ui.js');

function fixture(pathname = '/settings.html', hash = '') {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.top = win;
  const addRemoval = (node) => {
    node.removeEventListener = (name, handler) => { node.listeners[name] = (node.listeners[name] || []).filter((fn) => fn !== handler); };
    return node;
  };
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const node = addRemoval(createElement(tag));
    node.ownerDocument = doc;
    node.blur = () => { if (doc.activeElement === node) doc.activeElement = null; };
    node.getBoundingClientRect = () => ({ left: 0, top: node.top || 0, width: 40 });
    return node;
  };
  addRemoval(win);
  win.fire = async (name, event = {}) => {
    for (const listener of win.listeners[name] || []) await listener(event);
  };
  addRemoval(doc);
  const assigned = [];
  win.location = { pathname, hash, assign: (url) => assigned.push(url) };
  win.history = { pushed: [], replaced: [], pushState(state, _unused, dest) {
    this.state = state; this.pushed.push(dest); win.location.hash = dest;
  }, replaceState(state, _unused, dest) {
    this.state = state; this.replaced.push(dest); win.location.hash = dest;
  } };
  const storage = new Map();
  win.sessionStorage = { getItem: (key) => storage.get(key), removeItem: (key) => storage.delete(key), setItem: (key, value) => storage.set(key, value) };
  const chrome = D.fakeChrome();
  const find = (root, name, value) => D.all(root, (node) => node.getAttribute(name) === value);
  const cls = (root, name) => D.all(root, (node) => node.className.split(' ').includes(name));
  return { doc, win, chrome, assigned, find, cls, env: { doc, win, chrome } };
}

function press(node, key, extra = {}) { return node.fire('keydown', { key, stopPropagation() {}, ...extra }); }
function pending() { let resolve; const promise = new Promise((done) => { resolve = done; }); return { promise, resolve }; }
const tick = () => new Promise((resolve) => setImmediate(resolve));

test('description nodes exist only for approved text or a populated dynamic slot', () => {
  const { doc, cls } = fixture();
  const zoom = UI.createRow(doc, C.ROW_BY_ID['default-zoom'], { description: '임의 안내' });
  assert.equal(cls(zoom.el, 'ui-settings-row-desc').length, 0);
  assert.equal(zoom.el.getAttribute('data-testid'), C.ROW_BY_ID['default-zoom'].testId);
  const lang = UI.createRow(doc, C.ROW_BY_ID['preferred-languages']);
  assert.equal(cls(lang.el, 'ui-settings-row-desc').length, 0);
  lang.setError('변경 실패');
  lang.setDescription('<한국어>');
  assert.equal(cls(lang.el, 'ui-settings-row-desc')[0].textContent, '<한국어>');
  lang.setDescription(null);
  assert.equal(cls(lang.el, 'ui-settings-row-desc').length, 0);
  assert.equal(cls(lang.el, 'settings-row-error')[0].textContent, '변경 실패');
  lang.setError(null);
  assert.equal(cls(lang.el, 'settings-row-error').length, 0);
  const theme = UI.createRow(doc, C.ROW_BY_ID.theme);
  assert.equal(cls(theme.el, 'ui-settings-row-desc')[0].textContent, C.ROW_BY_ID.theme.description);
});

test('search focuses a history action and the zoom row without opening either', async () => {
  const { doc, win, chrome, env, cls } = fixture('/settings.html', '#browser-data');
  const rows = new Map();
  const opened = [];
  env.mountPage = ({ pageId }, context) => {
    const id = pageId === 'privacy' ? 'clear-browsing-data' : 'default-zoom';
    const entry = C.ROW_BY_ID[id];
    const control = doc.createElement(pageId === 'privacy' ? 'button' : 'select');
    control.addEventListener('click', () => opened.push(id));
    const row = UI.createRow(doc, entry, { control });
    rows.set(id, row.el);
    context.section(entry.sectionId).appendChild(row.el);
  };
  const view = UI.mount(doc.app, env);
  assert.deepEqual(win.history.replaced, ['#privacy/browsing-history']);
  for (const [query, id, description] of [
    ['인터넷 사용 기록 삭제', 'clear-browsing-data', ['이 프로필에서 삭제할 방문 기간을 선택합니다']],
    ['zoom', 'default-zoom', []],
  ]) {
    view.search.input.focus();
    view.search.input.value = query;
    await view.search.input.fire('input');
    await press(view.search.input, 'Enter');
    const row = rows.get(id);
    assert.equal(doc.activeElement, row);
    assert.equal(row.getAttribute('tabindex'), '-1');
    assert.equal(row.getAttribute('data-highlighted'), 'true');
    assert.deepEqual(cls(row, 'ui-settings-row-desc').map((node) => node.textContent), description);
    assert.ok(!D.tags(row).includes('DIALOG'));
    assert.deepEqual(opened, []);
    assert.deepEqual(chrome.log.created, []);
  }
  view.dispose();
});

test('preference rows hide unsupported controls and render managed or dictionary reasons as text', () => {
  const { doc, chrome, cls } = fixture();
  for (const id of ['preferred-languages', 'spellcheck', 'third-party-cookies', 'default-zoom', 'default-font-size']) {
    const entry = C.ROW_BY_ID[id];
    const control = doc.createElement('button');
    const render = (support) => UI.createRow(doc, entry, { chrome, support, control: (disabled) => {
      control.disabled = disabled;
      return control;
    } });
    const supported = render({ status: 'supported' });
    assert.ok(supported.el.contains(control));
    assert.equal(control.disabled, false);
    assert.equal(cls(supported.el, 'settings-row-reason').length, 0);

    const unsupported = UI.createRow(doc, entry, { support: { status: 'unsupported' },
      control: () => assert.fail('unsupported rows do not create an inline control') });
    assert.equal(unsupported.el.hidden, true);
    assert.equal(D.all(unsupported.el, (node) => node.tagName === 'BUTTON' || node.tagName === 'A').length, 0);
    assert.equal(cls(unsupported.el, 'settings-row-reason').length, 0);

    const restricted = [{ status: 'managed', reason: '<관리 정책>' }];
    if (id === 'spellcheck') restricted.push({ status: 'no-dictionary', reason: '<사용 가능한 사전 없음>' });
    for (const state of restricted) {
      const row = render(state);
      assert.ok(row.el.contains(control));
      assert.equal(control.disabled, true);
      assert.equal(cls(row.el, 'ui-settings-row-ctrl')[0].inert, true);
      const [reason] = cls(row.el, 'settings-row-reason');
      assert.equal(reason.textContent, state.reason);
      assert.equal(reason.children.length, 0);
      const descriptions = cls(row.el, 'ui-settings-row-desc').filter((node) => node !== reason);
      assert.deepEqual(descriptions.map((node) => node.textContent), entry.description ? [entry.description] : []);
      assert.equal(cls(row.el, 'settings-row-error').length, 0);
      assert.deepEqual(chrome.log.created, []);
    }
  }
});

test('search keeps input focus, wraps selection, ignores IME and handles Escape twice', async () => {
  const { doc, cls } = fixture();
  const chosen = [];
  const search = UI.createSearch(doc, { onChoose: (entry) => chosen.push(entry) });
  search.input.focus();
  search.input.value = '메모리';
  await search.input.fire('input');
  assert.equal(search.input.getAttribute('placeholder'), '설정 검색');
  assert.equal(search.list.getAttribute('role'), 'listbox');
  assert.equal(search.input.getAttribute('aria-expanded'), 'true');
  assert.equal(search.list.children[0].getAttribute('role'), 'option');
  const first = search.input.getAttribute('aria-activedescendant');
  assert.equal((await press(search.input, 'ArrowUp', { isComposing: true })).prevented, undefined);
  assert.equal((await press(search.input, 'Enter', { keyCode: 229 })).prevented, undefined);
  assert.equal((await press(search.input, 'Escape', { isComposing: true })).prevented, undefined);
  assert.equal(search.input.getAttribute('aria-activedescendant'), first);
  assert.deepEqual(chosen, []);
  await press(search.input, 'ArrowUp');
  assert.equal(search.input.getAttribute('aria-activedescendant'), search.list.children.at(-1).getAttribute('id'));
  await press(search.input, 'ArrowDown');
  assert.equal(search.input.getAttribute('aria-activedescendant'), first);
  assert.equal(doc.activeElement, search.input);
  await press(search.input, 'Enter');
  assert.equal(chosen.length, 1);
  assert.equal(search.input.getAttribute('aria-expanded'), 'false');
  search.input.value = 'no-such-setting';
  await search.input.fire('input');
  assert.equal(cls(search.el, 'settings-search-empty')[0].textContent, '설정을 찾을 수 없습니다');
  await search.el.fire('focusout', { relatedTarget: doc.body });
  assert.equal(search.input.getAttribute('aria-expanded'), 'false');
  await press(search.input, 'Escape');
  assert.equal(search.input.value, '');
  assert.equal(doc.activeElement, search.input);
  await press(search.input, 'Escape');
  assert.equal(doc.activeElement, null);
  search.dispose();
  assert.equal(search.input.listeners.keydown.length, 0);
});

test('mount runs one page at a time, cancels a late renderer and keeps history targets', async () => {
  const { doc, win, env, cls } = fixture('/settings.html', '#access');
  const renders = [];
  const disposed = [];
  const late = pending();
  let first;
  env.mountPage = (route, context) => {
    renders.push([route.pageId, route.tabId]);
    if (route.pageId === 'agents') {
      first = context;
      const section = context.section('access');
      section.appendChild(UI.createRow(doc, C.ROW_BY_ID['default-permission-mode']).el);
      context.own(() => disposed.push('access'));
      return late.promise;
    }
    context.own(() => disposed.push(route.pageId));
  };
  const view = UI.mount(doc.app, env);
  assert.deepEqual(renders, [['agents', undefined]]);
  assert.deepEqual(win.history.replaced, ['#agents/access']);
  assert.equal(cls(view.el, 'settings-content-section')[0].getAttribute('data-highlighted'), 'true');
  view.navigate('#plugins/skills');
  assert.equal(first.signal.aborted, true);
  assert.deepEqual(disposed, ['access']);
  assert.equal(first.section('access'), null);
  assert.equal(cls(view.el, 'settings-tabs')[0].children.length, 2);
  view.navigate('#mcp');
  assert.deepEqual(renders, [['agents', undefined], ['plugins', 'skills'], ['plugins', 'mcp']]);
  assert.deepEqual(win.history.pushed, ['#plugins/skills', '#plugins/mcp']);
  late.resolve(() => disposed.push('late-access'));
  await tick();
  assert.deepEqual(disposed, ['access', 'plugins', 'late-access']);
  win.location.hash = '#plugins/skills';
  for (const onPopState of win.listeners.popstate) onPopState();
  assert.deepEqual(renders.at(-1), ['plugins', 'skills']);
  view.dispose();
  view.dispose();
  assert.equal(doc.app.children.length, 0);
  assert.equal(win.listeners.popstate.length, 0);
  assert.equal(win.timers.length, 0);
});

test('topic bar and full directory stay in sync with navigation and close on Escape or outside focus', async () => {
  const { doc, win, env, cls, find } = fixture();
  const view = UI.mount(doc.app, env);
  const [toggle] = cls(view.el, 'settings-directory-toggle');
  const [rail] = cls(view.el, 'settings-rail');
  const [nav] = cls(rail, 'settings-rail-nav');
  const visible = () => cls(nav, 'settings-rail-group').filter(group => !group.hidden).map(group => group.getAttribute('data-group'));
  const topic = id => find(rail, 'data-topic', id)[0];
  assert.equal(rail.tagName, 'HEADER');
  assert.equal(toggle.getAttribute('aria-controls'), nav.getAttribute('id'));
  assert.deepEqual(visible(), ['browser']);
  assert.equal((await topic('chat').fire('click', { ctrlKey: true })).prevented, undefined);
  assert.deepEqual(visible(), ['browser']);
  await topic('chat').click();
  assert.equal(win.location.hash, '#models');
  assert.deepEqual(visible(), ['chat']);
  assert.equal(topic('chat').getAttribute('aria-current'), 'location');
  await toggle.click();
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.deepEqual(visible(), C.GROUPS.map(group => group.id));
  await doc.fire('keydown', { key: 'Escape', isComposing: true });
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  await doc.fire('keydown', { key: 'Escape', preventDefault() {} });
  assert.equal(doc.activeElement, toggle);
  assert.deepEqual(visible(), ['chat']);
  await toggle.click();
  await doc.fire('focusin', { target: view.search.input });
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  await toggle.click();
  await find(nav, 'data-page', 'memory-history')[0].click();
  assert.equal(win.location.hash, '#memory-history');
  assert.deepEqual(visible(), ['workspace']);
  assert.equal(cls(rail, 'settings-memory-tree')[0].inert, false);
  view.navigate('#site-permissions');
  assert.deepEqual(visible(), ['shield']);
  view.navigate('#devices-extensions');
  assert.deepEqual(visible(), ['tools']);
  view.dispose();
  for (const name of ['keydown', 'focusin', 'pointerdown']) assert.equal(doc.listeners[name].length, 0);
});

test('memory subtree and extensions action are independent of page mounting and protected navigation is top level', async () => {
  const { doc, win, chrome, env, assigned, cls } = fixture();
  const rendered = [];
  env.mountPage = (route) => { rendered.push(route.pageId); };
  env.mountLegacy = (route) => { rendered.push(route.id); };
  const view = UI.mount(doc.app, env);
  const tree = cls(view.el, 'settings-memory-tree')[0];
  const promoted = cls(view.el, 'settings-memory-promoted')[0];
  assert.equal(tree.inert, true);
  assert.equal(promoted.inert, false);
  assert.equal(tree.children[0].children.length, 4);
  view.navigate('#memory-history');
  assert.equal(tree.inert, false);
  assert.equal(promoted.inert, true);
  const extension = cls(view.el, 'settings-rail-extension')[0];
  await extension.fire('click', { isTrusted: false });
  assert.deepEqual(chrome.log.created, []);
  await extension.fire('click', { isTrusted: true });
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(assigned, []);
  assert.equal(win.location.hash, '#extensions');
  assert.equal(extension.getAttribute('aria-current'), 'page');
  view.navigate(C.search('OCR')[0]);
  assert.deepEqual(assigned, ['context-activity.html#settings-context']);
  assert.deepEqual(rendered, ['general', 'memory-history', 'extensions']);
  assert.equal(JSON.parse(win.sessionStorage.getItem('naru.settings.destination')).rowId, 'context-ocr');
  view.dispose();

  const nested = fixture('/vault.html', '#settings-passwords');
  nested.win.top = {};
  nested.env.mountPage = () => assert.fail('a protected surface cannot render in a subframe');
  const frame = UI.mount(nested.doc.app, nested.env);
  assert.deepEqual(nested.assigned, []);
  frame.dispose();
});

test('the extension rail entry leaves protected settings documents in the same tab', async () => {
  for (const [pathname, hash, pageId] of [
    ['/vault.html', '#settings-passwords', 'passwords'],
    ['/context-activity.html', '#settings-context', 'context-awareness'],
  ]) {
    const { doc, win, chrome, env, assigned, cls } = fixture(pathname, hash);
    const rendered = [];
    env.mountPage = (route) => { rendered.push(route.pageId); };
    const view = UI.mount(doc.app, env);
    try {
      const [extension] = cls(view.el, 'settings-rail-extension');
      assert.equal(D.text(extension), '확장 프로그램');
      await extension.fire('click', { isTrusted: false });
      assert.deepEqual(assigned, []);
      await extension.fire('click', { isTrusted: true });
      assert.deepEqual(assigned, ['settings.html#extensions']);
      assert.equal(win.location.hash, hash);
      assert.deepEqual(rendered, [pageId]);
      assert.deepEqual(chrome.log.created, []);
    } finally {
      view.dispose();
    }
  }
});

test('search opens a collapsed parent, highlights the row and clears the timer on navigation', async () => {
  const { doc, win, env, cls } = fixture();
  win.matchMedia = () => ({ matches: true });
  let row, disclosure;
  env.mountPage = ({ pageId }, context) => {
    if (pageId !== 'general') return;
    const section = context.section('preferences');
    disclosure = doc.createElement('details');
    row = UI.createRow(doc, C.ROW_BY_ID.screenshots).el;
    disclosure.appendChild(row);
    section.appendChild(disclosure);
  };
  const view = UI.mount(doc.app, env);
  assert.equal(cls(view.el, 'settings-jumps')[0].hidden, true);
  view.search.input.value = 'screenshot';
  await view.search.input.fire('input');
  await press(view.search.input, 'Enter');
  assert.equal(disclosure.open, true);
  assert.deepEqual(row.scrollOptions, { block: 'center', behavior: 'instant' });
  assert.equal(row.getAttribute('data-highlighted'), 'true');
  assert.equal(win.timers.length, 1);
  view.navigate('#privacy');
  assert.equal(row.getAttribute('data-highlighted'), null);
  assert.equal(win.timers.length, 0);
  view.dispose();
});

test('section jumps depend on the frame width and the count of mounted named sections', async () => {
  const { doc, win, env, cls } = fixture();
  let sections;
  env.mountPage = ({ pageId }, view) => {
    if (pageId === 'general') sections = [view.section('preferences'), view.section('browser-import')];
    else view.section('chat');
  };
  const view = UI.mount(doc.app, env);
  const frame = cls(view.el, 'settings-frame')[0];
  const jumps = cls(view.el, 'settings-jumps')[0];
  frame.clientWidth = 719;
  await win.fire('resize');
  assert.equal(jumps.hidden, true);
  frame.clientWidth = 720;
  await win.fire('resize');
  assert.equal(jumps.hidden, false);
  assert.equal(jumps.children[0].getAttribute('title'), '기본 설정');
  await jumps.children[1].click();
  assert.deepEqual(sections[1].scrollOptions, { block: 'start', behavior: 'smooth' });
  const [scroller] = cls(view.el, 'settings-scroller');
  Object.assign(scroller, { scrollTop: 100, clientHeight: 600, scrollHeight: 700 });
  sections[1].top = 500;
  await scroller.fire('scroll');
  assert.equal(jumps.children[1].getAttribute('aria-current'), 'location');
  scroller.scrollTop = 0;
  await scroller.fire('scroll');
  assert.equal(jumps.children[0].getAttribute('aria-current'), 'location');
  view.navigate('#agents');
  assert.equal(jumps.hidden, true);
  view.dispose();
});

test('switch commits once for click, keyboard and drag, and cancels a pointer without writing', async () => {
  const { doc } = fixture();
  const writes = [];
  const control = UI.createSwitch(doc, { label: '미니 팝업 사용', value: false,
    onChange: async (value) => { writes.push(value); return value; } });
  const { el } = control;
  const checked = () => el.getAttribute('aria-checked');
  const pointer = (name, x) => el.fire(name, { button: 0, pointerId: 4, clientX: x });
  assert.equal(el.getAttribute('role'), 'switch');
  await el.fire('click', { detail: 0 });
  assert.equal(checked(), 'true');
  await pointer('pointerdown', 30);
  await pointer('pointermove', 12);
  assert.equal(checked(), 'false');
  await pointer('pointercancel', 12);
  assert.equal(checked(), 'true');
  await el.fire('click', { detail: 1 });
  assert.deepEqual(writes, [true]);
  await pointer('pointerdown', 30);
  await pointer('pointermove', 12);
  await pointer('pointerup', 12);
  await el.fire('click', { detail: 1 });
  assert.equal(checked(), 'false');
  assert.deepEqual(writes, [true, false]);
  control.setDisabled(true);
  await el.fire('click', { detail: 0 });
  assert.equal(el.disabled, true);
  assert.deepEqual(writes, [true, false]);
  control.dispose();
});

test('failed switches restore the previous state and show errors only in the row', async () => {
  const { doc, cls } = fixture();
  let reject = true;
  const row = UI.createRow(doc, C.ROW_BY_ID['mini-popup-enabled']);
  const control = UI.createSwitch(doc, { label: '미니 팝업 사용', value: false, onError: row.setError,
    onChange: async (value) => { if (reject) throw new Error('단축키 충돌'); return value; } });
  await control.el.click();
  assert.equal(control.el.getAttribute('aria-checked'), 'false');
  assert.equal(cls(row.el, 'settings-row-error')[0].textContent, '단축키 충돌');
  reject = false;
  await control.el.click();
  assert.equal(control.el.getAttribute('aria-checked'), 'true');
  assert.equal(cls(row.el, 'settings-row-error').length, 0);
  assert.equal(cls(row.el, 'ui-settings-row-desc').length, 1);
  control.dispose();
});

test('dialog labels, traps focus, initially selects cancel for deletion and restores the trigger', async () => {
  const { doc } = fixture();
  const trigger = doc.createElement('button');
  const input = doc.createElement('input');
  const modal = UI.createModal(doc, { trigger, title: '보관된 대화', body: input, confirmLabel: '삭제', danger: true });
  doc.app.appendChild(trigger);
  doc.app.appendChild(modal.el);
  modal.open();
  assert.equal(modal.el.getAttribute('aria-labelledby'), modal.el.children[0].getAttribute('id'));
  assert.equal(doc.activeElement, modal.cancel);
  modal.confirm.focus();
  await press(modal.el, 'Tab');
  assert.equal(doc.activeElement, input);
  await press(modal.el, 'Tab', { shiftKey: true });
  assert.equal(doc.activeElement, modal.confirm);
  await press(modal.el, 'Escape');
  assert.equal(modal.el.hidden, true);
  assert.equal(doc.activeElement, trigger);
  modal.dispose();
  assert.equal(doc.app.children.length, 1);
});

test('FAQ can open both questions and copy status expires and releases its timer', async () => {
  const { doc, win, cls } = fixture();
  const first = UI.createFaq(doc, C.ROW_BY_ID['cli-faq'].label, C.FAQ_ANSWERS['cli-faq']);
  const second = UI.createFaq(doc, C.ROW_BY_ID['cli-mcp-faq'].label, C.FAQ_ANSWERS['cli-mcp-faq']);
  first.el.open = second.el.open = true;
  assert.equal(first.el.tagName, 'DETAILS');
  assert.equal(first.el.open && second.el.open, true);
  assert.equal(first.summary.getAttribute('name'), null);
  const copied = [];
  const copy = UI.createCopy(doc, { win, text: 'naru-cli --help', writeText: async (value) => { copied.push(value); } });
  await copy.trigger.click();
  assert.deepEqual(copied, ['naru-cli --help']);
  assert.equal(cls(copy.el, 'settings-copy-feedback')[0].textContent, '복사했습니다');
  win.runTimers();
  assert.equal(cls(copy.el, 'settings-copy-feedback')[0].textContent, '');
  await copy.trigger.click();
  assert.equal(win.timers.length, 1);
  copy.dispose();
  assert.equal(win.timers.length, 0);
});

test('select and segment report a choice and render only the value supplied by the owner', async () => {
  const { doc, find } = fixture();
  const choices = [{ id: 'system', label: '시스템' }, { id: 'dark', label: '어둡게' }];
  const changes = [];
  const opts = { label: '테마', value: 'system', choices, onChange: (id) => changes.push(id) };
  const select = UI.createSelect(doc, opts);
  await select.trigger.click();
  await press(doc.activeElement, 'End');
  await press(doc.activeElement, 'Enter');
  assert.equal(doc.activeElement, select.trigger);
  assert.equal(select.trigger.getAttribute('aria-label'), '테마, 시스템');
  select.setValue('dark');
  assert.equal(select.trigger.getAttribute('aria-label'), '테마, 어둡게');
  const segment = UI.createSegment(doc, opts);
  const radios = find(segment.el, 'role', 'radio');
  await press(radios[0], 'ArrowRight');
  assert.equal(doc.activeElement, radios[1]);
  assert.deepEqual(changes, ['dark', 'dark']);
  assert.equal(radios[0].getAttribute('aria-checked'), 'true');
  segment.setValue('dark');
  assert.equal(radios[1].getAttribute('tabindex'), '0');
  assert.equal(radios[1].getAttribute('aria-checked'), 'true');
  select.dispose();
  segment.dispose();
  assert.equal(doc.listeners.pointerdown.length, 0);
});

test('shortcut capture passes code and resumes acceleration on record, visibility, failure and disposal', async () => {
  const { doc, win } = fixture();
  const requests = [];
  let fail = false;
  const capture = UI.createShortcutCapture(doc, { win, label: '키보드 단축키', value: null,
    setRecording: async (enabled) => { requests.push(enabled); },
    setBinding: async (chord) => { requests.push(chord); if (fail) throw new Error('예약 키'); return chord; },
    onError: (error) => { if (error) requests.push(error.message); },
  });
  await capture.el.fire('focus');
  await press(capture.el, 'ㅎ', { code: 'KeyG', ctrlKey: true });
  assert.deepEqual(requests, [true, { code: 'KeyG', ctrl: true, alt: false, shift: false }, false]);
  assert.equal(capture.el.textContent, 'Ctrl + G');
  await capture.el.fire('focus');
  doc.hidden = true;
  await doc.fire('visibilitychange');
  assert.equal(requests.at(-1), false);
  doc.hidden = false;
  fail = true;
  await capture.el.fire('focus');
  await press(capture.el, 'F1', { code: 'F1' });
  assert.deepEqual(requests.slice(-2), ['예약 키', false]);
  assert.equal(capture.el.textContent, 'Ctrl + G');
  await capture.el.fire('focus');
  capture.dispose();
  await tick();
  assert.equal(requests.at(-1), false);
  assert.equal(win.listeners.blur.length, 0);
});

test('a recording stop must settle before the next field suspends accelerators', async () => {
  const { doc, win } = fixture();
  const requests = [];
  const previousStop = pending();
  const create = (field) => UI.createShortcutCapture(doc, { win, label: field, value: null,
    setRecording: (enabled) => {
      requests.push([field, enabled]);
      if (field === 'a' && !enabled) return previousStop.promise;
    }, setBinding: (value) => value,
  });
  const first = create('a');
  const next = create('b');
  await first.el.fire('focus');
  const blur = first.el.fire('blur');
  const focus = next.el.fire('focus');
  await tick();
  assert.deepEqual(requests, [['a', true], ['a', false]]);
  previousStop.resolve();
  await Promise.all([blur, focus]);
  assert.deepEqual(requests.at(-1), ['b', true]);
  first.dispose();
  next.dispose();
  await tick();
  assert.deepEqual(requests.at(-1), ['b', false]);
});

test('settings code has no HTML sinks, inline styles, network or protected API access', () => {
  for (const file of ['settings-catalog.js', 'settings-ui.js']) {
    const code = fs.readFileSync(path.join(__dirname, '../../cef-host/extension', file), 'utf8');
    assert.doesNotMatch(code, /\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write|eval|fetch|XMLHttpRequest|naruApi)\b/);
    assert.doesNotMatch(code, /\.style\b|\bstyle\s*[:=]|<iframe|postMessage/);
  }
});
