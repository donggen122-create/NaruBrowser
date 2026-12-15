"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const vm = require("node:vm");
const extension = "../../cef-host/extension/";
const worker = require(extension + "auto-sync-worker.js");
const inbox = require(extension + "sync-changes.js");
const merkle = require(extension + "sync-merkle.js");
const marks = require(extension + "bookmark-follow-store.js");
const groups = require(extension + "saved-tab-groups.js");

const grant = { endpoint: "https://sync.example.test", account_id: "account", grant_id: "00000000-0000-4000-8000-000000000001" };
const base = { title: "Old", url: "https://example.test/old" };
const remote = { title: "Changed", url: "https://example.test/changed" };
const local = { title: "Local edit", url: "https://example.test/local" };
const snapshot = (version, bookmark = base) => ({ version, deleted: false, bookmark });
const live = (id, version, value = base) => ({ id, version, deleted: false, value: { kind: "naru_bookmark_v1", ...value } });
const status = (code, body) => ({ ok: true, status: code, body });
const change = (id, cursor, kind = "bookmark", version = 2) => ({ id, cursor, kind, version, title: "Change" });
const page = (changes, next_cursor) => ({ changes, next_cursor, has_more: false });
const event = () => {
  const listeners = [];
  return { addListener: (fn) => listeners.push(fn), fire: (...args) => Promise.all(listeners.map((fn) => fn(...args))) };
};

function fixture() {
  const data = {}, nodes = new Map(), requests = [], updates = [], values = new Map(), queued = new Map(), activeAlarms = new Map();
  const bookmarkReads = [];
  const f = { enabled: [], nextPage: (after) => page([], after), changesHandler: null, objectHandler: null, merkleHandler: null,
    beforeSet: async () => {}, listFails: false, time: 42 };
  const locks = {
    request(name, handle) {
      const next = (queued.get(name) ?? Promise.resolve()).then(handle);
      queued.set(name, next.catch(() => {}));
      return next;
    },
  };
  const area = {
    get: async (key) => key === null ? structuredClone(data)
      : Object.fromEntries((Array.isArray(key) ? key : [key]).filter((id) => Object.hasOwn(data, id))
        .map((id) => [id, structuredClone(data[id])])),
    set: async (patch) => {
      await f.beforeSet(patch);
      Object.assign(data, structuredClone(patch));
    },
    remove: async (key) => {
      delete data[key];
    },
  };
  const bookmarks = {
    get: async (id) => {
      bookmarkReads.push(id);
      if (f.bookmarkReadFails) throw Error("Bookmark API unavailable");
      return nodes.has(id) ? [structuredClone(nodes.get(id))] : [];
    },
    update: async (id, bookmark) => {
      updates.push({ id, bookmark });
      Object.assign(nodes.get(id), bookmark);
      return structuredClone(nodes.get(id));
    },
    remove: async () => assert.fail("auto receive cannot delete bookmarks"),
  };
  const setup = ({ session, ready } = {}) => {
    const chrome = {
      storage: { local: area, session }, bookmarks,
      tabs: { create: async () => assert.fail("auto receive cannot open tabs") },
      runtime: {
        onStartup: event(), onInstalled: event(), onMessage: event(), id: "extensionid",
        getURL: (path) => "chrome-extension://extensionid/" + path,
      },
      alarms: {
        get: async (name) => activeAlarms.get(name),
        create: async (name, settings) => activeAlarms.set(name, settings),
        clear: async (name) => activeAlarms.delete(name),
        onAlarm: event(),
      },
    };
    const api = { command: async (cmd) => {
      assert.equal(cmd.type, "naru_auto_sync");
      requests.push(cmd);
      if (cmd.operation === "list") {
        if (f.listFails) throw Error("native unavailable");
        return { ok: true, accounts: f.enabled };
      }
      assert.ok(f.enabled.some((item) => item.endpoint === cmd.endpoint && item.account_id === cmd.account_id && item.grant_id === cmd.grant_id));
      assert.equal(Object.hasOwn(cmd, "token"), false);
      if (cmd.operation === "changes") return f.changesHandler ? f.changesHandler(cmd) : status(200, f.nextPage(cmd.after));
      if (cmd.operation === "shortcut_change_metadata") return f.shortcutReply ?? status(200, {id:"naru-newtab-shortcuts-v1", version:0, deleted:false});
      if (cmd.operation === "object") return f.objectHandler ? f.objectHandler(cmd) : status(200, values.get(cmd.object_id));
      if (cmd.operation === "merkle_root" || cmd.operation === "merkle_node" || cmd.operation === "merkle_leaves") {
        return f.merkleHandler ? f.merkleHandler(cmd) : status(404, null);
      }
      assert.fail("unsupported auto receive operation");
    } };
    const controller = worker.install({ chrome, api, locks, ready, now: () => f.time });
    return { chrome, controller, alarm: () => chrome.alarms.onAlarm.fire({ name: worker.ALARM }) };
  };
  const markStore = marks.create({ area, locks, bookmarks });
  const bind = async (id, value = base, account = grant) => {
    const localId = id;
    nodes.set(localId, { id: localId, parentId: "3", ...value });
    values.set(id, live(id, 1, value));
    return markStore.bind({ ...account, object_id: id }, localId, snapshot(1, value), async () => snapshot(1, value));
  };
  Object.assign(f, setup(), { bind, unlink: markStore.unlink, setup, data, requests, nodes, values, activeAlarms, updates, locks, bookmarkReads });
  f.objects = () => requests.filter((record) => record.operation === "object").map(({ object_id }) => object_id);
  return f;
}

