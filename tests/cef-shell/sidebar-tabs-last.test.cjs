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

async function mount(all) {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  ctrl.start();
  const chrome = D.fakeChrome();
  const state = { all, updates: [], current: { id: 4, windowId: 1 } };
  Object.assign(chrome.tabs, {
    getCurrent: async () => ({ ...state.current }),
    query: async (args) => state.all.filter((tab) => tab.windowId === args.windowId).map((tab) => ({ ...tab })),
    get: async (id) => ({ ...state.all.find((tab) => tab.id === id) }),
    update: async (id, options) => { state.updates.push([id, options]); },
  });
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced']) chrome.tabs[name] = event();
  const frame = F.createFrame(doc, ctrl, { win: D.fakeWin(), chrome });
  doc.app.appendChild(frame.el);
  V.bind(ctrl, [frame]);
  api.push(D.sampleAi());
  await settled();
  return { state, button: D.one(doc.app, 'browser-tab-last'), status: D.one(doc.app, 'browser-tab-status'), chrome };
}

test('pickRecent takes the newest other normal tab and breaks ties by index then id', () => {
  const list = [
    { id: 1, index: 0, active: true, lastAccessed: 900 },
    { id: 2, index: 1, lastAccessed: 100 },
    { id: 3, index: 2, lastAccessed: 500, incognito: true },
    { id: 4, index: 3, lastAccessed: 300 },
    { id: 5, index: 2, lastAccessed: 300 },
    { id: 9, index: 4, lastAccessed: 800 },
  ];
  assert.equal(S.pickRecent(list, 9).tab.id, 5);
  assert.equal(S.pickRecent(list, 9, new Set([5])).tab.id, 4);
  assert.deepEqual(S.pickRecent([{ id: 1, active: true }], 1), { tab: null, reason: 'none' });
  assert.equal(S.pickRecent([{ id: 1, active: true }, { id: 2 }], null).reason, 'unavailable');
});

test('the button re-queries, skips the conversation tab, and a double click switches once', async () => {
  const m = await mount([
    { id: 4, windowId: 1, index: 0, active: true, title: '나루 대화', lastAccessed: 999 },
    { id: 5, windowId: 1, index: 1, title: 'A', lastAccessed: 100 },
    { id: 6, windowId: 1, index: 2, title: 'B', lastAccessed: 200 },
    { id: 7, windowId: 2, index: 0, title: '다른 창', lastAccessed: 900 },
  ]);
  assert.equal(m.button.disabled, false);
  m.state.all.find((tab) => tab.id === 5).lastAccessed = 300; // changed since the list was drawn
  m.button.click();
  m.button.click();
  await settled();
  assert.deepEqual(m.state.updates, [[5, { active: true }]]);
  assert.match(m.status.textContent, /직전 탭으로 전환했습니다/);
});

test('missing lastAccessed disables the button; a changed window or vanished tab is a quiet no-op', async () => {
  const none = await mount([{ id: 4, windowId: 1, index: 0, active: true }, { id: 5, windowId: 1, index: 1 }]);
  assert.equal(none.button.disabled, true);
  assert.match(none.button.getAttribute('title'), /알 수 없음/);

  const moved = await mount([{ id: 4, windowId: 1, index: 0, active: true }, { id: 5, windowId: 1, index: 1, lastAccessed: 5 }]);
  moved.state.current = { id: 4, windowId: 3 };
  moved.button.click();
  await settled();
  assert.deepEqual(moved.state.updates, []);

  const gone = await mount([{ id: 4, windowId: 1, index: 0, active: true }, { id: 5, windowId: 1, index: 1, lastAccessed: 5 }]);
  gone.state.all = gone.state.all.filter((tab) => tab.id !== 5);
  gone.button.click();
  await settled();
  assert.deepEqual(gone.state.updates, []);
  assert.match(gone.status.textContent, /전환할 직전 탭이 없습니다/);
});
