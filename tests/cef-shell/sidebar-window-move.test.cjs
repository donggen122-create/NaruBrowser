'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');
const F = require('../../cef-host/extension/shell-frame.js');

const settled = () => new Promise((resolve) => setImmediate(resolve));
const event = () => {
  const listeners = new Set();
  return { addListener(fn) { listeners.add(fn); }, removeListener(fn) { listeners.delete(fn); }, emit(...a) { for (const fn of listeners) fn(...a); } };
};

function mount({ windowsApi = true } = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  ctrl.start();
  const chrome = D.fakeChrome();
  const t = (id, extra) => ({ id, windowId: 1, index: id, title: '탭' + id, url: 'https://example.test/' + id, ...extra });
  const all = [t(4, { active: true, url: 'https://naru.test/chat' }), t(7), t(8), t(12, { incognito: true })];
  const calls = { getAll: 0, get: [], move: [], create: [] };
  const wins = [
    { id: 1, type: 'normal', incognito: false, tabs: [] },
    { id: 2, type: 'normal', incognito: false, tabs: [{ id: 30, active: true, title: '두번째 창 탭' }, { id: 31 }] },
    { id: 3, type: 'normal', incognito: true, tabs: [{ id: 40 }] },
    { id: 4, type: 'popup', incognito: false, tabs: [{ id: 50 }] },
  ];
  const state = { failMove: false, destPatch: null, queryOverride: null };
  Object.assign(chrome.tabs, {
    getCurrent: async () => ({ ...all[0] }),
    query: async (args) => state.queryOverride || all.filter((x) => x.windowId === args.windowId).map((x) => ({ ...x })),
    get: async (id) => ({ ...all.find((x) => x.id === id) }),
    update: async () => {},
    move: async (id, props) => { calls.move.push([id, props]); if (state.failMove) throw new Error('nope'); return { id, windowId: props.windowId }; },
  });
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced']) chrome.tabs[name] = event();
  if (windowsApi) {
    Object.assign(chrome.windows, {
      getAll: async () => { calls.getAll += 1; return wins.map((w) => ({ ...w })); },
      get: async (id) => { calls.get.push(id); const w = wins.find((x) => x.id === id); return w && { ...w, ...(state.destPatch && state.destPatch[id]) }; },
      create: async (props) => { calls.create.push(props); return { id: 9 }; },
    });
  } else delete chrome.windows;
  const win = D.fakeWin();
  const frame = F.createFrame(doc, ctrl, { win, chrome });
  doc.app.appendChild(frame.el);
  V.bind(ctrl, [frame]);
  api.push(D.sampleAi());
  const row = (id) => {
    const li = D.one(doc.app, 'browser-tab-list').children.find((r) => Number(r.getAttribute('data-tab-id')) === id);
    return {
      toggle: D.one(li, 'browser-tab-actions'),
      open: D.one(li, 'browser-tab-move-window'),
      select: D.one(li, 'browser-tab-window-select'),
      go: D.one(li, 'browser-tab-window-go'),
      state: D.one(li, 'browser-tab-window-state'),
    };
  };
  const status = () => D.one(doc.app, 'browser-tab-status').textContent;
  return { doc, chrome, calls, state, all, wins, row, status };
}

test('destinations are not read until the user opens the window panel', async () => {
  const m = mount();
  await settled();
  assert.equal(m.calls.getAll, 0);
  await m.row(7).toggle.click();
  assert.equal(m.calls.getAll, 0);
  await m.row(7).open.click();
  await settled();
  assert.equal(m.calls.getAll, 1);
});

test('only other ordinary non-private windows are offered, plus a new window', async () => {
  const m = mount();
  await settled();
  await m.row(7).open.click();
  await settled();
  const sel = m.row(7).select;
  assert.equal(sel.hidden, false);
  const labels = sel.children.map((o) => o.textContent);
  assert.equal(labels.length, 3); // 창 선택, 새 창, window 2
  assert.match(labels[2], /창 2: 두번째 창 탭 \(탭 2개\)/);
  assert.ok(!labels.some((l) => /창 3|창 4|창 1:/.test(l)));
});

test('move to an existing window uses tabs.move with the exact tab id after rechecks', async () => {
  const m = mount();
  await settled();
  await m.row(7).open.click();
  await settled();
  m.row(7).select.value = '2';
  await m.row(7).go.click();
  await settled();
  assert.deepEqual(m.calls.move, [[7, { windowId: 2, index: -1 }]]);
  assert.ok(m.calls.get.includes(2));
  assert.match(m.status(), /선택한 창으로 옮겼습니다/);
});

test('move to a new window uses windows.create with tabId only', async () => {
  const m = mount();
  await settled();
  await m.row(8).open.click();
  await settled();
  m.row(8).select.value = 'new';
  await m.row(8).go.click();
  await settled();
  assert.deepEqual(m.calls.create, [{ tabId: 8 }]);
  assert.deepEqual(m.calls.move, []);
  assert.match(m.status(), /새 창으로 옮겼습니다/);
});

test('a destination that became private, non-normal or gone is refused', async () => {
  for (const patch of [{ 2: { incognito: true } }, { 2: { type: 'popup' } }]) {
    const m = mount();
    await settled();
    await m.row(7).open.click();
    await settled();
    m.state.destPatch = patch;
    m.row(7).select.value = '2';
    await m.row(7).go.click();
    await settled();
    assert.deepEqual(m.calls.move, [], JSON.stringify(patch));
    assert.match(m.status(), /탭을 다른 창으로 옮기지 못했습니다/);
  }
  const m = mount();
  await settled();
  await m.row(7).open.click();
  await settled();
  m.wins.splice(1, 1); // window 2 closed meanwhile
  m.row(7).select.value = '2';
  await m.row(7).go.click();
  await settled();
  assert.deepEqual(m.calls.move, []);
  assert.match(m.status(), /옮기지 못했습니다/);
});

test('private tabs are blocked and the current page can move', async () => {
  const m = mount();
  await settled();
  assert.equal(m.row(12).open.disabled, true);
  assert.match(m.row(12).open.getAttribute('title'), /시크릿 탭/);
  assert.equal(m.row(4).open.disabled, false);
  assert.equal(m.row(7).open.disabled, false);
});

test('source window recheck: a tab no longer in the window is refused', async () => {
  const m = mount();
  await settled();
  await m.row(7).open.click();
  await settled();
  m.row(7).select.value = '2';
  m.state.queryOverride = [{ id: 4, windowId: 1, index: 0 }]; // tab 7 not a member any more
  await m.row(7).go.click();
  await settled();
  assert.deepEqual(m.calls.move, []);
  assert.match(m.status(), /옮기지 못했습니다/);
});

test('a failing native move reports an error and the page stays usable', async () => {
  const m = mount();
  await settled();
  await m.row(7).open.click();
  await settled();
  m.state.failMove = true;
  m.row(7).select.value = '2';
  await m.row(7).go.click();
  await settled();
  assert.equal(m.calls.move.length, 1);
  assert.match(m.status(), /탭을 다른 창으로 옮기지 못했습니다/);
});

test('go without a selection asks for a window and calls nothing', async () => {
  const m = mount();
  await settled();
  await m.row(7).open.click();
  await settled();
  await m.row(7).go.click();
  await settled();
  assert.match(m.status(), /이동할 창을 선택해 주세요/);
  assert.deepEqual(m.calls.move, []);
  assert.deepEqual(m.calls.create, []);
});

test('no window API: the control stays hidden', async () => {
  const m = mount({ windowsApi: false });
  await settled();
  assert.equal(m.row(7).open.hidden, true);
});