function settingsSender(chrome) {
  return { id: chrome.runtime.id, frameId: 0, tab: { id: 3, incognito: false }, url: chrome.runtime.getURL("cloud-sync.html") };
}

function checkNow(chrome, selected = grant, sender = settingsSender(chrome)) {
  const reply = Promise.withResolvers();
  const accepted = chrome.runtime.onMessage.fire({ type: "naru:auto-sync-check-now", ...selected }, sender, reply.resolve);
  return { accepted, reply: reply.promise };
}

test("extension worker imports initialize without a document", () => {
  const scripts = ["cloud-sync.js", "saved-tab-groups.js", "group-sync.js", "bookmark-follow-store.js", "group-follow-store.js",
    "sync-changes.js", "auto-sync-worker.js"];
  const context = vm.createContext({});
  for (const file of scripts) vm.runInContext(readFileSync(join(__dirname, extension, file), "utf8"), context, { filename: file });
  assert.equal(typeof context.NaruAutoSync.install, "function");
  assert.equal(typeof context.NaruSyncChanges.fresh, "function");
});

function browserSession() {
  const data = {};
  const written = Promise.withResolvers();
  return {
    data, written: written.promise,
    get: async (key) => ({ [key]: data[key] }),
    set: async (patch) => { Object.assign(data, patch); written.resolve(); },
  };
}

test("first worker load completes one ready-gated grant check per browser session even without startup events", async () => {
  const f = fixture(), session = browserSession();
  const ready = Promise.withResolvers();
  f.setup({ session, ready: ready.promise });
  await Promise.resolve();
  assert.deepEqual(f.requests, []);
  assert.equal(session.data[worker.STARTED], undefined);
  ready.resolve();
  await session.written;
  assert.equal(session.data[worker.STARTED], true);
  assert.deepEqual(f.requests.map(({ operation }) => operation), ["list"]);
  assert.equal(f.activeAlarms.has(worker.ALARM), false);

  const wake = f.setup({ session });
  await Promise.all([wake.controller.startup(), wake.chrome.runtime.onInstalled.fire(), wake.chrome.runtime.onStartup.fire()]);
  assert.equal(f.requests.length, 1);

  const nextSession = browserSession();
  f.enabled.push(grant);
  const restart = f.setup({ session: nextSession });
  await Promise.all([restart.controller.startup(), restart.chrome.runtime.onInstalled.fire(), restart.chrome.runtime.onStartup.fire()]);
  assert.equal(nextSession.data[worker.STARTED], true);
  assert.deepEqual(f.requests.filter(({ operation }) => operation !== "list").map(({ operation }) => operation), ["changes","shortcut_change_metadata"]);
  assert.deepEqual(f.activeAlarms.get(worker.ALARM), { periodInMinutes: 2 });
});

test("a failed first native startup list retries on the alarm until grants are known", async () => {
  const f = fixture(), session = browserSession();
  f.listFails = true;
  const first = f.setup({ session });
  await first.controller.startup();
  assert.equal(session.data[worker.STARTED], undefined);
  assert.deepEqual(f.activeAlarms.get(worker.ALARM), { periodInMinutes: 2 });
  await first.alarm();
  assert.equal(session.data[worker.STARTED], undefined);
  assert.deepEqual(f.activeAlarms.get(worker.ALARM), { periodInMinutes: 2 });

  f.listFails = false;
  await first.alarm();
  await session.written;
  assert.equal(session.data[worker.STARTED], true);
  assert.equal(f.activeAlarms.has(worker.ALARM), false);
  assert.deepEqual(f.requests.map(({ operation }) => operation), ["list", "list", "list"]);
});

