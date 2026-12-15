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

function mount({ discardApi = true } = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  ctrl.start();
  const chrome = D.fakeChrome();
  const t = (id, extra) => ({ id, windowId: 1, index: id, title: '탭' + id, url: 'https://example.test/' + id, ...extra });
  const all = [
    t(4, { active: true, url: 'https://naru.test/chat' }),
    t(7), // ordinary
    t(10, { pinned: true }), t(11, { audible: true }), t(12, { incognito: true }),
    t(13, { autoDiscardable: false }), t(14, { discarded: true }), t(15, { url: 'chrome://settings' }),
    t(16, { active: true }),
  ];
  const calls = { get: [], discard: [], query: 0 };
  const fresh = new Map(); // per-id overrides returned by tabs.get
  Object.assign(chrome.tabs, {
    getCurrent: async () => ({ ...all[0] }),
    query: async (args) => { calls.query += 1; return all.filter((x) => x.windowId === args.windowId).map((x) => ({ ...x })); },
    get: async (id) => { calls.get.push(id); return { ...all.find((x) => x.id === id), ...(fresh.get(id) || {}) }; },
    update: async () => {},
  });
  if (discardApi) chrome.tabs.discard = async (id) => { calls.discard.push(id); if (calls.fail) throw new Error('nope'); };
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced']) chrome.tabs[name] = event();
  const win = D.fakeWin();
  const frame = F.createFrame(doc, ctrl, { win, chrome });
  doc.app.appendChild(frame.el);
  V.bind(ctrl, [frame]);
  api.push(D.sampleAi());
  const row = (id) => {
    const li = D.one(doc.app, 'browser-tab-list').children.find((r) => Number(r.getAttribute('data-tab-id')) === id);
    return { toggle: D.one(li, 'browser-tab-actions'), btn: D.one(li, 'browser-tab-discard'), state: D.one(li, 'browser-tab-discard-state') };
  };
  return { doc, chrome, calls, fresh, all, row };
}

test('only an inactive ordinary http(s) tab can be paused; others are disabled with a reason', async () => {
  const m = mount();
  await settled();
  assert.equal(m.row(7).btn.disabled, false);
  assert.match(m.row(7).btn.getAttribute('title'), /다시 불러오며 페이지에 입력한 내용은 사라질 수 있음/);
  const reasons = { 4: '현재 보고 있는 탭', 10: '고정된 탭', 11: '소리가 나는 탭', 12: '시크릿 탭', 13: '일시중지할 수 없는 탭', 14: '이미 일시중지됨', 15: '웹 페이지가 아닌 탭', 16: '활성 탭' };
  for (const [id, why] of Object.entries(reasons)) {
    const r = m.row(Number(id));
    assert.equal(r.btn.disabled, true, 'tab ' + id);
    assert.match(r.btn.getAttribute('title'), new RegExp(why), 'tab ' + id);
  }
  assert.deepEqual(m.calls.discard, []);
  assert.deepEqual(m.calls.get, []); // no per-tab native reads while listing
});

test('discarded status comes from the tab list and is shown in the menu', async () => {
  const m = mount();
  await settled();
  assert.equal(m.row(14).state.hidden, false);
  assert.match(m.row(14).state.textContent, /일시중지됨/);
  assert.equal(m.row(7).state.hidden, true);
  m.all.find((x) => x.id === 7).discarded = true;
  m.chrome.tabs.onUpdated.emit(7, { discarded: true }, {});
  await settled();
  assert.equal(m.row(7).state.hidden, false);
  assert.equal(m.row(7).btn.disabled, true);
});

test('click rechecks fresh state and discards the exact tab id', async () => {
  const m = mount();
  await settled();
  await m.row(7).btn.click();
  await settled();
  assert.deepEqual(m.calls.discard, [7]);
  assert.ok(m.calls.get.includes(7));
});

test('a tab that became active/audible/pinned since the list was drawn is not discarded', async () => {
  for (const patch of [{ active: true }, { audible: true }, { pinned: true }, { discarded: true }, { autoDiscardable: false }, { incognito: true }, { url: 'chrome://x' }]) {
    const m = mount();
    await settled();
    m.fresh.set(7, patch);
    await m.row(7).btn.click();
    await settled();
    assert.deepEqual(m.calls.discard, [], JSON.stringify(patch));
    assert.match(D.one(m.doc.app, 'browser-tab-status').textContent, /탭을 일시중지하지 못했습니다/);
  }
});

test('a failing discard reports an error and never retries another tab', async () => {
  const m = mount();
  await settled();
  m.calls.fail = true;
  await m.row(7).btn.click();
  await settled();
  assert.deepEqual(m.calls.discard, [7]);
});

test('no discard API: the control stays hidden', async () => {
  const m = mount({ discardApi: false });
  await settled();
  assert.equal(m.row(7).btn.hidden, true);
});
