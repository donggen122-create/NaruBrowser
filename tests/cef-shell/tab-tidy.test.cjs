"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const tt = require("../../cef-host/extension/tab-tidy.js");

const tab = (id, url, over = {}) => ({ id, url, windowId: 1, groupId: -1, pinned: false, incognito: false, title: "t" + id, ...over });

function fakeChrome(tabs, opts = {}) {
  const calls = { group: [], update: [], ungroup: [] };
  let next = 100;
  return {
    calls, tabs,
    tabs_: tabs,
    tabs: {
      query: async (q = {}) => {
        if (opts.closed && opts.closed.includes(q.windowId)) throw new Error("closed");
        return tabs.filter((t) => (q.windowId === undefined || t.windowId === q.windowId) && (q.groupId === undefined || t.groupId === q.groupId)).map((t) => ({ ...t }));
      },
      group: async ({ tabIds }) => {
        if (opts.groupFail && opts.groupFail(tabIds)) throw new Error("no");
        const id = next++;
        calls.group.push(tabIds);
        for (const t of tabs) if (tabIds.includes(t.id)) t.groupId = id;
        return id;
      },
      ungroup: async (ids) => { calls.ungroup.push(ids); for (const t of tabs) if (ids.includes(t.id)) t.groupId = -1; },
    },
    tabGroups: { update: async (id, p) => { if (opts.updateFail) throw new Error("x"); calls.update.push([id, p]); } },
  };
}

test("plan: same host >= 2, skips pinned/incognito/extension/grouped/single", () => {
  const s = tt.plan([
    tab(1, "https://www.a.test/1"), tab(2, "http://a.test/2"), tab(3, "https://A.TEST/3", { pinned: true }),
    tab(4, "https://b.test/"), tab(5, "chrome-extension://x/p.html"), tab(6, "https://c.test/", { incognito: true }),
    tab(7, "https://c.test/2", { incognito: true }), tab(8, "https://d.test/", { groupId: 5 }), tab(9, "https://d.test/2"),
    tab(10, "not a url"),
  ]);
  assert.equal(s.length, 1);
  assert.deepEqual(s[0].tabIds, [1, 2]);
  assert.equal(s[0].label, "a.test");
});

test("apply: groups chosen, preserves existing groups, retry only does the rest", async () => {
  const tabs = [tab(1, "https://a.test/"), tab(2, "https://a.test/2"), tab(3, "https://b.test/"), tab(4, "https://b.test/2"), tab(5, "https://e.test/", { groupId: 9 }), tab(6, "https://e.test/2", { groupId: 9 })];
  const c = fakeChrome(tabs, { groupFail: (ids) => ids.includes(3) });
  const selected = tt.plan(tabs);
  const r = await tt.apply(c, selected);
  assert.equal(r.created.length, 1);
  assert.equal(r.failed.length, 1);
  assert.deepEqual(c.calls.update[0][1], { title: "a.test" });
  assert.equal(tabs[4].groupId, 9);
  const again = await tt.apply(fakeChrome(tabs), selected);
  assert.equal(again.skipped.length, 1);       // a.test already grouped
  assert.equal(again.created.length, 1);
});

test("apply: stale suggestion is skipped after a fresh snapshot", async () => {
  const tabs = [tab(1, "https://a.test/"), tab(2, "https://a.test/2")];
  const selected = tt.plan(tabs);
  tabs.push(tab(3, "https://a.test/new"));
  const c = fakeChrome(tabs);
  const r = await tt.apply(c, selected);
  assert.deepEqual(r.skipped, [{ key: "a.test", reason: "changed" }]);
  assert.equal(c.calls.group.length, 0);
});

test("apply: title failure still counts as created and undoable", async () => {
  const tabs = [tab(1, "https://a.test/"), tab(2, "https://a.test/2")];
  const r = await tt.apply(fakeChrome(tabs, { updateFail: true }), tt.plan(tabs));
  assert.equal(r.created[0].titled, false);
});

test("undo: ungroups only run tabs still in the run's group", async () => {
  const tabs = [tab(1, "https://a.test/"), tab(2, "https://a.test/2"), tab(3, "https://a.test/3")];
  const c = fakeChrome(tabs);
  const r = await tt.apply(c, tt.plan(tabs));
  tabs[1].groupId = 777;  // moved to another group later
  tabs.push({ ...tab(50, "https://z.test/"), groupId: r.created[0].groupId });  // user added later
  const u = await tt.undo(c, r.created);
  assert.deepEqual(c.calls.ungroup, [[1, 3]]);
  assert.equal(u.ungrouped, 2);
  assert.equal(u.left, 1);
  assert.equal(tabs[1].groupId, 777);
  assert.equal(tabs[3].groupId, r.created[0].groupId);
});

