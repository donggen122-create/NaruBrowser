'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');
const F = require('../../cef-host/extension/shell-frame.js');
const S = require('../../cef-host/extension/sidebar-tabs.js');

const settled = () => new Promise((resolve) => setImmediate(resolve));
const event = () => {
  const listeners = new Set();
  return { listeners, addListener(fn) { listeners.add(fn); }, removeListener(fn) { listeners.delete(fn); }, emit(...a) { for (const fn of listeners) fn(...a); } };
};

function mount({ zoomApi = true, zoomChange = true } = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  ctrl.start();
  const chrome = D.fakeChrome();
  const chat = { id: 4, windowId: 1, index: 0, title: '나루 대화', active: true, url: 'https://naru.test/chat' };
  const page = { id: 7, windowId: 1, index: 1, title: '참고 자료', url: 'https://example.test/a' };
  const other = { id: 8, windowId: 1, index: 2, title: '설정', url: 'chrome://settings' };
  const grouped = { id: 9, windowId: 1, index: 3, title: '그룹 탭', url: 'https://example.test/g', groupId: 50 };
  const all = [chat, page, other, grouped];
  const z = { factors: { 4: 1, 7: 1, 8: null, 9: 1.25 }, get: [], set: [], failSet: false, hold: null };
  Object.assign(chrome.tabs, {
    getCurrent: async () => ({ ...chat }),
    query: async (args) => all.filter((t) => t.windowId === args.windowId).map((t) => ({ ...t })),
    get: async (id) => ({ ...all.find((t) => t.id === id) }),
    update: async () => {},
  });
  if (zoomApi) {
    chrome.tabs.getZoom = async (id) => {
      z.get.push(id);
      if (z.hold) await z.hold;
      const f = z.factors[id];
      if (f === null) throw new Error('Cannot access chrome:// pages');
      return f;
    };
    chrome.tabs.setZoom = async (id, factor) => {
      z.set.push([id, factor]);
      if (z.failSet) throw new Error('nope');
      z.factors[id] = factor === 0 ? 1.1 : factor; // The site default here is 110%.
    };
    if (zoomChange) chrome.tabs.onZoomChange = event();
  }
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced']) chrome.tabs[name] = event();
  chrome.tabGroups = {
    query: async () => [{ id: 50, windowId: 1, title: '연구', collapsed: false }],
    get: async () => ({ id: 50, windowId: 1, title: '연구' }),
    update: async () => {},
  };
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onMoved']) chrome.tabGroups[name] = event();
  chrome.tabs.group = async () => 50;
  chrome.tabs.ungroup = async () => {};
  const win = D.fakeWin();
  const frame = F.createFrame(doc, ctrl, { win, chrome });
  doc.app.appendChild(frame.el);
  V.bind(ctrl, [frame]);
  api.push(D.sampleAi());
  const rows = () => D.one(doc.app, 'browser-tab-list').children.map((row) => ({
    id: Number(row.getAttribute('data-tab-id')),
    toggle: D.one(row, 'browser-tab-actions'),
    menu: D.one(row, 'browser-tab-action-menu'),
    value: D.one(row, 'browser-tab-zoom-value'),
    out: D.one(row, 'browser-tab-zoom-out'),
    in: D.one(row, 'browser-tab-zoom-in'),
    reset: D.one(row, 'browser-tab-zoom-reset'),
    collapse: D.one(row, 'browser-tab-group-collapse'),
  }));
  const row = (id) => rows().find((r) => r.id === id);
  return { doc, chrome, z, rows, row, all, page, frame, win };
}

