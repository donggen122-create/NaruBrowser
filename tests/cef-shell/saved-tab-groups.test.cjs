"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const stg = require("../../cef-host/extension/saved-tab-groups.js");

const tab = (id, url, over = {}) => ({ id, url, windowId: 1, index: id, groupId: 7, incognito: false, ...over });

function fakeChrome(tabs, opts = {}) {
  const store = opts.store || {};
  const calls = { create: [], group: [], update: [], remove: [], set: [] };
  let nextTab = 500;
  return {
    store, calls, tabRows: tabs,
    windows: { getCurrent: async () => opts.win || { id: 1, type: "normal", incognito: false } },
    storage: { local: {
      getKeys: async () => Object.keys(store),
      get: async (key) => Object.fromEntries((Array.isArray(key) ? key : [key]).filter(k => k in store).map(k => [k, store[k]])),
      set: async (o) => { if (opts.setFail) throw new Error("quota"); calls.set.push(Object.keys(o)); Object.assign(store, o); },
      remove: async (k) => { delete store[k]; },
    } },
    tabs: {
      query: async (q = {}) => tabs.filter((t) => q.windowId === undefined || t.windowId === q.windowId).map((t) => ({ ...t })),
      create: async ({ windowId, url }) => {
        if (opts.createFail && opts.createFail(url)) throw new Error("no");
        const t = { id: nextTab++, url, windowId, index: 99, groupId: -1 };
        calls.create.push(url); tabs.push(t); return { ...t };
      },
      group: async ({ tabIds, createProperties }) => {
        if (opts.groupFail) throw new Error("no");
        calls.group.push({ tabIds, createProperties }); return 900;
      },
      remove: async (ids) => { if (opts.removeFail) throw new Error("x"); calls.remove.push(ids); },
    },
    tabGroups: {
      query: async ({ windowId }) => (opts.groups || [{ id: 7, windowId: 1, title: "읽기", color: "blue" }]).filter((g) => g.windowId === windowId),
      get: async (id) => { const g = (opts.groups || [{ id: 7, windowId: 1, title: "읽기", color: "blue" }]).find((x) => x.id === id); if (!g) throw new Error("none"); return g; },
      update: async (id, p) => { if (opts.updateFail) throw new Error("x"); calls.update.push([id, p]); },
    },
  };
}

test("safeUrl: only plain http(s); no credentials, internal schemes or oversize", () => {
  assert.equal(stg.safeUrl("https://a.test/x?y=1#z"), "https://a.test/x?y=1#z");
  for (const bad of ["https://u:p@a.test/", "https://u@a.test/", "chrome://settings", "file:///c:/x", "javascript:1", "about:blank", "nope", "", null, "https://a.test/" + "x".repeat(9000)]) {
    assert.equal(stg.safeUrl(bad), null, String(bad).slice(0, 30));
  }
});

test("revisedTabs: keep metadata by URL occurrence while following the incoming order", () => {
  const a = { url: "https://a.test/", marker: "first" };
  const b = { url: "https://b.test/", marker: "middle" };
  const lastA = { url: a.url, marker: "last" };
  const removed = { url: "https://removed.test/", marker: "removed" };
  const newestA = { url: a.url };
  const previous = [a, b, lastA, removed];
  const incoming = [{ url: b.url }, { url: a.url }, { url: a.url }, newestA];
  const revised = stg.revisedTabs(previous, incoming);
  assert.deepEqual(revised, [b, a, lastA, newestA]);
  assert.equal(revised[1], a);
  assert.equal(revised[2], lastA);
  assert.deepEqual(previous, [a, b, lastA, removed]);
});

test("listLive: current normal window only, ordered, counts without URLs", async () => {
  const c = fakeChrome([tab(2, "https://b.test/"), tab(1, "https://a.test/"), tab(3, "chrome://x", { index: 3 }), tab(4, "https://o.test/", { windowId: 2 })]);
  const r = await stg.listLive(c);
  assert.deepEqual(r.groups, [{ groupId: 7, title: "읽기", color: "blue", tabIds: [1, 2, 3], total: 3, savable: 2 }]);
  assert.equal((await stg.listLive(fakeChrome([], { win: { id: 1, type: "popup" } }))).reason, "window");
  assert.equal((await stg.listLive(fakeChrome([], { win: { id: 1, type: "normal", incognito: true } }))).reason, "window");
  assert.equal((await stg.listLive({})).reason, "unsupported");
});