test("background receive reads shortcut metadata for an existing account even with an unchanged object feed", async () => {
  const f = fixture();
  f.enabled.push(grant);
  const key=inbox.storageKey(grant);
  f.data[key]={generation:crypto.randomUUID(),cursor:9,seen:9,rows:[]};
  f.shortcutReply=status(200,{id:"naru-newtab-shortcuts-v1",version:5,deleted:false});
  await f.controller.check();
  assert.deepEqual(f.data[key].shortcuts,{version:5,seen:0,deleted:false});
  assert.equal(f.data[key].seen,9);
  assert.deepEqual(f.objects(),[]);
  f.shortcutReply=status(503,{});
  await f.controller.check();
  assert.equal(f.data[key].shortcuts.version,5);
  assert.ok(f.data[worker.resultKey(grant)].error);
});

test("startup schedules enabled grants, shares the cursor, and applies only eligible version changes", async () => {
  const f = fixture();
  f.enabled.push(grant);
  for (const id of ["plain", "conflict", "deleted", "same"]) await f.bind(id);
  Object.assign(f.nodes.get("conflict"), local);
  f.values.set("plain", live("plain", 2, remote));
  f.values.set("conflict", live("conflict", 2, remote));
  const groupId = "naru-tabgroup-reading", groupKey = groups.PREFIX + "test-group";
  const initialGroup = { kind: groups.WIRE_KIND, name: "Reading", title: "", color: "blue", tabs: [{ url: "https://example.test/" }] };
  const changedGroup = { ...initialGroup, color: "cyan", tabs: [{ url: "https://example.test/next" }] };
  f.data[groupKey] = { v: 1, id: "test-group", name: initialGroup.name, color: initialGroup.color, title: initialGroup.title,
    tabs: initialGroup.tabs, savedAt: 7, other: true, syncLink: {
      id: crypto.randomUUID(), target: { endpoint: grant.endpoint, account_id: grant.account_id, object_id: groupId },
      version: 1, base: initialGroup,
    } };
  f.values.set(groupId, { id: groupId, version: 2, deleted: false, value: changedGroup });
  const key = inbox.storageKey(grant);
  const previous = inbox.fresh(crypto.randomUUID());
  f.data[key] = { ...previous, cursor: 9, seen: 8, rows: [{ id: "same", version: 1, cursor: 5, kind: "bookmark", deleted: false, title: "Old" }] };
  f.nextPage = (after) => after === 9 ? page([
    change("plain", 10), change("conflict", 11), change("deleted", 12, "deleted"), change(groupId, 13, "group"),
  ], 13) : page([], after);

  await f.chrome.runtime.onStartup.fire();
  assert.deepEqual(f.activeAlarms.get(worker.ALARM), { periodInMinutes: 2 });
  assert.deepEqual(f.objects(), ["conflict", "plain", groupId]);
  assert.deepEqual(f.updates, [{ id: "plain", bookmark: remote }]);
  assert.equal(f.nodes.get("conflict").title, local.title);
  assert.equal(f.nodes.get("deleted").title, base.title);
  assert.equal(f.nodes.get("plain").parentId, "3");
  assert.equal(f.data[groupKey].syncLink.version, 2);
  assert.deepEqual(f.data[groupKey].tabs, changedGroup.tabs);
  assert.equal(f.data[groupKey].savedAt, 7);
  assert.equal(f.data[groupKey].other, true);
  assert.equal(f.data[key].generation, previous.generation);
  assert.equal(f.data[key].cursor, 13);
  assert.equal(f.data[key].seen, 8);
  const conflict = { kind: "bookmark", id: "conflict", title: base.title };
  const deleted = { kind: "bookmark", id: "deleted", title: base.title };
  assert.deepEqual(f.data[worker.resultKey(grant)],
    { grant_id: grant.grant_id, checkedAt: 42, lastSuccessAt: 42, updated: 2, review: 2, reviewItems: [conflict, deleted] });

  const restarted = f.setup();
  await restarted.alarm();
  assert.deepEqual(f.objects(), ["conflict", "plain", groupId]);
  assert.equal(f.data[worker.resultKey(grant)].review, 2);
  Object.assign(f.nodes.get("conflict"), base);
  await restarted.alarm();
  assert.deepEqual(f.objects(), ["conflict", "plain", groupId, "conflict"]);
  assert.equal(f.nodes.get("conflict").title, remote.title);
  assert.deepEqual(f.data[worker.resultKey(grant)],
    { grant_id: grant.grant_id, checkedAt: 42, lastSuccessAt: 42, updated: 1, review: 1, reviewItems: [deleted] });
});