test('nextZoomLevel steps through Chromium presets inside 25%-500%', () => {
  assert.deepEqual(S.ZOOM_LEVELS, [25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500]);
  assert.equal(S.nextZoomLevel(1, 1), 110);
  assert.equal(S.nextZoomLevel(1, -1), 90);
  assert.equal(S.nextZoomLevel(1.2, 1), 125); // off-preset native value
  assert.equal(S.nextZoomLevel(1.2, -1), 110);
  assert.equal(S.nextZoomLevel(5, 1), null);
  assert.equal(S.nextZoomLevel(0.25, -1), null);
  assert.equal(S.nextZoomLevel(0.1, 1), 25);
  assert.equal(S.nextZoomLevel(0, 1), null);
  assert.equal(S.nextZoomLevel(NaN, -1), null);
});

test('zoom is read only when a tab menu opens, not on list refresh', async () => {
  const m = mount();
  await settled();
  assert.deepEqual(m.z.get, []);
  const r = m.row(7);
  assert.equal(r.value.hidden, false);
  await r.toggle.click();
  await settled();
  assert.deepEqual(m.z.get, [7]);
  assert.equal(r.value.textContent, '확대/축소: 100%');
  assert.equal(r.value.getAttribute('role'), 'status');
  assert.equal(r.value.getAttribute('aria-label'), '확대/축소: 100% - 참고 자료');
  assert.equal(r.in.getAttribute('aria-label'), '탭 확대: 참고 자료');
  assert.equal(r.out.getAttribute('aria-label'), '탭 축소: 참고 자료');
  assert.equal(r.reset.getAttribute('aria-label'), '탭 확대/축소를 사이트 기본값으로: 참고 자료');
  // A list refresh does not query zoom again.
  m.chrome.tabs.onUpdated.emit(7, { title: 'x' }, m.page);
  await settled();
  assert.deepEqual(m.z.get, [7]);
  // Closing and reopening reads again.
  await r.toggle.click();
  await r.toggle.click();
  await settled();
  assert.deepEqual(m.z.get, [7, 7]);
});

test('zoom in/out/reset call setZoom with native factors then show the real value', async () => {
  const m = mount();
  await settled();
  const r = m.row(7);
  await r.toggle.click();
  await settled();
  await r.in.click();
  await settled();
  assert.deepEqual(m.z.set, [[7, 1.1]]);
  assert.equal(r.value.textContent, '확대/축소: 110%');
  await r.in.click();
  await settled();
  assert.deepEqual(m.z.set.at(-1), [7, 1.25]);
  await r.out.click();
  await settled();
  assert.deepEqual(m.z.set.at(-1), [7, 1.1]);
  await r.reset.click();
  await settled();
  assert.deepEqual(m.z.set.at(-1), [7, 0]);
  assert.equal(r.value.textContent, '확대/축소: 110%'); // actual site default, not an assumed 100%
  assert.equal(m.z.get.at(-1), 7);
});

test('limits disable the matching button and move focus to the actions toggle', async () => {
  const m = mount();
  await settled();
  m.z.factors[7] = 5;
  const r = m.row(7);
  await r.toggle.click();
  await settled();
  assert.equal(r.value.textContent, '확대/축소: 500%');
  assert.equal(r.in.disabled, true);
  assert.equal(r.out.disabled, false);
  m.z.factors[7] = 4;
  await r.toggle.click();
  await r.toggle.click();
  await settled();
  r.in.focus();
  await r.in.click();
  await settled();
  assert.equal(r.in.disabled, true);
  assert.equal(m.doc.activeElement, r.toggle);
  m.z.factors[7] = 0.25;
  await r.toggle.click();
  await r.toggle.click();
  await settled();
  assert.equal(r.out.disabled, true);
  const sets = m.z.set.length;
  await r.out.click();
  assert.equal(m.z.set.length, sets);
});

