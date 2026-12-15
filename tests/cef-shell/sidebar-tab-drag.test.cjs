'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const S = require('../../cef-host/extension/sidebar-tabs.js');

const settled = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const event = () => {
  const listeners = new Set();
  return { addListener: (fn) => listeners.add(fn), removeListener: (fn) => listeners.delete(fn), emit: (...args) => { for (const fn of listeners) fn(...args); } };
};

// tabs: [id, pinned, groupId]; the list is laid out in this order.
function mount({ spec, panel = false, canMove = true, groupTitles = { 50: '연구' } } = {}) {
  const doc = D.makeDoc();
  const all = spec.map(([id, pinned, groupId], index) => ({ id, windowId: 1, index, title: 'T' + id, url: 'https://example.test/' + id, pinned, groupId: groupId ?? -1, active: index === 0 }));
  const commands = [];
  const tabs = {
    query: async () => all.map((tab) => ({ ...tab })),
    get: async (id) => ({ ...all.find((tab) => tab.id === id) }),
    update: async () => {},
    getCurrent: async () => ({ id: 1000, windowId: 1 }),
  };
  if (canMove) {
    tabs.move = async (id, options) => {
      commands.push(['move', id, options]);
      const list = [...all].sort((a, b) => a.index - b.index);
      const target = list.find((tab) => tab.id === id);
      list.splice(list.indexOf(target), 1);
      list.splice(options.index, 0, target);
      list.forEach((tab, index) => { tab.index = index; });
    };
  }
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced']) tabs[name] = event();
  const groups = Object.entries(groupTitles).map(([id, title]) => ({ id: Number(id), windowId: 1, title }));
  const tabGroups = { query: async () => groups.map((g) => ({ ...g })), get: async (id) => ({ ...groups.find((g) => g.id === id) }), update: async () => {} };
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onMoved']) tabGroups[name] = event();
  tabs.group = async () => 1;
  const opts = {
    panel,
    windows: panel ? { getCurrent: async () => ({ id: 1 }) } : undefined,
    tabGroups,
    iconButton: (name, label, role) => { const b = doc.createElement('button'); b.setAttribute('data-role', role); b.setAttribute('aria-label', label); return b; },
    listRow: (icon, label, role) => { const el = doc.createElement('button'); el.setAttribute('data-role', role); const text = doc.createElement('span'); el.appendChild(text); return { el, text }; },
    focusFallback: () => {},
  };
  const view = S.create(doc, tabs, opts);
  doc.app = doc.createElement('div');
  doc.app.appendChild(view.el);
  view.start();
  const rows = () => D.one(doc.app, 'browser-tab-list').children;
  const row = (id) => rows().find((item) => item.getAttribute('data-tab-id') === String(id));
  return { doc, view, all, commands, row, rows, tabs };
}

const transfer = () => ({ data: {}, setData(type, value) { this.data[type] = value; }, effectAllowed: '', dropEffect: '' });
const rect = { top: 100, height: 40 };
// Pointer in the upper (before) or lower (after) half of the row.
const hover = (item, half) => { item.getBoundingClientRect = () => rect; return { clientY: half === 'before' ? 105 : 135, dataTransfer: transfer() }; };

async function dragTo(m, sourceId, targetId, half) {
  const grip = D.one(m.row(sourceId), 'browser-tab-drag');
  const start = await grip.fire('dragstart', { dataTransfer: transfer() });
  const item = m.row(targetId);
  const over = await item.fire('dragover', hover(item, half));
  const drop = await item.fire('drop', hover(item, half));
  await grip.fire('dragend');
  await settled();
  return { start, over, drop, item };
}

test('planMove computes post-removal indices, no-ops and both ends', () => {
  const list = [1, 2, 3, 4].map((id, index) => ({ id, index, pinned: false, groupId: -1 }));
  assert.deepEqual(S.planMove(list, 1, 3, 'after'), { ok: true, noop: false, index: 2 });
  assert.deepEqual(S.planMove(list, 1, 3, 'before'), { ok: true, noop: false, index: 1 });
  assert.deepEqual(S.planMove(list, 4, 1, 'before'), { ok: true, noop: false, index: 0 });
  assert.deepEqual(S.planMove(list, 4, 1, 'after'), { ok: true, noop: false, index: 1 });
  assert.deepEqual(S.planMove(list, 1, 4, 'after'), { ok: true, noop: false, index: 3 });
  // Adjacent: dropping next to where it already sits changes nothing.
  assert.equal(S.planMove(list, 2, 1, 'after').noop, true);
  assert.equal(S.planMove(list, 2, 3, 'before').noop, true);
  assert.equal(S.planMove(list, 1, 2, 'before').noop, true);
  assert.equal(S.planMove(list, 1, 1, 'after').ok, false);
  assert.equal(S.planMove(list, 1, 9, 'after').ok, false);
  assert.equal(S.planMove(list, 1, 2, 'middle').ok, false);
});