test("save: stores ordered safe URLs, reports exclusions, writes nothing before the call", async () => {
  const c = fakeChrome([tab(2, "https://b.test/"), tab(1, "https://a.test/"), tab(3, "https://u:p@c.test/"), tab(4, "chrome://x"), tab(5, "https://p.test/", { incognito: true })]);
  assert.deepEqual(c.calls.set, []);
  const r = await stg.save(c, { groupId: 7, expectedTabIds: [1, 2, 3, 4], name: "  내 묶음 " });
  assert.equal(r.ok, true);
  assert.equal(r.saved, 2);
  assert.equal(r.excluded, 2);
  const e = c.store[r.key];
  assert.equal(e.name, "내 묶음");
  assert.equal(e.title, "읽기");
  assert.equal(e.color, "blue");
  assert.deepEqual(e.tabs, [{ url: "https://a.test/" }, { url: "https://b.test/" }]);
  assert.doesNotMatch(JSON.stringify(e), /u:p|chrome:/);
});

test("save: rejects bad name, changed/gone group, nothing savable, storage failure; never truncates", async () => {
  const mk = () => fakeChrome([tab(1, "https://a.test/"), tab(2, "https://b.test/")]);
  assert.equal((await stg.save(mk(), { groupId: 7, name: "  " })).reason, "name-empty");
  assert.equal((await stg.save(mk(), { groupId: 7, name: "x".repeat(81) })).reason, "name-long");
  assert.equal((await stg.save(mk(), { groupId: 7, expectedTabIds: [1], name: "n" })).reason, "changed");
  assert.equal((await stg.save(mk(), { groupId: 8, name: "n" })).reason, "gone");
  assert.equal((await stg.save(fakeChrome([tab(1, "about:blank")]), { groupId: 7, name: "n" })).reason, "empty");
  const f = fakeChrome([tab(1, "https://a.test/")], { setFail: true });
  assert.equal((await stg.save(f, { groupId: 7, name: "n" })).reason, "storage");
  assert.equal((await stg.save(fakeChrome([tab(1, "https://a.test/")], { groups: [{ id: 7, windowId: 2 }] }), { groupId: 7, name: "n" })).reason, "gone");
});

test("save: concurrent saves create separate immutable keys", async () => {
  const c = fakeChrome([tab(1, "https://a.test/")]);
  const rs = await Promise.all([stg.save(c, { groupId: 7, name: "A" }), stg.save(c, { groupId: 7, name: "A" }), stg.save(c, { groupId: 7, name: "B" })]);
  assert.equal(new Set(rs.map((r) => r.key)).size, 3);
  assert.equal(Object.keys(c.store).length, 3);
  assert.equal((await stg.list(c)).entries.length, 3);
});

test("list: skips foreign keys, reports invalid stored data without throwing", async () => {
  const c = fakeChrome([tab(1, "https://a.test/")]);
  const ok = await stg.save(c, { groupId: 7, name: "good" });
  c.store["other.key"] = { x: 1 };
  c.store[stg.PREFIX + "bad-json-0001"] = "text";
  c.store[stg.PREFIX + "bad-url-00001"] = { v: 1, id: "bad-url-00001", name: "n", title: "", color: "blue", savedAt: 1, tabs: [{ url: "chrome://x" }] };
  c.store[stg.PREFIX + "bad-creds-001"] = { v: 1, id: "bad-creds-001", name: "n", title: "", color: "blue", savedAt: 1, tabs: [{ url: "https://u:p@a.test/" }] };
  c.store[stg.PREFIX + "bad-color-001"] = { v: 1, id: "bad-color-001", name: "n", title: "", color: "pink!", savedAt: 1, tabs: [{ url: "https://a.test/" }] };
  c.store[stg.PREFIX + "mismatch-0001"] = { v: 1, id: "other-id-00001", name: "n", title: "", color: "blue", savedAt: 1, tabs: [{ url: "https://a.test/" }] };
  const r = await stg.list(c);
  assert.deepEqual(r.entries.map((e) => e.key), [ok.key]);
  assert.equal(r.invalid.length, 5);
});

test("open: new tabs in order, one new group in the current window, existing tabs untouched", async () => {
  const c = fakeChrome([tab(1, "https://a.test/"), tab(2, "https://b.test/")]);
  const saved = await stg.save(c, { groupId: 7, name: "N" });
  const before = JSON.stringify(c.tabRows.slice(0, 2));
  const r = await stg.open(c, saved.key);
  assert.equal(r.ok, true);
  assert.deepEqual(c.calls.create, ["https://a.test/", "https://b.test/"]);
  assert.deepEqual(c.calls.group, [{ tabIds: [500, 501], createProperties: { windowId: 1 } }]);
  assert.deepEqual(c.calls.update, [[900, { title: "읽기", color: "blue" }]]);
  assert.equal(JSON.stringify(c.tabRows.slice(0, 2)), before);
  assert.equal(c.calls.remove.length, 0);
});