test("older linked objects without feed hints resume across alarms after an outage", async () => {
  const f = fixture();
  f.enabled.push(grant);
  f.data[inbox.storageKey(grant)] = { ...inbox.fresh(crypto.randomUUID()), cursor: 100, seen: 100 };
  for (let i = 0; i < 8; i += 1) await f.bind("old-" + i);
  f.objectHandler = (cmd) => f.objects().length === 1 ? status(503) : status(200, f.values.get(cmd.object_id));
  await f.chrome.runtime.onStartup.fire();
  assert.deepEqual(f.objects(), ["old-0"]);
  assert.match(f.data[worker.resultKey(grant)].error, /다음 자동 확인/);
  await f.setup().alarm();
  assert.deepEqual(f.objects(), ["old-0", "old-1", "old-2", "old-3", "old-4"]);
  await f.setup().alarm();
  assert.deepEqual(f.objects(), ["old-0", "old-1", "old-2", "old-3", "old-4", "old-5", "old-6", "old-7", "old-0"]);
  await f.setup().alarm();
  assert.equal(f.objects().length, 9);
  assert.equal(f.data[worker.resultKey(grant)].error, undefined);
});

test("unchanged server bookmarks enter review after local deletion and leave after restoration or unlink", async () => {
  const f = fixture();
  f.enabled.push(grant);
  const restored = await f.bind("restored");
  const unlinked = await f.bind("unlinked");
  await f.bind("server-deleted");
  f.nextPage = (after) => after === 0 ? page([
    change("restored", 1, "bookmark", 1), change("unlinked", 2, "bookmark", 1), change("server-deleted", 3, "deleted"),
  ], 3) : page([], after);
  const result = () => f.data[worker.resultKey(grant)];
  const reviewIds = () => result().reviewItems.map(({ id }) => id).sort();

  await f.controller.check();
  assert.deepEqual(reviewIds(), ["server-deleted"]);
  const original = f.nodes.get(restored.localId);
  f.nodes.delete(restored.localId);
  f.nodes.delete(unlinked.localId);
  await f.setup().alarm();
  assert.deepEqual(reviewIds(), ["restored", "server-deleted", "unlinked"]);
  assert.equal(result().review, 3);

  f.nodes.set(restored.localId, original);
  await f.unlink(unlinked);
  f.bookmarkReadFails = true;
  await f.setup().alarm();
  assert.deepEqual(reviewIds(), ["restored", "server-deleted"]);
  f.bookmarkReadFails = false;
  await f.setup().alarm();
  assert.deepEqual(reviewIds(), ["server-deleted"]);
  assert.equal(result().review, 1);
  assert.deepEqual(f.objects(), []);
  assert.deepEqual(f.updates, []);
});

test("a bookmark last read at its baseline is checked locally when its feed has no row", async () => {
  const f = fixture();
  f.enabled.push(grant);
  const linked = await f.bind("cached");
  const key = worker.resultKey(grant);

  await f.controller.check();
  assert.deepEqual(f.objects(), ["cached"]);
  f.nodes.delete(linked.localId);
  await f.setup().alarm();
  assert.deepEqual(f.data[key].reviewItems, [{ kind: "bookmark", id: "cached", title: base.title }]);
  assert.deepEqual(f.objects(), ["cached"]);
});

test("an unconfirmed local deletion still counts when the visible review list is full", async () => {
  const f = fixture();
  f.enabled.push(grant);
  const deleted = Array.from({ length: 24 }, (_, index) => "deleted-" + index);
  for (const id of deleted) await f.bind(id);
  const linked = await f.bind("missing");
  f.nextPage = (after) => after === 0
    ? page(deleted.map((id, index) => change(id, index + 2, "deleted")), deleted.length + 1)
    : page([], after);
  const result = () => f.data[worker.resultKey(grant)];

  await f.controller.check();
  f.nodes.delete(linked.localId);
  await f.setup().alarm();
  assert.equal(result().review, 25);
  assert.equal(result().reviewItems.length, 24);
  f.bookmarkReadFails = true;
  await f.setup().alarm();
  assert.equal(result().review, 25);
  assert.deepEqual(f.objects(), ["missing"]);
});