test('restricted pages and failures stay local with no fabricated percentage', async () => {
  const m = mount();
  await settled();
  const r = m.row(8);
  await r.toggle.click();
  await settled();
  assert.equal(r.value.textContent, '확대/축소: 이 탭에서는 사용할 수 없음');
  assert.doesNotMatch(r.value.textContent, /%/);
  assert.equal(r.in.disabled && r.out.disabled && r.reset.disabled, true);
  assert.equal(D.one(m.doc.app, 'browser-tab-status').hidden, true);
  // Loading shows no percentage either.
  let release;
  m.z.hold = new Promise((resolve) => { release = resolve; });
  const p = m.row(7);
  await p.toggle.click();
  await settled();
  assert.equal(p.value.textContent, '확대/축소: 확인 중');
  assert.equal(p.in.disabled, true);
  release();
  m.z.hold = null;
  await settled();
  assert.equal(p.value.textContent, '확대/축소: 100%');
  // A failed change is reported locally and the real value re-read.
  m.z.failSet = true;
  await p.in.click();
  await settled();
  assert.equal(p.value.textContent, '확대/축소: 100% (변경하지 못했습니다)');
  assert.equal(D.one(m.doc.app, 'browser-tab-status').hidden, true);
});

test('external zoom changes refresh only the open menu; closed ones re-read on open', async () => {
  const m = mount();
  await settled();
  const r = m.row(7);
  await r.toggle.click();
  await settled();
  m.z.factors[7] = 1.5;
  m.chrome.tabs.onZoomChange.emit({ tabId: 7, newZoomFactor: 1.5 });
  await settled();
  assert.equal(r.value.textContent, '확대/축소: 150%');
  assert.deepEqual(m.z.get, [7, 7]);
  m.chrome.tabs.onZoomChange.emit({ tabId: 999, newZoomFactor: 2 });
  m.chrome.tabs.onZoomChange.emit({ tabId: 9, newZoomFactor: 2 }); // closed menu: no query
  await settled();
  assert.deepEqual(m.z.get, [7, 7]);
  await m.row(9).toggle.click();
  await settled();
  assert.equal(m.row(9).value.textContent, '확대/축소: 125%');
});

test('late reads are dropped after close, tab removal, or stop; listeners detach', async () => {
  const m = mount();
  await settled();
  assert.equal(m.chrome.tabs.onZoomChange.listeners.size, 1);
  let release;
  m.z.hold = new Promise((resolve) => { release = resolve; });
  const r = m.row(7);
  await r.toggle.click(); // open, read pending
  await r.toggle.click(); // close
  m.z.factors[7] = 3;
  release();
  m.z.hold = null;
  await settled();
  assert.equal(r.value.textContent, '확대/축소: 확인 중'); // the late 300% was not painted
  // Removed tab: late read must not throw or repaint a stale entry.
  m.z.hold = new Promise((resolve) => { release = resolve; });
  await r.toggle.click();
  m.all.splice(m.all.indexOf(m.page), 1);
  m.chrome.tabs.onRemoved.emit(7, { windowId: 1 });
  await settled();
  release();
  m.z.hold = null;
  await settled();
  assert.equal(m.rows().some((x) => x.id === 7), false);
  // Stop detaches and ignores the pending read.
  m.z.hold = new Promise((resolve) => { release = resolve; });
  const o = m.row(9);
  await o.toggle.click();
  for (const fn of m.win.listeners.pagehide || []) fn();
  release();
  await settled();
  assert.equal(m.chrome.tabs.onZoomChange.listeners.size, 0);
});

test('group controls and other menu actions are untouched; without zoom APIs the controls stay hidden', async () => {
  const m = mount();
  await settled();
  const g = m.row(9);
  assert.equal(g.collapse.hidden, false);
  assert.equal(g.menu.children.length > 4, true);
  const none = mount({ zoomApi: false });
  await settled();
  const r = none.row(7);
  for (const c of [r.value, r.out, r.in, r.reset]) assert.equal(c.hidden, true);
  assert.equal(r.collapse.hidden, false);
  assert.equal(none.z.get.length, 0);
});

test('zoom works in tabs without onZoomChange and when the zoom event is missing', async () => {
  const m = mount({ zoomChange: false });
  await settled();
  const r = m.row(7);
  await r.toggle.click();
  await settled();
  assert.equal(r.value.textContent, '확대/축소: 100%');
});