test("open: partial failure groups only what opened and never retries or duplicates", async () => {
  const c = fakeChrome([tab(1, "https://a.test/"), tab(2, "https://b.test/"), tab(3, "https://c.test/")]);
  const saved = await stg.save(c, { groupId: 7, name: "N" });
  c.calls.create.length = 0;
  const p = fakeChrome(c.tabRows.slice(), { store: c.store, createFail: (u) => u === "https://b.test/" });
  const r = await stg.open(p, saved.key);
  assert.equal(r.ok, true);
  assert.equal(r.opened, 2);
  assert.equal(r.failed, 1);
  assert.deepEqual(p.calls.create, ["https://a.test/", "https://c.test/"]);
  const none = await stg.open(fakeChrome([], { store: c.store, createFail: () => true }), saved.key);
  assert.equal(none.reason, "none");
});

test("open: group failure closes only the tabs it created; styling failure still ok", async () => {
  const base = fakeChrome([tab(1, "https://a.test/")]);
  const saved = await stg.save(base, { groupId: 7, name: "N" });
  const g = fakeChrome([], { store: base.store, groupFail: true });
  const r = await stg.open(g, saved.key);
  assert.equal(r.reason, "group");
  assert.equal(r.closed, true);
  assert.deepEqual(g.calls.remove, [[500]]);
  const stuck = await stg.open(fakeChrome([], { store: base.store, groupFail: true, removeFail: true }), saved.key);
  assert.equal(stuck.closed, false);
  const styled = await stg.open(fakeChrome([], { store: base.store, updateFail: true }), saved.key);
  assert.equal(styled.ok, true);
  assert.equal(styled.styled, false);
});

test("open: invalid, missing, or wrong-window state opens nothing", async () => {
  const c = fakeChrome([]);
  c.store[stg.PREFIX + "bad-url-00001"] = { v: 1, id: "bad-url-00001", name: "n", title: "", color: "blue", savedAt: 1, tabs: [{ url: "javascript:1" }] };
  assert.equal((await stg.open(c, stg.PREFIX + "bad-url-00001")).reason, "invalid");
  assert.equal((await stg.open(c, stg.PREFIX + "gone-0000001")).reason, "missing");
  assert.equal((await stg.open(c, "other.key")).reason, "key");
  const popup = fakeChrome([tab(1, "https://a.test/")]);
  const saved = await stg.save(popup, { groupId: 7, name: "N" });
  const w = fakeChrome([], { store: popup.store, win: { id: 1, type: "popup" } });
  assert.equal((await stg.open(w, saved.key)).reason, "window");
  assert.equal(w.calls.create.length, 0);
});

test("remove: deletes only our prefixed key", async () => {
  const c = fakeChrome([tab(1, "https://a.test/")]);
  const saved = await stg.save(c, { groupId: 7, name: "N" });
  c.store["keep.me"] = 1;
  assert.equal((await stg.remove(c, "keep.me")).reason, "key");
  assert.equal((await stg.remove(c, saved.key)).ok, true);
  assert.deepEqual(Object.keys(c.store), ["keep.me"]);
});

// --- minimal DOM for mount(): confirm gating and rapid double-click guard ---
function dom() {
  const make = (tag) => {
    let value = "";
    const n = { tag, children: [], attrs: {}, listeners: {}, className: "", textContent: "", disabled: false, checked: false,
      get value() { return value; },
      set value(next) { value = this.type === "text" ? next.replace(/[\r\n]/g, "") : next; },
      appendChild(c) { this.children.push(c); c.parent = this; return c; },
      removeChild(c) { this.children = this.children.filter((x) => x !== c); },
      get firstChild() { return this.children[0] || null; },
      setAttribute(k, v) { this.attrs[k] = v; }, removeAttribute(k) { delete this.attrs[k]; }, getAttribute(k) { return this.attrs[k] ?? null; },
      addEventListener(t, f) { (this.listeners[t] = this.listeners[t] || []).push(f); },
      querySelectorAll(sel) {
        const out = [];
        const walk = (x) => { for (const ch of x.children) { if (ch.tag === sel) out.push(ch); walk(ch); } };
        walk(this); return out;
      },
      focus() { this.focused = true; },
      fire(type, event) { return Promise.all((this.listeners[type] || []).map((f) => f(event))); },
      click() { return this.fire("click"); },
    };
    return n;
  };
  const ids = {};
  for (const id of ["stg-live", "stg-saved", "stg-name", "stg-save", "stg-refresh", "stg-status", "stg-summary"]) ids[id] = make(id.includes("save") || id.includes("refresh") ? "button" : "x");
  return { getElementById: (id) => ids[id], createElement: make, ids };
}
const settle = () => new Promise((r) => setImmediate(r));
const findAll = (n, cls, out = []) => { for (const c of n.children) { if (c.className.split(" ").includes(cls)) out.push(c); findAll(c, cls, out); } return out; };