test("local bookmark checks share the persisted rotation and leave both per-cycle budgets in effect", async () => {
  const f = fixture();
  f.enabled.push(grant);
  const unchanged = Array.from({ length: 16 }, (_, index) => "local-" + String(index).padStart(2, "0"));
  const changed = Array.from({ length: 5 }, (_, index) => "remote-" + index);
  const ids = [...unchanged, ...changed];
  for (const id of ids) await f.bind(id);
  for (const id of changed) f.values.set(id, live(id, 2, remote));
  f.nextPage = (after) => after === 0
    ? page(ids.map((id, index) => change(id, index + 1, "bookmark", index < unchanged.length ? 1 : 2)), ids.length)
    : page([], after);
  const missing = unchanged[14];
  f.nodes.delete(missing);
  f.bookmarkReads.length = 0;
  const reviewIds = () => f.data[worker.resultKey(grant)].reviewItems.map(({ id }) => id);

  await f.controller.check();
  assert.deepEqual(f.bookmarkReads, unchanged.slice(0, 12));
  assert.deepEqual(f.objects(), []);
  assert.deepEqual(reviewIds(), []);

  f.bookmarkReads.length = 0;
  await f.setup().alarm();
  assert.deepEqual(f.bookmarkReads, [...unchanged.slice(12), ...changed.slice(0, 4)]);
  assert.deepEqual(f.objects(), changed.slice(0, 4));
  assert.deepEqual(reviewIds(), [missing]);

  f.bookmarkReads.length = 0;
  await f.setup().alarm();
  assert.deepEqual(f.bookmarkReads, [changed[4], ...unchanged.slice(0, 11)]);
  assert.deepEqual(f.objects(), changed);
  assert.deepEqual(reviewIds(), [missing]);
});

test("an object read behind the feed stays pending until the announced version is available", async () => {
  const f = fixture();
  f.enabled.push(grant);
  await f.bind("newer");
  f.nextPage = (after) => after === 0 ? page([change("newer", 3, "bookmark", 3)], 3) : page([], after);
  f.objectHandler = () => f.objects().length === 1 ? status(404)
    : f.objects().length === 2 ? status(200, live("newer", 2, remote)) : status(200, live("newer", 3, remote));
  await f.chrome.runtime.onStartup.fire();
  assert.match(f.data[worker.resultKey(grant)].error, /변경 목록보다 오래됐습니다/);
  await f.alarm();
  assert.equal(f.nodes.get("newer").title, base.title);
  assert.equal(f.data[inbox.storageKey(grant)].cursor, 3);
  await f.alarm();
  assert.equal(f.nodes.get("newer").title, remote.title);
  assert.equal(f.data[worker.resultKey(grant)].updated, 1);
  await f.alarm();
  assert.deepEqual(f.objects(), ["newer", "newer", "newer"]);
});

test("the profile resumes account rotation instead of checking the same accounts after a worker restart", async () => {
  const f = fixture();
  const sample = (n) => ({ ...grant, account_id: "account-" + n, grant_id: crypto.randomUUID() });
  f.enabled.push(...Array.from({ length: 9 }, (_, index) => sample(index)));
  await f.chrome.runtime.onStartup.fire();
  const feeds = () => f.requests.filter(({ operation }) => operation === "changes").map(({ account_id }) => account_id);
  assert.deepEqual(feeds(), f.enabled.slice(0, 8).map(({ account_id }) => account_id));
  assert.equal(f.data[worker.resultKey(f.enabled[8])], undefined);
  await f.setup().alarm();
  assert.equal(feeds()[8], "account-8");
  assert.equal(f.data[worker.resultKey(f.enabled[8])].grant_id, f.enabled[8].grant_id);
});