test('planMove refuses to cross pinned and group boundaries', () => {
  const list = [[1, true, -1], [2, true, -1], [3, false, -1], [4, false, 50], [5, false, 50], [6, false, -1]]
    .map(([id, pinned, groupId], index) => ({ id, index, pinned, groupId }));
  assert.equal(S.planMove(list, 1, 3, 'before').reason, 'boundary');
  assert.equal(S.planMove(list, 3, 2, 'after').reason, 'boundary');
  assert.equal(S.planMove(list, 3, 4, 'before').reason, 'boundary');
  assert.equal(S.planMove(list, 3, 6, 'after').reason, 'boundary'); // would jump over the group
  assert.equal(S.planMove(list, 4, 6, 'before').reason, 'boundary');
  assert.deepEqual(S.planMove(list, 4, 5, 'before'), { ok: true, noop: true, index: 3 });
  assert.deepEqual(S.planMove(list, 4, 5, 'after'), { ok: true, noop: false, index: 4 });
  assert.deepEqual(S.planMove(list, 5, 4, 'before'), { ok: true, noop: false, index: 3 });
  assert.deepEqual(S.planMove(list, 1, 2, 'after'), { ok: true, noop: false, index: 1 });
  assert.deepEqual(S.planMove(list, 1, 2, 'before'), { ok: true, noop: true, index: 0 });
  assert.deepEqual(S.planMove(list, 2, 1, 'before'), { ok: true, noop: false, index: 0 });
});

for (const panel of [false, true]) {
  test(`drag reorders with a native tabs.move and keeps ids and the active tab (${panel ? 'side panel' : 'sidebar'})`, async () => {
    const m = mount({ spec: [[1, false], [2, false], [3, false], [4, false]], panel });
    await settled();
    assert.deepEqual(m.rows().map((r) => r.getAttribute('data-tab-id')), ['1', '2', '3', '4']);
    const grip = D.one(m.row(1), 'browser-tab-drag');
    assert.equal(grip.getAttribute('draggable'), 'true');
    assert.equal(grip.getAttribute('aria-hidden'), 'true');
    // Accessible actions remain.
    D.one(m.row(1), 'browser-tab-move-down');
    D.one(m.row(1), 'browser-tab-move-up');

    const first = await dragTo(m, 1, 3, 'after');
    assert.equal(first.start.dataTransfer.effectAllowed, 'move');
    assert.deepEqual(Object.keys(first.start.dataTransfer.data), ['application/x-naru-tab-reorder']);
    assert.equal(first.over.prevented, true);
    assert.equal(first.over.dataTransfer.dropEffect, 'move');
    assert.equal(first.drop.prevented, true);
    assert.deepEqual(m.commands, [['move', 1, { windowId: 1, index: 2 }]]);
    assert.deepEqual(m.all.sort((a, b) => a.index - b.index).map((t) => t.id), [2, 3, 1, 4]);
    assert.equal(m.all.find((t) => t.id === 1).active, true);

    m.commands.length = 0;
    await dragTo(m, 4, 2, 'before'); // up to the very front
    assert.deepEqual(m.commands, [['move', 4, { windowId: 1, index: 0 }]]);
    m.commands.length = 0;
    await dragTo(m, 4, 1, 'after'); // to the very end
    assert.deepEqual(m.commands, [['move', 4, { windowId: 1, index: 3 }]]);
  });
}

test('the cue follows the pointer half and clears; adjacent no-op drops issue no move and no cue', async () => {
  const m = mount({ spec: [[1, false], [2, false], [3, false]] });
  await settled();
  const grip = D.one(m.row(1), 'browser-tab-drag');
  await grip.fire('dragstart', { dataTransfer: transfer() });
  const item = m.row(3);
  await item.fire('dragover', hover(item, 'before'));
  assert.equal(item.getAttribute('data-drop'), 'before');
  await item.fire('dragover', hover(item, 'after'));
  assert.equal(item.getAttribute('data-drop'), 'after');
  const noop = m.row(2);
  const over = await noop.fire('dragover', hover(noop, 'before')); // right where tab 1 already sits
  assert.equal(over.prevented, undefined);
  assert.equal(item.getAttribute('data-drop'), null);
  await noop.fire('drop', hover(noop, 'before'));
  await settled();
  assert.deepEqual(m.commands, []);
});