const wins = (tabs, extra = []) => [
  { id: 1, type: "normal", incognito: false, tabs: tabs.filter((t) => t.windowId === 1) },
  { id: 2, type: "normal", incognito: false, tabs: tabs.filter((t) => t.windowId === 2) },
  ...extra,
];

test("planWindows: per-window suggestions, same host never merged, labels, no private/popup windows", () => {
  const tabs = [
    tab(1, "https://a.test/1"), tab(2, "https://a.test/2"),
    tab(3, "https://a.test/3", { windowId: 2 }), tab(4, "https://a.test/4", { windowId: 2 }),
    tab(5, "https://a.test/5", { windowId: 3 }), tab(6, "https://a.test/6", { windowId: 3 }),
    tab(7, "https://a.test/7", { windowId: 4 }), tab(8, "https://a.test/8", { windowId: 4 }),
  ];
  const w = wins(tabs, [
    { id: 3, type: "normal", incognito: true, tabs: tabs.filter((t) => t.windowId === 3) },
    { id: 4, type: "popup", incognito: false, tabs: tabs.filter((t) => t.windowId === 4) },
  ]);
  const s = tt.planWindows(w, 2);
  assert.deepEqual(s.map((x) => [x.key, x.windowLabel, x.tabIds]), [["1:a.test", "다른 창 1", [1, 2]], ["2:a.test", "현재 창", [3, 4]]]);
  assert.equal(tt.planWindows(w, undefined)[0].windowLabel, "창 1");
});

test("apply (all windows): groups inside each window, skips closed/moved/changed, continues others", async () => {
  const tabs = [
    tab(1, "https://a.test/1"), tab(2, "https://a.test/2"),
    tab(3, "https://a.test/3", { windowId: 2 }), tab(4, "https://a.test/4", { windowId: 2 }),
    tab(5, "https://b.test/1", { windowId: 3 }), tab(6, "https://b.test/2", { windowId: 3 }),
    tab(7, "https://c.test/1", { windowId: 4 }), tab(8, "https://c.test/2", { windowId: 4 }),
  ];
  const w = wins(tabs, [
    { id: 3, type: "normal", incognito: false, tabs: tabs.filter((t) => t.windowId === 3) },
    { id: 4, type: "normal", incognito: false, tabs: tabs.filter((t) => t.windowId === 4) },
  ]);
  const selected = tt.planWindows(w, 1);
  tabs[2].windowId = 5;                                    // tab 3 moved elsewhere: window 2 proposal obsolete
  tabs[6].url = "https://other.test/";                     // host changed in window 4
  const c = fakeChrome(tabs, { closed: [3] });             // window 3 closed
  c.windows = { get: async () => ({ id: 1, type: "normal", incognito: false }) };
  const r = await tt.apply(c, selected);
  assert.deepEqual(r.skipped.map((x) => x.key), ["2:a.test", "3:b.test", "4:c.test"]);
  assert.equal(r.created.length, 1);
  assert.equal(r.created[0].windowId, 1);
  assert.deepEqual(c.calls.group, [[1, 2]]);
});

test("apply (all windows): refuses a window that is now private; other callers unaffected", async () => {
  const tabs = [tab(1, "https://a.test/1"), tab(2, "https://a.test/2")];
  const selected = tt.planWindows(wins(tabs), 1);
  const c = fakeChrome(tabs);
  c.windows = { get: async () => ({ id: 1, type: "normal", incognito: true }) };
  const r = await tt.apply(c, selected);
  assert.equal(r.skipped.length, 1);
  assert.equal(c.calls.group.length, 0);
});

test("undo: only original ids still in the original group of the original window", async () => {
  const tabs = [tab(1, "https://a.test/1"), tab(2, "https://a.test/2")];
  const c = fakeChrome(tabs);
  const r = await tt.apply(c, tt.planWindows(wins(tabs), 1));
  tabs[1].windowId = 2;                                    // moved to another window, same group id
  const u = await tt.undo(c, r.created);
  assert.deepEqual(c.calls.ungroup, [[1]]);
  assert.equal(u.left, 1);
});

test("unsupported native groups are reported, nothing thrown", async () => {
  const c = { tabs: { query: async () => [] } };
  assert.equal(tt.supported(c), false);
  const r = await tt.apply(c, []);
  assert.equal(r.failed[0].reason, "unsupported");
  assert.equal((await tt.undo(c, [{ groupId: 1, tabIds: [1] }])).failed, 1);
});