test("disable serializes with an in-flight object and leaves later work and alarms inert", async () => {
  const f = fixture();
  f.enabled.push(grant);
  for (const id of ["one", "two"]) { await f.bind(id); f.values.set(id, live(id, 2, remote)); }
  const started = Promise.withResolvers(), release = Promise.withResolvers();
  f.objectHandler = async (cmd) => {
    started.resolve();
    await release.promise;
    return status(200, f.values.get(cmd.object_id));
  };
  const startup = f.chrome.runtime.onStartup.fire();
  await started.promise;
  const manual = checkNow(f.chrome);
  const disable = f.locks.request(worker.accountLock(grant), () => { f.enabled = []; });
  release.resolve();
  await Promise.all([startup, disable]);
  assert.deepEqual(await manual.reply, { ok: false });
  assert.deepEqual(f.objects(), ["one"]);
  assert.deepEqual(f.updates, [{ id: "one", bookmark: remote }]);
  assert.equal(f.nodes.get("two").title, base.title);
  assert.equal(f.data[worker.resultKey(grant)], undefined);

  const reconfigure = { type: "naru:auto-sync-changed" };
  const sender = { ...settingsSender(f.chrome), url: f.chrome.runtime.getURL("cloud-sync.html") + "#settings" };
  const before = f.requests.length;
  await f.chrome.runtime.onMessage.fire(reconfigure, { ...sender, frameId: 1 }, () => assert.fail("subframe signal accepted"));
  assert.equal(f.requests.length, before);
  f.listFails = true;
  await f.alarm();
  assert.equal(f.activeAlarms.has(worker.ALARM), true);
  f.listFails = false;
  let response;
  await f.chrome.runtime.onMessage.fire(reconfigure, sender, (reply) => { response = reply; });
  await f.controller.check();
  assert.deepEqual(response, { ok: true });
  assert.equal(f.activeAlarms.has(worker.ALARM), false);
  assert.equal(f.requests.filter(({ operation }) => operation === "changes").length, 1);
  assert.equal(f.objects().length, 1);
});

test("manual receive accepts only the settings page and checks only its selected grant", async () => {
  const f = fixture();
  f.enabled.push(grant, { ...grant, account_id: "other", grant_id: crypto.randomUUID() });
  const sender = settingsSender(f.chrome);
  for (const untrusted of [
    { ...sender, frameId: 1 }, { ...sender, id: "other" }, { ...sender, tab: { id: 3, incognito: true } },
    { ...sender, tab: undefined }, { ...sender, tab: { id: 3 } }, { ...sender, tab: { id: -1, incognito: false } },
    { ...sender, url: sender.url + "?account=account#sync" }, { ...sender, url: sender.url + "/#sync" },
    { ...sender, url: f.chrome.runtime.getURL("settings.html") },
  ]) {
    assert.deepEqual(await checkNow(f.chrome, grant, untrusted).accepted, [false]);
    assert.deepEqual(await f.chrome.runtime.onMessage.fire({ type: "naru:auto-sync-changed" },
      untrusted, () => assert.fail("untrusted settings signal accepted")), [false]);
  }
  assert.deepEqual(f.requests, []);
  assert.deepEqual(await checkNow(f.chrome, { ...grant, grant_id: "bad-id" }).reply, { ok: false });
  assert.deepEqual(await checkNow(f.chrome, { ...grant, grant_id: crypto.randomUUID() }).reply, { ok: false });
  assert.deepEqual(await checkNow(f.chrome, grant, { ...sender, url: sender.url + "#sync" }).reply, { ok: true });
  assert.deepEqual(f.requests.filter(({ operation }) => operation === "changes").map(({ account_id }) => account_id), ["account"]);
  assert.equal(f.data[worker.resultKey(f.enabled[1])], undefined);
});

test("manual receive waits for a durable result and serializes with an active scheduled check", async () => {
  const f = fixture();
  const writing = Promise.withResolvers(), release = Promise.withResolvers();
  const key = worker.resultKey(grant);
  f.enabled.push(grant);
  f.beforeSet = async (patch) => {
    if (patch[key]?.checkedAt === 42) {
      writing.resolve();
      await release.promise;
    } else if (patch[key]) {
      throw Error("storage unavailable");
    }
  };

  const scheduled = f.alarm();
  await writing.promise;
  const manual = checkNow(f.chrome);
  let replied = false;
  manual.reply.then(() => { replied = true; });
  assert.deepEqual(await manual.accepted, [true]);
  assert.equal(replied, false);
  assert.equal(f.data[key], undefined);
  assert.equal(f.requests.filter(({ operation }) => operation === "changes").length, 1);
  f.time = 43;
  release.resolve();
  await scheduled;
  assert.deepEqual(await manual.reply, { ok: false });
  assert.equal(f.data[key].checkedAt, 42);
  assert.equal(f.requests.filter(({ operation }) => operation === "changes").length, 2);

  f.beforeSet = async () => {};
  assert.deepEqual(await checkNow(f.chrome).reply, { ok: true });
  assert.equal(f.data[key].checkedAt, 43);
});