test('drops from outside (no internal drag) are ignored and not accepted', async () => {
  const m = mount({ spec: [[1, false], [2, false]] });
  await settled();
  const item = m.row(2);
  const over = await item.fire('dragover', hover(item, 'after'));
  const drop = await item.fire('drop', { ...hover(item, 'after') });
  await settled();
  assert.equal(over.prevented, undefined);
  assert.equal(drop.prevented, undefined);
  assert.deepEqual(m.commands, []);
});

test('moves across pinned or group boundaries are rejected at dragover and at drop', async () => {
  const m = mount({ spec: [[1, true], [2, false], [3, false, 50], [4, false, 50], [5, false]] });
  await settled();
  for (const [from, to, half] of [[1, 2, 'after'], [2, 1, 'before'], [2, 3, 'before'], [3, 5, 'after'], [2, 5, 'after']]) {
    const result = await dragTo(m, from, to, half);
    assert.equal(result.over.prevented, undefined, `${from}->${to}`);
    assert.equal(result.item.getAttribute('data-drop'), null);
  }
  assert.deepEqual(m.commands, []);
  const ok = await dragTo(m, 4, 3, 'before'); // inside the same group
  assert.equal(ok.over.prevented, true);
  assert.deepEqual(m.commands, [['move', 4, { windowId: 1, index: 2 }]]);
});

test('agent-managed group tabs offer no drag and cannot be a target', async () => {
  const m = mount({ spec: [[1, false], [2, false, 50], [3, false, 50]], groupTitles: { 50: '에이전트 탭' } });
  await settled();
  assert.equal(D.one(m.row(2), 'browser-tab-drag').getAttribute('draggable'), 'false');
  const start = await D.one(m.row(2), 'browser-tab-drag').fire('dragstart', { dataTransfer: transfer() });
  assert.equal(start.prevented, true);
  const result = await dragTo(m, 1, 2, 'after');
  assert.equal(result.over.prevented, undefined);
  assert.deepEqual(m.commands, []);
});

test('a drop aborts when the dragged tab moved, closed or changed section meanwhile', async () => {
  for (const mutate of [
    (m) => { const t = m.all.find((x) => x.id === 1); t.index = 3; m.all.find((x) => x.id === 4).index = 0; },
    (m) => { m.all.splice(m.all.findIndex((x) => x.id === 1), 1); },
    (m) => { m.all.find((x) => x.id === 1).pinned = true; },
    (m) => { m.all.splice(m.all.findIndex((x) => x.id === 3), 1); },
  ]) {
    const m = mount({ spec: [[1, false], [2, false], [3, false], [4, false]] });
    await settled();
    const grip = D.one(m.row(1), 'browser-tab-drag');
    await grip.fire('dragstart', { dataTransfer: transfer() });
    const item = m.row(3);
    await item.fire('dragover', hover(item, 'after'));
    mutate(m);
    await item.fire('drop', hover(item, 'after'));
    await settled();
    assert.deepEqual(m.commands, []);
  }
});

test('a window change after dragstart aborts the move', async () => {
  const m = mount({ spec: [[1, false], [2, false], [3, false]] });
  await settled();
  await D.one(m.row(1), 'browser-tab-drag').fire('dragstart', { dataTransfer: transfer() });
  m.tabs.onDetached.emit(1);
  const item = m.row(3);
  await item.fire('drop', hover(item, 'after'));
  await settled();
  assert.deepEqual(m.commands, []);
});

test('the grip is hidden without tabs.move and drag is disabled while searching', async () => {
  const none = mount({ spec: [[1, false], [2, false]], canMove: false });
  await settled();
  assert.equal(D.one(none.row(1), 'browser-tab-drag').hidden, true);

  const m = mount({ spec: [[1, false], [2, false]] });
  await settled();
  m.view.search('t');
  assert.equal(D.one(m.row(1), 'browser-tab-drag').getAttribute('draggable'), 'false');
  const start = await D.one(m.row(1), 'browser-tab-drag').fire('dragstart', { dataTransfer: transfer() });
  assert.equal(start.prevented, true);
});