test("mount: double-click on save stores once; delete needs confirmation", async () => {
  const c = fakeChrome([tab(1, "https://a.test/")]);
  const d = dom();
  let answer = false;
  await stg.mount({ doc: d, chrome: c, confirm: () => answer });
  const radio = findAll(d.ids["stg-live"], "stg-live-item")[0].children[0].children[0];
  radio.checked = true;
  await radio.listeners.change[0]();
  assert.equal(d.ids["stg-name"].value, "읽기");
  d.ids["stg-save"].disabled = false;
  await Promise.all([d.ids["stg-save"].click(), d.ids["stg-save"].click()]);
  assert.equal(Object.keys(c.store).length, 1);
  await settle();
  const del = findAll(d.ids["stg-saved"], "stg-delete")[0];
  await del.click();
  assert.equal(Object.keys(c.store).length, 1);   // declined
  answer = true;
  await findAll(d.ids["stg-saved"], "stg-delete")[0].click();
  assert.equal(Object.keys(c.store).length, 0);
});

test("mount: unsupported environment shows a message and stays inert", async () => {
  const d = dom();
  await stg.mount({ doc: d, chrome: {}, confirm: () => true });
  assert.match(d.ids["stg-status"].textContent, /쓸 수 없습니다/);
  assert.equal(d.ids["stg-save"].disabled, true);
});

const managerControl = (d, name) => findAll(d.ids["stg-saved"], "stg-" + name)[0];
const submitEdit = async (d) => {
  let prevented = false;
  await managerControl(d, "edit-form").fire("submit", { preventDefault: () => { prevented = true; } });
  assert.equal(prevented, true);
};

function mutationLocks() {
  const names = [];
  let last = Promise.resolve();
  return {
    names,
    request(name, work) {
      names.push(name);
      const next = last.then(work);
      last = next.catch(() => {});
      return next;
    },
  };
}

test("mount: inline edits keep snapshot identity, preserve metadata and retain duplicate URLs in order", async () => {
  const c = fakeChrome([tab(1, "https://a.test/"), tab(2, "https://b.test/"), tab(3, "https://a.test/")]);
  const { key } = await stg.save(c, { groupId: 7, name: "읽을 자료" });
  const initial = c.store[key];
  initial.sync = { id: "opaque", data: ["keep"] };
  initial.tabs[0].marker = 1;
  initial.tabs[2].marker = 2;
  const d = dom(), locks = mutationLocks();
  await stg.mount({ doc: d, chrome: c, locks });
  await managerControl(d, "edit").click();
  assert.equal(managerControl(d, "edit").getAttribute("aria-expanded"), "true");
  assert.equal(managerControl(d, "edit-form").tag, "form");
  assert.equal(managerControl(d, "edit-name").focused, true);
  assert.equal(managerControl(d, "edit-name").parent.tag, "label");
  assert.equal(managerControl(d, "edit-color").tag, "select");
  assert.equal(managerControl(d, "edit-urls").value, "https://a.test/\nhttps://b.test/\nhttps://a.test/");
  managerControl(d, "edit-name").value = " 새 저장 이름 ";
  managerControl(d, "edit-title").value = "새 그룹 제목";
  managerControl(d, "edit-color").value = "green";
  managerControl(d, "edit-urls").value = "https://b.test/\r\nhttps://a.test/\r\nhttps://a.test/\r\nhttps://C.test";
  await submitEdit(d);
  assert.deepEqual(c.store[key], {
    ...initial,
    name: "새 저장 이름",
    title: "새 그룹 제목",
    color: "green",
    tabs: [initial.tabs[1], initial.tabs[0], initial.tabs[2], { url: "https://c.test/" }],
  });
  assert.deepEqual(Object.keys(c.store), [key]);
  assert.deepEqual(c.calls.create, []);
  assert.deepEqual(c.calls.update, []);
  assert.equal(managerControl(d, "edit-form"), undefined);
  assert.equal(managerControl(d, "edit").focused, true);
  assert.match(d.ids["stg-status"].textContent, /수정했습니다/);
  assert.deepEqual(locks.names, ["naru.savedTabGroups.mutation.v1"]);
});