test("feed outages keep the same grant's review rows and last success while a replacement starts fresh", async () => {
  const f = fixture();
  f.enabled.push(grant);
  await f.bind("conflict");
  await f.bind("deleted");
  Object.assign(f.nodes.get("conflict"), local);
  f.values.set("conflict", live("conflict", 2, remote));
  f.nextPage = (after) => after === 0 ? page([change("deleted", 2, "deleted")], 2) : page([], after);

  assert.deepEqual(await checkNow(f.chrome).reply, { ok: true });
  const key = worker.resultKey(grant), previous = f.data[key];
  assert.deepEqual(previous.reviewItems.map(({ id }) => id), ["conflict", "deleted"]);
  delete previous.lastSuccessAt; // Existing profiles have summaries written before this field was introduced.
  f.changesHandler = () => { throw Error("offline"); };
  for (const time of [43, 44]) {
    f.time = time;
    assert.deepEqual(await checkNow(f.chrome).reply, { ok: true });
    assert.equal(f.data[key].checkedAt, time);
    assert.equal(f.data[key].lastSuccessAt, 42);
    assert.equal(f.data[key].review, 2);
    assert.deepEqual(f.data[key].reviewItems, previous.reviewItems);
    assert.match(f.data[key].error, /서버에 연결/);
  }

  const replacement = { ...grant, grant_id: crypto.randomUUID() };
  f.enabled = [replacement];
  f.time = 45;
  assert.deepEqual(await checkNow(f.chrome, replacement).reply, { ok: true });
  assert.equal(f.data[key].grant_id, replacement.grant_id);
  assert.equal(f.data[key].lastSuccessAt, undefined);
  assert.equal(f.data[key].review, 0);
  assert.deepEqual(f.data[key].reviewItems, []);
});

test("a partial object failure keeps unconfirmed reviews and a later successful check clears resolved items", async () => {
  const f = fixture();
  f.enabled.push(grant);
  for (const id of ["a", "b"]) {
    await f.bind(id);
    Object.assign(f.nodes.get(id), local);
    f.values.set(id, live(id, 2, remote));
  }
  const key = worker.resultKey(grant);
  await checkNow(f.chrome).reply;
  assert.deepEqual(f.data[key].reviewItems.map(({ id }) => id), ["a", "b"]);

  Object.assign(f.nodes.get("a"), base);
  f.nodes.get("b").title = "Another edit";
  f.objectHandler = (cmd) => cmd.object_id === "b" ? status(503) : status(200, f.values.get(cmd.object_id));
  f.time = 43;
  assert.deepEqual(await checkNow(f.chrome).reply, { ok: true });
  assert.equal(f.data[key].updated, 1);
  assert.equal(f.data[key].lastSuccessAt, 42);
  assert.deepEqual(f.data[key].reviewItems.map(({ id }) => id), ["b"]);
  assert.match(f.data[key].error, /서버에 연결/);

  f.objectHandler = null;
  Object.assign(f.nodes.get("b"), base);
  f.time = 44;
  assert.deepEqual(await checkNow(f.chrome).reply, { ok: true });
  assert.equal(f.data[key].lastSuccessAt, 44);
  assert.equal(f.data[key].review, 0);
  assert.deepEqual(f.data[key].reviewItems, []);
  assert.equal(f.data[key].error, undefined);
});

test("manual receive aborts if its inbox generation is reset before objects are checked", async () => {
  const f = fixture();
  f.enabled.push(grant);
  await f.bind("one");
  f.values.set("one", live("one", 2, remote));
  const fetching = Promise.withResolvers(), release = Promise.withResolvers();
  f.changesHandler = async () => {
    fetching.resolve();
    await release.promise;
    return status(200, page([change("one", 2)], 2));
  };
  const manual = checkNow(f.chrome);
  await fetching.promise;
  const key = inbox.storageKey(grant);
  const reset = f.locks.request(key, () => { delete f.data[key]; });
  release.resolve();
  await reset;
  assert.deepEqual(await manual.reply, { ok: false });
  assert.deepEqual(f.objects(), []);
  assert.equal(f.data[worker.resultKey(grant)], undefined);
});