test("mount: rename keeps a legacy title and all tabs, and invalid URLs leave the editor open", async () => {
  const title = " " + "가".repeat(210) + "\n예전 제목 ";
  const c = fakeChrome(Array.from({ length: 105 }, (_, i) => tab(i, "https://a.test/" + i)), {
    groups: [{ id: 7, windowId: 1, title, color: "blue" }],
  });
  const { key } = await stg.save(c, { groupId: 7, name: "N" });
  const initial = c.store[key];
  const d = dom();
  await stg.mount({ doc: d, chrome: c });
  await managerControl(d, "edit").click();
  assert.equal(managerControl(d, "edit-title").value.includes("\n"), false);
  assert.equal(managerControl(d, "edit-urls").value.split("\n").length, 105);
  managerControl(d, "edit-name").value = "legacy renamed";
  managerControl(d, "edit-urls").value += "\nhttps://user:pass@example.test";
  await submitEdit(d);
  assert.match(d.ids["stg-status"].textContent, /106번째 줄/);
  assert.equal(c.store[key], initial);
  assert.ok(managerControl(d, "edit-form"));
  await managerControl(d, "edit-cancel").click();
  assert.equal(managerControl(d, "edit-form"), undefined);
  await managerControl(d, "edit").click();
  managerControl(d, "edit-name").value = "legacy renamed";
  await submitEdit(d);
  assert.equal(c.store[key].name, "legacy renamed");
  assert.equal(c.store[key].title, title);
  assert.deepEqual(c.store[key].tabs, initial.tabs);
  assert.equal(c.store[key].tabs.length, 105);
});

test("mount: opening an editor reads changes received after the list was rendered", async () => {
  const c = fakeChrome([tab(1, "https://a.test/")]);
  const {key} = await stg.save(c, {groupId:7, name:"Previous"});
  const d = dom();
  await stg.mount({doc:d, chrome:c, locks:mutationLocks()});
  c.store[key] = {...c.store[key], name:"From peer", syncLink:{version:5}};
  await managerControl(d,"edit").click();
  assert.equal(managerControl(d,"edit-name").value,"From peer");
  managerControl(d,"edit-title").value = "My new title";
  await submitEdit(d);
  assert.equal(c.store[key].title,"My new title");
  assert.equal(c.store[key].syncLink.version,5);
});

test("mount: another page cannot edit or delete a changed snapshot from an old row", async () => {
  const c = fakeChrome([tab(1, "https://a.test/")]);
  const { key } = await stg.save(c, { groupId: 7, name: "Initial" });
  const locks = mutationLocks();
  const first = dom(), second = dom(), third = dom();
  for (const doc of [first, second, third]) await stg.mount({ doc, chrome: c, locks, confirm: () => true });
  for (const doc of [first, second]) await managerControl(doc, "edit").click();
  managerControl(first, "edit-title").value = "Fresh";
  managerControl(second, "edit-title").value = "Stale";
  await Promise.all([submitEdit(first), submitEdit(second), managerControl(third, "delete").click()]);
  assert.equal(c.store[key].title, "Fresh");
  assert.match(second.ids["stg-status"].textContent, /저장 항목이 바뀌었습니다/);
  assert.match(third.ids["stg-status"].textContent, /저장 항목이 바뀌었습니다/);
  assert.deepEqual(locks.names, Array(3).fill("naru.savedTabGroups.mutation.v1"));
  await managerControl(third, "delete").click();
  assert.equal(Object.hasOwn(c.store, key), false);
  assert.equal(locks.names[3], "naru.savedTabGroups.mutation.v1");
});

test("mount: an invalid row cannot delete a new value stored at the same key", async () => {
  const key = stg.PREFIX + "bad-key-001";
  const c = fakeChrome([], { store: { [key]: "invalid" } });
  const d = dom();
  await stg.mount({ doc: d, chrome: c, confirm: () => true });
  assert.equal(managerControl(d, "edit"), undefined);
  c.store[key] = { v: 1, id: "bad-key-001", name: "Restored", title: "", color: "blue", savedAt: 1,
    tabs: [{ url: "https://a.test/" }] };
  await managerControl(d, "delete").click();
  assert.equal(c.store[key].name, "Restored");
  assert.match(d.ids["stg-status"].textContent, /저장 항목이 바뀌었습니다/);
  assert.ok(managerControl(d, "edit"));
});