test("extension worker imports sync-merkle.js cleanly without window or document", () => {
  const scripts = ["cloud-sync.js", "saved-tab-groups.js", "group-sync.js", "bookmark-follow-store.js", "group-follow-store.js",
    "sync-merkle.js", "sync-changes.js", "auto-sync-worker.js"];
  const context = vm.createContext({});
  for (const file of scripts) vm.runInContext(readFileSync(join(__dirname, extension, file), "utf8"), context, { filename: file });
  assert.equal(typeof context.NaruSyncMerkle.diff, "function");
  assert.equal(typeof context.NaruAutoSync.install, "function");
});

test("auto-sync worker uses Merkle unchanged fast-path while still checking shortcut_change_metadata, and guards has_more and 404", async () => {
  const f = fixture();
  f.enabled.push(grant);
  const key = inbox.storageKey(grant);
  const mKey = merkle.storageKey(grant);
  const gen = crypto.randomUUID();
  f.data[key] = { generation: gen, cursor: 5, seen: 5, rows: [] };

  const hashA = "a".repeat(64);
  const hashB = "b".repeat(64);
  const makeRoot = (hashHex, childHash, count) => ({
    prefix: "",
    hash_hex: hashHex,
    item_count: count,
    children: [{ prefix: "0", hash_hex: childHash, item_count: count }],
  });
  let currentRoot = makeRoot(hashA, "1".repeat(64), 1);

  f.merkleHandler = (cmd) => {
    if (cmd.operation === "merkle_root") return status(200, currentRoot);
    if (cmd.operation === "merkle_node" && cmd.prefix === "0") {
      return status(200, { prefix: "0", hash_hex: currentRoot.children[0].hash_hex, item_count: 1,
        children: [{ prefix: "00", hash_hex: "2".repeat(64), item_count: 1 }] });
    }
    if (cmd.operation === "merkle_node" && cmd.prefix === "00") {
      return status(200, { prefix: "00", hash_hex: "2".repeat(64), item_count: 1,
        children: [{ prefix: "000", hash_hex: "3".repeat(64), item_count: 1 }] });
    }
    if (cmd.operation === "merkle_leaves" && cmd.prefix === "000") {
      return status(200, { prefix: "000", leaves: [{ id: "one", version: 2, cursor: 6, deleted: false, content_sha256: "4".repeat(64) }] });
    }
    return status(404, null);
  };

  // Cycle 1: saved exists, cached is null -> bootstrap fallback calls changes once and saves minimal root snapshot
  await f.controller.check();
  assert.equal(f.data[mKey].rootHash, hashA);
  assert.equal(f.requests.filter((r) => r.operation === "changes").length, 1);

  // Cycle 2: identical root hash -> unchanged fast-path skips changes (0 calls) while still checking shortcut_change_metadata
  f.requests.length = 0;
  f.shortcutReply = status(200, { id: "naru-newtab-shortcuts-v1", version: 3, deleted: false });
  await f.controller.check();
  assert.deepEqual(f.requests.filter((r) => r.operation !== "list").map((r) => r.operation), ["merkle_root", "shortcut_change_metadata"]);
  assert.equal(f.data[key].shortcuts.version, 3);

  // Cycle 3: root changes and changes returns has_more:true -> Merkle cache must NOT advance, and next cycle skips Merkle
  currentRoot = makeRoot(hashB, "5".repeat(64), 1);
  f.changesHandler = (cmd) => cmd.after === 5
    ? status(200, { changes: [change("one", 6, "bookmark", 2)], next_cursor: 6, has_more: true })
    : status(200, { changes: [change("two", 7, "bookmark", 1)], next_cursor: 7, has_more: false });
  f.requests.length = 0;
  await f.controller.check();
  assert.equal(f.data[key].cursor, 6);
  assert.equal(f.data[key].hasMore, true);
  assert.equal(f.data[mKey].rootHash, hashA); // NOT updated while has_more === true

  // Cycle 4: previous.hasMore === true -> skips Merkle completely and resumes changes
  f.requests.length = 0;
  await f.controller.check();
  assert.equal(f.requests.some((r) => r.operation.startsWith("merkle_")), false);
  assert.equal(f.data[key].cursor, 7);
  assert.equal(f.data[key].hasMore, undefined);

  // Cycle 5: legacy 404 fallback completes without error
  f.merkleHandler = () => status(404, null);
  f.changesHandler = null;
  f.requests.length = 0;
  await f.controller.check();
  assert.equal(f.data[worker.resultKey(grant)].error, undefined);
  assert.equal(f.requests.filter((r) => r.operation === "changes").length, 1);
});
