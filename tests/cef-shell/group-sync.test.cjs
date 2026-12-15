"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const stg = require("../../cef-host/extension/saved-tab-groups.js");
const gs = require("../../cef-host/extension/group-sync.js");
const { Element, makeDoc } = require("./fake-dom.cjs");

const KIND = "naru_saved_tab_group_v1";
const token = "dev-1." + "A".repeat(43);
const SERVER = "https://sync.example.test";
const OBJECT = "naru-tabgroup-my-list";
const wire = (over = {}) => ({ kind: KIND, name: "읽을거리", title: "읽기", color: "blue", tabs: [{ url: "https://b.test/" }, { url: "https://a.test/" }], ...over });
const object = (id, version, value, deleted = false) => ({ id, version, cursor: version, deleted, value });
const reply = (status, body) => ({ ok: true, status, body });

function entry(id, over = {}) {
  const e = { v: 1, id, name: "읽을거리", title: "읽기", color: "blue", savedAt: 1, tabs: [{ url: "https://b.test/" }, { url: "https://a.test/" }], ...over };
  return [stg.PREFIX + id, e];
}

// Storage only: any use of tabs / tabGroups would throw, proving nothing is opened or read.
function storeChrome(initial = []) {
  const store = Object.fromEntries(initial);
  const sets = [];
  return {
    store, sets,
    storage: { local: {
      getKeys: async () => Object.keys(store),
      get: async (k) => Object.fromEntries((Array.isArray(k) ? k : [k]).filter((key) => key in store).map((key) => [key, store[key]])),
      set: async (o) => { sets.push(Object.keys(o)); Object.assign(store, o); },
      remove: async (k) => { delete store[k]; },
    } },
  };
}

// `list` answers tab_group_copies_list (default: an older server without the route, which is a 404).
function fakeServer(initial = {}, list = null) {
  const remotes = new Map(Object.entries(initial));
  const commands = [];
  const command = async (c) => {
    commands.push(c);
    if (c.operation === "tab_group_copies_list") return list ? list(c) : reply(404, {});
    const existing = remotes.get(c.object_id);
    if (c.operation === "object_get") return existing ? reply(200, existing) : reply(404, {});
    const version = existing?.version ?? 0;
    if (version !== c.body.expected_version) return reply(409, { current_version: version });
    if (c.operation === "object_delete") {
      const gone = object(c.object_id, version + 1, null, true);
      remotes.set(c.object_id, gone);
      return reply(200, gone);
    }
    const saved = object(c.object_id, version + 1, c.body.value);
    remotes.set(c.object_id, saved);
    return reply(200, saved);
  };
  return { remotes, commands, command, puts: () => commands.filter((c) => c.operation === "object_put"),
    deletes: () => commands.filter((c) => c.operation === "object_delete") };
}

test("wireValueOf accepts only the exact, bounded, safe shape and keeps order", () => {
  assert.deepEqual(stg.wireValueOf(wire()), wire());
  const bad = [
    wire({ kind: "other" }), wire({ extra: 1 }), wire({ name: " 공백 " }), wire({ name: "" }), wire({ name: "n".repeat(81) }),
    wire({ title: "t".repeat(201) }), wire({ color: "teal" }), wire({ tabs: [] }), wire({ tabs: "x" }),
    wire({ tabs: [{ url: "https://u:p@a.test/" }] }), wire({ tabs: [{ url: "chrome://settings" }] }),
    wire({ tabs: [{ url: "javascript:alert(1)" }] }), wire({ tabs: [{ url: "https://A.test" }] }),
    wire({ tabs: [{ url: "https://a.test/", extra: 1 }] }), wire({ tabs: [{ url: "https://a.test/" }, null] }),
    wire({ tabs: Array.from({ length: 101 }, (_, i) => ({ url: `https://a.test/${i}` })) }),
    wire({ tabs: Array.from({ length: 10 }, (_, i) => ({ url: `https://a.test/${"p".repeat(5000)}${i}` })) }),
    null, [], "x",
  ];
  for (const value of bad) assert.equal(stg.wireValueOf(value), null, JSON.stringify(value)?.slice(0, 60));
  const limit = Array.from({ length: 100 }, (_, i) => ({ url: `https://a.test/${i}` }));
  assert.equal(stg.wireValueOf(wire({ tabs: limit })).tabs.length, 100);
});

test("transfer IDs are readable, normalized, and live in a separate object namespace", () => {
  assert.equal(gs.transferIdOf("  My-List  "), "my-list");
  for (const bad of ["ab", "-abc", "abc-", "a b c", "한글", "a".repeat(41), "", null]) assert.throws(() => gs.transferIdOf(bad), /전송 ID/);
  const t = gs.targetOf({ endpoint: SERVER, account_id: "account", transfer_id: "my-list" });
  assert.deepEqual(t, { endpoint: SERVER, account_id: "account", object_id: OBJECT });
  assert.ok(gs.targetOf({ endpoint: SERVER, account_id: "account", transfer_id: "a".repeat(40) }).object_id.length <= 64);
  assert.throws(() => gs.targetOf({ endpoint: "http://sync.example.test", account_id: "account", transfer_id: "my-list" }));
});

test("read only accepts Naru tab group copies and refuses every other object", async () => {
  const server = fakeServer({
    mine: object("mine", 3, wire()),
    book: object("book", 1, { kind: "naru_bookmark_v1", title: "t", url: "https://a.test/" }),
    junk: object("junk", 1, { hello: "x" }),
    bad: object("bad", 1, wire({ tabs: [{ url: "file:///c:/x" }] })),
    gone: object("gone", 4, null, true),
  });
  const client = gs.createGroupSync(server.command);
  const t = (id) => ({ endpoint: SERVER, account_id: "account", object_id: id });
  assert.deepEqual(await client.read(t("mine"), token), { version: 3, deleted: false, group: wire() });
  assert.deepEqual(await client.read(t("none"), token), { version: 0, deleted: false, group: null });
  assert.deepEqual(await client.read(t("gone"), token), { version: 4, deleted: true, group: null });
  for (const id of ["book", "junk", "bad"]) await assert.rejects(client.read(t(id), token), GroupErr);
  await assert.rejects(client.read(t("mine"), "no-token"), /기기 토큰/);
});
function GroupErr(error) { return error instanceof gs.GroupError; }

test("upload plans: create / same / replace / restore, guarded by the previewed version, never retried", async () => {
  const server = fakeServer({ same: object("same", 2, wire()), other: object("other", 5, wire({ name: "다른" })), gone: object("gone", 7, null, true) });
  const client = gs.createGroupSync(server.command);
  const t = (id) => ({ endpoint: SERVER, account_id: "account", object_id: id });
  assert.equal((await client.previewUpload(t("fresh"), token, wire())).mode, "create");
  assert.equal((await client.previewUpload(t("same"), token, wire())).mode, "same");
  const replace = await client.previewUpload(t("other"), token, wire());
  assert.deepEqual([replace.mode, replace.version, replace.remote.name], ["replace", 5, "다른"]);
  assert.equal((await client.previewUpload(t("gone"), token, wire())).mode, "restore");
  assert.equal(server.puts().length, 0, "previews never write");

  await assert.rejects(client.commitUpload(t("same"), token, wire(), { mode: "same", version: 2 }), /올릴 변경/);
  const created = await client.commitUpload(t("fresh"), token, wire(), { mode: "create", version: 0 });
  assert.deepEqual(created, { ok: true, version: 1 });
  assert.deepEqual(server.puts()[0].body, { expected_version: 0, value: wire() });

  // Someone else changed the object after the preview: 409, nothing is overwritten or retried.
  server.remotes.set("other", object("other", 6, wire({ name: "제3" })));
  const before = server.puts().length;
  assert.deepEqual(await client.commitUpload(t("other"), token, wire(), { mode: "replace", version: 5 }), { ok: false, current: 6 });
  assert.equal(server.puts().length, before + 1);
  assert.equal(server.remotes.get("other").value.name, "제3");

  await assert.rejects(client.commitUpload(t("fresh"), token, wire({ tabs: [{ url: "chrome://x" }] }), { mode: "replace", version: 1 }), /올릴 수 없는/);
  const lying = gs.createGroupSync(async (c) => c.operation === "object_put" ? reply(200, object(c.object_id, 1, wire({ name: "다름" }))) : reply(404, {}));
  await assert.rejects(lying.commitUpload(t("x"), token, wire(), { mode: "create", version: 0 }), /확인할 수 없습니다/);
  const quota = gs.createGroupSync(async () => reply(413, {}));
  await assert.rejects(quota.commitUpload(t("x"), token, wire(), { mode: "create", version: 0 }), /크기 한도/);
});

test("saveImported: new group by content, duplicates by content, no overwrite, ordered, concurrent-safe", async () => {
  const chrome = storeChrome([entry("local-aaaa-1111", { name: "원본", savedAt: 5 })]);
  const first = await stg.saveImported(chrome, wire());
  assert.equal(first.ok, true);
  const saved = chrome.store[first.key];
  assert.deepEqual(saved.tabs, [{ url: "https://b.test/" }, { url: "https://a.test/" }]);
  assert.ok(stg.validEntry(first.key, saved));
  // Same content again (even after a different local ID was used): nothing written.
  const writes = chrome.sets.length;
  assert.deepEqual(await stg.saveImported(chrome, wire()), { ok: false, reason: "duplicate" });
  const copy = storeChrome([entry("someid-xxxx-2222")]);
  assert.deepEqual(await stg.saveImported(copy, wire()), { ok: false, reason: "duplicate" });
  assert.equal(chrome.sets.length, writes);
  assert.equal(copy.sets.length, 0);
  // Different tab order is different content.
  assert.equal((await stg.saveImported(chrome, wire({ tabs: [{ url: "https://a.test/" }, { url: "https://b.test/" }] }))).ok, true);
  // Existing local groups with other content stay exactly as they were.
  assert.equal(chrome.store[stg.PREFIX + "local-aaaa-1111"].savedAt, 5);
  // Two pages saving the same new group at once end up with one entry.
  const race = storeChrome();
  const results = await Promise.all([stg.saveImported(race, wire()), stg.saveImported(race, wire())]);
  assert.equal(Object.keys(race.store).length, 1);
  assert.ok(results.some((r) => r.ok));
  assert.equal((await stg.saveImported(chrome, wire({ tabs: [{ url: "https://u:p@a.test/" }] }))).reason, "invalid");
  assert.equal((await stg.saveImported({}, wire())).reason, "unsupported");
});

test("wireOf / wireProblem: stored groups beyond a transfer bound are flagged, not truncated", () => {
  const [, ok] = entry("local-aaaa-1111");
  assert.deepEqual(stg.wireOf(ok), wire());
  assert.equal(stg.wireProblem(ok), null);
  const [, long] = entry("local-bbbb-2222", { title: "t".repeat(201) });
  assert.equal(stg.wireProblem(long), "title");
  assert.equal(stg.wireOf(long), null);
});

// ---- Page behaviour with a tiny DOM ----
const IDS = ["sync-endpoint", "sync-account", "sync-token", "sync-group-id", "sync-group-select", "sync-group-refresh",
  "sync-group-local-summary", "sync-group-upload-preview", "sync-group-read", "sync-group-preview", "sync-group-preview-title",
  "sync-group-preview-meta", "sync-group-preview-urls", "sync-group-preview-note", "sync-group-confirm", "sync-group-cancel", "sync-group-status",
  "sync-group-find", "sync-group-found", "sync-group-found-more", "sync-group-found-summary", "sync-group-queue-upload", "sync-group-queue-delete",
  "sync-group-delete", "sync-group-delete-confirm", "sync-group-delete-note", "sync-group-delete-yes", "sync-group-delete-no"];

async function page({ server = fakeServer(), chrome = storeChrome(), outbox } = {}) {
  const doc = makeDoc();
  const els = Object.fromEntries(IDS.map((id) => [id, new Element("div", doc)]));
  doc.getElementById = (id) => els[id] || null;
  const win = { listeners: {}, addEventListener(name, fn) { (this.listeners[name] ||= []).push(fn); } };
  els["sync-endpoint"].value = SERVER;
  els["sync-account"].value = "account";
  els["sync-token"].value = token;
  els["sync-group-id"].value = "my-list";
  await gs.mount({ doc, win, api: { command: server.command }, chrome, outbox });
  const urls = () => els["sync-group-preview-urls"].children.map((li) => li.textContent);
  const status = () => els["sync-group-status"].textContent;
  const choose = async (key) => { els["sync-group-select"].value = key; await els["sync-group-select"].fire("change"); };
  return { els, win, server, chrome, urls, status, choose, click: (id) => els[id].click(), type: (id, value) => { els[id].value = value; return els[id].fire("input"); } };
}

test("an offline group uses a fresh snapshot, the previously reviewed version, and no extra network reads", async () => {
  let plan, readAgain, mode;
  const outbox = { invalidate() {}, async prepare(action, _source, readPlan) {
    mode = action; readAgain = readPlan; plan = await readPlan();
  } };
  const chosen = entry("local-aaaa-1111");
  const p = await page({ chrome:storeChrome([chosen]), outbox,
    server:fakeServer({[OBJECT]:object(OBJECT, 4, wire({name:"기존 사본"}))}) });
  await p.choose(chosen[0]);
  await p.click("sync-group-queue-upload");
  assert.equal(plan.expected_version, 0);
  assert.deepEqual(plan.value, wire());
  assert.equal(plan.scope, "tab_group");
  assert.deepEqual(p.server.commands, []);
  await p.click("sync-group-upload-preview");
  await p.click("sync-group-queue-upload");
  assert.equal(plan.expected_version, 4);
  assert.match(plan.change, /기존 사본/);
  p.chrome.store[chosen[0]].title = "바뀐 제목";
  await assert.rejects(readAgain(), /바뀌었습니다/);
  await p.click("sync-group-read");
  await p.click("sync-group-queue-delete");
  assert.equal(mode, "delete");
  assert.equal(plan.expected_version, 4);
  assert.equal(plan.value.name, "기존 사본");
  await p.type("sync-group-id", "unseen");
  await assert.rejects(readAgain(), /먼저/);
  assert.deepEqual(p.server.commands.map(x=>x.operation), ["object_get", "object_get"]);
});

test("upload page: nothing is sent until a click, the preview lists every URL, only confirm writes", async () => {
  const [key] = entry("local-aaaa-1111");
  const p = await page({ chrome: storeChrome([entry("local-aaaa-1111")]) });
  assert.equal(p.server.commands.length, 0, "no automatic contact on load");
  assert.equal(p.els["sync-group-upload-preview"].disabled, true);
  await p.choose(key);
  assert.equal(p.els["sync-group-upload-preview"].disabled, false);
  assert.equal(p.server.commands.length, 0);
  await p.click("sync-group-upload-preview");
  assert.deepEqual(p.server.commands.map((c) => c.operation), ["object_get"]);
  assert.equal(p.els["sync-group-preview"].hidden, false);
  assert.deepEqual(p.urls(), ["https://b.test/", "https://a.test/"]);
  assert.match(p.els["sync-group-preview-meta"].textContent, /읽을거리.*파랑.*탭 2개.*my-list/);
  assert.equal(p.els["sync-group-confirm"].textContent, "서버에 올리기");
  assert.equal(p.server.puts().length, 0);
  await p.click("sync-group-confirm");
  assert.equal(p.server.puts().length, 1);
  assert.equal(p.server.puts()[0].object_id, OBJECT);
  assert.deepEqual(p.server.puts()[0].body, { expected_version: 0, value: wire() });
  assert.equal(p.els["sync-group-preview"].hidden, true);
  assert.match(p.status(), /서버에 올렸습니다/);
});

test("upload preview goes stale when server, account, token, transfer ID or selection changes", async () => {
  const [a] = entry("local-aaaa-1111");
  const [b] = entry("local-bbbb-2222", { name: "둘째" });
  for (const [id, value] of [["sync-endpoint", "https://other.example.test"], ["sync-account", "other"],
    ["sync-token", "dev-2." + "B".repeat(43)], ["sync-group-id", "other-list"]]) {
    const p = await page({ chrome: storeChrome([entry("local-aaaa-1111"), entry("local-bbbb-2222", { name: "둘째" })]) });
    await p.choose(a);
    await p.click("sync-group-upload-preview");
    assert.equal(p.els["sync-group-preview"].hidden, false);
    await p.type(id, value);
    assert.equal(p.els["sync-group-preview"].hidden, true, id);
    assert.equal(p.els["sync-group-confirm"].disabled, true, id);
    await p.click("sync-group-confirm");
    assert.equal(p.server.puts().length, 0, id);
  }
  const p = await page({ chrome: storeChrome([entry("local-aaaa-1111"), entry("local-bbbb-2222", { name: "둘째" })]) });
  await p.choose(a);
  await p.click("sync-group-upload-preview");
  await p.choose(b);
  assert.equal(p.els["sync-group-preview"].hidden, true);
  await p.click("sync-group-confirm");
  assert.equal(p.server.puts().length, 0);
});

test("upload is refused when the chosen local group changed after the preview", async () => {
  const [key] = entry("local-aaaa-1111");
  const chrome = storeChrome([entry("local-aaaa-1111")]);
  const p = await page({ chrome });
  await p.choose(key);
  await p.click("sync-group-upload-preview");
  chrome.store[key] = { ...chrome.store[key], tabs: [{ url: "https://changed.test/" }] };
  await p.click("sync-group-confirm");
  assert.equal(p.server.puts().length, 0);
  assert.match(p.status(), /바뀌어 올리지 않았습니다/);
});

test("editing the account while confirmation rereads the group prevents a write", async () => {
  const source = entry("local-aaaa-1111");
  const chrome = storeChrome([source]);
  const p = await page({ chrome });
  await p.choose(source[0]);
  await p.click("sync-group-upload-preview");
  let entered, resume;
  const reading = new Promise(resolve => { entered = resolve; });
  const paused = new Promise(resolve => { resume = resolve; });
  const getKeys = chrome.storage.local.getKeys;
  chrome.storage.local.getKeys = async () => { entered(); await paused; return getKeys(); };
  const sending = p.click("sync-group-confirm");
  await reading;
  p.els["sync-account"].value = "different-account";
  await p.els["sync-account"].fire("input");
  resume();
  await sending;
  assert.equal(p.server.puts().length, 0);
  const receiver = storeChrome();
  assert.equal((await stg.saveImported(receiver, wire(), () => false)).reason, "stale");
  assert.equal(receiver.sets.length, 0);
});

test("existing objects: other kinds are never overwritten, differing tab groups need an explicit replace, same is a no-op", async () => {
  const [key] = entry("local-aaaa-1111");
  const mk = (remote) => page({ chrome: storeChrome([entry("local-aaaa-1111")]), server: fakeServer({ [OBJECT]: remote }) });
  let p = await mk(object(OBJECT, 2, { kind: "naru_bookmark_v1", title: "t", url: "https://a.test/" }));
  await p.choose(key);
  await p.click("sync-group-upload-preview");
  assert.equal(p.els["sync-group-preview"].hidden, true);
  assert.match(p.status(), /다른 객체/);
  assert.equal(p.server.puts().length, 0);

  p = await mk(object(OBJECT, 2, wire()));
  await p.choose(key);
  await p.click("sync-group-upload-preview");
  assert.equal(p.els["sync-group-confirm"].disabled, true);
  assert.match(p.els["sync-group-preview-note"].textContent, /이미 같은 내용/);

  p = await mk(object(OBJECT, 2, wire({ name: "다른 기기 것" })));
  await p.choose(key);
  await p.click("sync-group-upload-preview");
  assert.equal(p.els["sync-group-confirm"].textContent, "서버 사본 교체");
  assert.match(p.els["sync-group-preview-note"].textContent, /다른 기기 것.*교체.*합치지 않/);
  // The server moves on before the user confirms: conflict, nothing overwritten, no retry.
  p.server.remotes.set(OBJECT, object(OBJECT, 3, wire({ name: "제3" })));
  await p.click("sync-group-confirm");
  assert.equal(p.server.puts().length, 1);
  assert.equal(p.server.remotes.get(OBJECT).value.name, "제3");
  assert.match(p.status(), /현재 버전 3.*올리지 않았습니다/);
});

test("receive page: explicit read, preview, confirm saves a new local group and opens nothing", async () => {
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) });
  const chrome = storeChrome([entry("local-aaaa-1111", { name: "기존", tabs: [{ url: "https://old.test/" }] })]);
  const p = await page({ server, chrome });
  assert.equal(server.commands.length, 0);
  await p.click("sync-group-read");
  assert.deepEqual(server.commands.map((c) => c.operation), ["object_get"]);
  assert.deepEqual(p.urls(), ["https://b.test/", "https://a.test/"]);
  assert.equal(p.els["sync-group-confirm"].textContent, "이 기기에 저장");
  assert.equal(chrome.sets.length, 0, "preview saves nothing");
  await p.click("sync-group-confirm");
  assert.equal(chrome.sets.length, 1);
  const added = Object.keys(chrome.store).filter((k) => k !== stg.PREFIX + "local-aaaa-1111");
  assert.equal(added.length, 1);
  assert.deepEqual(chrome.store[added[0]].tabs, [{ url: "https://b.test/" }, { url: "https://a.test/" }]);
  assert.equal(chrome.store[stg.PREFIX + "local-aaaa-1111"].name, "기존");
  assert.equal(server.puts().length, 0, "receiving never writes to the server");
  assert.match(p.status(), /탭은 열지 않았습니다/);
  // Reading the same copy again: duplicate by content, confirm is disabled and nothing more is saved.
  await p.click("sync-group-read");
  assert.equal(p.els["sync-group-confirm"].disabled, true);
  assert.match(p.els["sync-group-preview-note"].textContent, /이미 있어/);
  await p.click("sync-group-confirm");
  assert.equal(chrome.sets.length, 1);
});

test("receive refuses missing, deleted and foreign objects and a stale preview", async () => {
  let p = await page();
  await p.click("sync-group-read");
  assert.equal(p.els["sync-group-preview"].hidden, true);
  assert.match(p.status(), /올라온 탭 그룹이 없습니다/);

  p = await page({ server: fakeServer({ [OBJECT]: object(OBJECT, 3, null, true) }) });
  await p.click("sync-group-read");
  assert.match(p.status(), /삭제되었습니다/);

  p = await page({ server: fakeServer({ [OBJECT]: object(OBJECT, 3, { kind: "naru_bookmark_folder_v1", title: "f", children: [] }) }) });
  await p.click("sync-group-read");
  assert.equal(p.els["sync-group-preview"].hidden, true);
  assert.match(p.status(), /다른 객체/);

  p = await page({ server: fakeServer({ [OBJECT]: object(OBJECT, 3, wire()) }) });
  await p.click("sync-group-read");
  await p.type("sync-group-id", "another-list");
  await p.click("sync-group-confirm");
  assert.equal(p.chrome.sets.length, 0);
  assert.equal(Object.keys(p.chrome.store).length, 0);
});

// ---- Discovery of the server's saved groups (explicit, metadata only) ----
const found = (id, over = {}) => ({ id, title: "읽을거리", color: "blue", tab_count: 2, version: 3, ...over });
const listing = (copies, next) => reply(200, { copies, ...(next ? { next_after: next } : {}) });
const deferred = () => { let resolve; const promise = new Promise((r) => { resolve = r; }); return { promise, resolve }; };

test("listGroups sends one fixed, bodiless request and accepts only an ordered metadata-only page", async () => {
  const sent = [];
  const answer = (body, status = 200) => gs.createGroupSync(async (c) => { sent.push(c); return reply(status, body); });
  const server = { endpoint: SERVER, account_id: "account" };
  const page = await answer({ copies: [found("alpha-list"), found("beta-list", { color: "grey", tab_count: 100 })], next_after: "beta-list" }).listGroups(server, token);
  assert.deepEqual(sent[0], { type: "naru_device_request", endpoint: SERVER, account_id: "account", token, operation: "tab_group_copies_list" });
  assert.deepEqual(page, {
    copies: [{ id: "alpha-list", title: "읽을거리", color: "blue", tabCount: 2, version: 3 }, { id: "beta-list", title: "읽을거리", color: "grey", tabCount: 100, version: 3 }],
    next: "beta-list",
  });
  await answer({ copies: [] }).listGroups(server, token, "beta-list");
  assert.equal(sent[1].object_id, "beta-list");
  assert.deepEqual((await answer({ copies: [] }).listGroups(server, token)), { copies: [], next: null });

  const many = Array.from({ length: 51 }, (_, i) => found(`g${String(i).padStart(2, "0")}`));
  const bad = [
    { copies: [found("beta-list"), found("alpha-list")] }, { copies: [found("alpha-list"), found("alpha-list")] },
    { copies: [found("alpha-list", { url: "https://leak.test/" })] }, { copies: [{ id: "alpha-list", title: "t", color: "blue", tab_count: 2, version: 3, tabs: [] }] },
    { copies: [found("alpha-list", { color: "teal" })] }, { copies: [found("alpha-list", { color: "constructor" })] },
    { copies: [found("alpha-list", { tab_count: 0 })] }, { copies: [found("alpha-list", { tab_count: 101 })] }, { copies: [found("alpha-list", { tab_count: 1.5 })] },
    { copies: [found("alpha-list", { version: 0 })] }, { copies: [found("alpha-list", { title: "  " })] }, { copies: [found("alpha-list", { title: "t".repeat(81) })] },
    { copies: [found("ab")] }, { copies: [found("Alpha-List")] }, { copies: [found("alpha-list", { id: "-alpha" })] },
    { copies: [found("alpha-list")], next_after: "other-list" }, { copies: [], next_after: "alpha-list" }, { copies: many },
    { copies: [found("alpha-list")], extra: 1 }, { copies: "x" }, { items: [] }, [], null, "x",
  ];
  for (const body of bad) await assert.rejects(answer(body).listGroups(server, token), GroupErr, JSON.stringify(body)?.slice(0, 60));
  // The page must continue strictly after the requested cursor.
  await assert.rejects(answer({ copies: [found("alpha-list")] }).listGroups(server, token, "alpha-list"), GroupErr);

  // An older server (404) is reported as "not supported"; other statuses keep their usual messages.
  await assert.rejects(answer({}, 404).listGroups(server, token), /지원하지 않습니다.*직접 입력/);
  await assert.rejects(answer({}, 403).listGroups(server, token), /기기 토큰/);
  await assert.rejects(answer({}, 500).listGroups(server, token), /처리하지 못했습니다/);
  await assert.rejects(gs.createGroupSync(async () => ({ ok: false })).listGroups(server, token), /연결하지 못했습니다/);
  const before = sent.length;
  await assert.rejects(answer({ copies: [] }).listGroups(server, "no-token"), /기기 토큰/);
  await assert.rejects(answer({ copies: [] }).listGroups(server, token, "../objects/x"), GroupErr);
  assert.equal(sent.length, before, "invalid input never reaches the network");
});

test("find page: nothing is sent until the click, the list shows metadata only, choosing fills only the transfer ID", async () => {
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) }, () => listing([found("alpha-list", { version: 7 }), found("my-list", { title: "<b>굵게</b>", color: "orange", tab_count: 5 })]));
  const chrome = storeChrome();
  const p = await page({ server, chrome });
  assert.equal(server.commands.length, 0, "no automatic contact on load");
  assert.equal(p.els["sync-group-find"].disabled, false);
  assert.equal(p.els["sync-group-found"].children.length, 0);
  assert.equal(p.els["sync-group-found-more"].hidden, true);
  await p.click("sync-group-find");
  assert.deepEqual(server.commands.map((c) => c.operation), ["tab_group_copies_list"]);
  const items = p.els["sync-group-found"].children;
  assert.equal(items.length, 2);
  assert.equal(items[0].textContent, "읽을거리 · 파랑 · 탭 2개 · 전송 ID alpha-list · 버전 7");
  assert.equal(items[1].textContent, "<b>굵게</b> · 주황 · 탭 5개 · 전송 ID my-list · 버전 3");
  assert.ok(items.every((b) => b.tagName === "BUTTON" && b.type === "button" &&b.attributes["aria-pressed"] !== undefined));
  assert.equal(items[1].attributes["aria-pressed"], "true", "the typed ID is shown as chosen");
  assert.match(p.els["sync-group-found-summary"].textContent, /저장 그룹 2개/);
  assert.ok(!JSON.stringify(items.map((b) => b.textContent)).includes("https://"));

  // Choosing fills the transfer ID and nothing else: no read, no save, no tabs.
  await items[0].click();
  assert.equal(p.els["sync-group-id"].value, "alpha-list");
  assert.equal(items[0].attributes["aria-pressed"], "true");
  assert.equal(items[1].attributes["aria-pressed"], "false");
  assert.deepEqual(server.commands.map((c) => c.operation), ["tab_group_copies_list"]);
  assert.equal(chrome.sets.length, 0);
  assert.equal(p.els["sync-group-preview"].hidden, true);
  // Reading stays a separate, explicit action on the chosen ID.
  await p.click("sync-group-read");
  assert.equal(server.commands.at(-1).object_id, "naru-tabgroup-alpha-list");
  // Disabled without valid connection details.
  await p.type("sync-token", "bad");
  assert.equal(p.els["sync-group-find"].disabled, true);
});

test("find page pages with 더 보기 and keeps one ordered list", async () => {
  const ids = (from, to) => Array.from({ length: to - from }, (_, i) => found(`g${String(from + i).padStart(2, "0")}`));
  const server = fakeServer({}, (c) => c.object_id === "g49" ? listing(ids(50, 52)) : listing(ids(0, 50), "g49"));
  const p = await page({ server });
  await p.click("sync-group-find");
  assert.equal(p.els["sync-group-found"].children.length, 50);
  assert.equal(p.els["sync-group-found-more"].hidden, false);
  assert.match(p.els["sync-group-found-summary"].textContent, /50개 · 더 있음/);
  await p.click("sync-group-found-more");
  assert.equal(server.commands.at(-1).object_id, "g49");
  assert.equal(p.els["sync-group-found"].children.length, 52);
  assert.equal(p.els["sync-group-found-more"].hidden, true);
  assert.deepEqual(p.els["sync-group-found"].children.map((b) => b.attributes["data-transfer-id"]).slice(48), ["g48", "g49", "g50", "g51"]);
  assert.deepEqual(server.commands.map((c) => c.operation), Array(2).fill("tab_group_copies_list"));
});

test("a reply that arrives after the server, account or token changed is ignored, as is a changed connection", async () => {
  for (const [id, value] of [["sync-endpoint", "https://other.example.test"], ["sync-account", "other"], ["sync-token", "dev-2." + "B".repeat(43)]]) {
    const gate = deferred();
    const p = await page({ server: fakeServer({}, () => gate.promise) });
    const inFlight = p.click("sync-group-find");
    assert.equal(p.server.commands.length, 1);
    await p.type(id, value);
    gate.resolve(listing([found("alpha-list")]));
    await inFlight;
    assert.equal(p.els["sync-group-found"].children.length, 0, id);
    assert.match(p.els["sync-group-found-summary"].textContent, /반영하지 않았습니다/, id);
    assert.equal(p.els["sync-group-found-summary"].attributes["data-error"], "");
    assert.equal(p.els["sync-group-find"].disabled, false, id);
  }
  // A page-2 reply for an old list is dropped too and the whole list is gone.
  const first = listing([found("alpha-list")], "alpha-list");
  const gate = deferred();
  const p = await page({ server: fakeServer({}, (c) => c.object_id ? gate.promise : first) });
  await p.click("sync-group-find");
  assert.equal(p.els["sync-group-found-more"].hidden, false);
  const more = p.click("sync-group-found-more");
  await p.type("sync-token", "dev-3." + "C".repeat(43));
  gate.resolve(listing([found("beta-list")]));
  await more;
  assert.equal(p.els["sync-group-found"].children.length, 0);
  assert.equal(p.els["sync-group-found-more"].hidden, true);

  // A connection change (remembered connection used, profile switched) clears the list; the transfer ID does not.
  const q = await page({ server: fakeServer({}, () => listing([found("alpha-list")])) });
  await q.click("sync-group-find");
  await q.type("sync-group-id", "typed-id");
  assert.equal(q.els["sync-group-found"].children.length, 1, "the list is account-wide, not per transfer ID");
  for (const fn of q.win.listeners["naru-sync-connection-changed"]) fn();
  assert.equal(q.els["sync-group-found"].children.length, 0);
  assert.match(q.els["sync-group-found-summary"].textContent, /버튼을 눌러/);
  // Reloaded from history (pagehide, then pageshow): no list survives.
  await q.click("sync-group-find");
  for (const fn of q.win.listeners.pagehide) fn();
  for (const fn of q.win.listeners.pageshow) fn();
  assert.equal(q.els["sync-group-found"].children.length, 0);
});

test("an older server (404) only disables discovery: the manual transfer ID keeps working", async () => {
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) });
  const chrome = storeChrome();
  const p = await page({ server, chrome });
  await p.click("sync-group-find");
  assert.match(p.els["sync-group-found-summary"].textContent, /지원하지 않습니다.*직접 입력/);
  assert.equal(p.els["sync-group-found-summary"].attributes["data-error"], "");
  assert.equal(p.els["sync-group-found"].children.length, 0);
  assert.equal(p.els["sync-group-find"].disabled, false, "the user may try again");
  assert.equal(p.status(), "");
  await p.click("sync-group-read");
  assert.equal(p.els["sync-group-preview"].hidden, false);
  assert.deepEqual(p.urls(), ["https://b.test/", "https://a.test/"]);
  await p.click("sync-group-confirm");
  assert.equal(chrome.sets.length, 1);
  assert.equal(server.puts().length, 0);
  // Other failures are shown on the list's own note and clear it.
  const denied = await page({ server: fakeServer({}, () => reply(403, {})) });
  await denied.click("sync-group-find");
  assert.match(denied.els["sync-group-found-summary"].textContent, /기기 토큰/);
  const empty = await page({ server: fakeServer({}, () => listing([])) });
  await empty.click("sync-group-find");
  assert.match(empty.els["sync-group-found-summary"].textContent, /올라온 저장 그룹이 없습니다/);
});

test("listing and choosing honor a pending preview: only a changed transfer ID cancels it", async () => {
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) }, () => listing([found("my-list"), found("other-list")]));
  const chrome = storeChrome();
  const p = await page({ server, chrome });
  await p.click("sync-group-read");
  const note = p.status();
  assert.equal(p.els["sync-group-preview"].hidden, false);
  await p.click("sync-group-find");
  assert.equal(p.els["sync-group-preview"].hidden, false, "listing leaves the preview alone");
  assert.equal(p.status(), note, "and its status line");
  assert.equal(p.els["sync-group-confirm"].disabled, false);
  await p.els["sync-group-found"].children[0].click(); // same ID as typed: nothing changes
  assert.equal(p.els["sync-group-preview"].hidden, false);
  assert.equal(p.els["sync-group-confirm"].disabled, false);
  await p.els["sync-group-found"].children[1].click();
  assert.equal(p.els["sync-group-id"].value, "other-list");
  assert.equal(p.els["sync-group-preview"].hidden, true);
  assert.equal(p.els["sync-group-confirm"].disabled, true);
  await p.click("sync-group-confirm");
  assert.equal(chrome.sets.length, 0);
  assert.equal(server.puts().length, 0);
  assert.deepEqual(server.commands.map((c) => c.operation), ["object_get", "tab_group_copies_list"]);
});

test("cloud-sync.html offers the Korean action and an accessible list for the page script", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../../cef-host/extension/cloud-sync.html"), "utf8");
  for (const id of ["sync-group-find", "sync-group-found", "sync-group-found-more", "sync-group-found-summary"]) assert.match(html, new RegExp(`id="${id}"`), id);
  assert.match(html, /id="sync-group-find"[^>]*>서버의 저장 그룹 찾기</);
  assert.match(html, /id="sync-group-found"[^>]*role="group"[^>]*aria-label="[^"]+"/);
  assert.match(html, /id="sync-group-found-summary"[^>]*aria-live="polite"/);
});

test("server copy delete: separate confirmation, one CAS delete, local data untouched, list invalidated", async () => {
  const local = entry("local-aaaa-1111", { name: "기존", tabs: [{ url: "https://old.test/" }] });
  const chrome = storeChrome([local]);
  const snapshot = JSON.stringify(chrome.store);
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) }, () => listing([found("my-list")]));
  const p = await page({ server, chrome });
  assert.equal(p.els["sync-group-delete"].hidden, true, "no delete without a preview");
  await p.click("sync-group-find");
  assert.equal(p.els["sync-group-found"].children.length, 1);
  await p.click("sync-group-read");
  assert.equal(p.els["sync-group-delete"].hidden, false);
  await p.click("sync-group-delete");
  assert.equal(server.deletes().length, 0, "the first click only asks");
  assert.equal(p.els["sync-group-delete-confirm"].hidden, false);
  assert.match(p.els["sync-group-delete-note"].textContent, /읽을거리.*탭 2개.*my-list.*버전 4/);
  // Cancelling sends nothing and keeps the preview.
  await p.click("sync-group-delete-no");
  assert.equal(p.els["sync-group-delete-confirm"].hidden, true);
  assert.equal(p.els["sync-group-preview"].hidden, false);
  assert.equal(server.deletes().length, 0);
  await p.click("sync-group-delete");
  await p.click("sync-group-delete-yes");
  assert.deepEqual(server.deletes().map((c) => [c.object_id, c.body]), [[OBJECT, { expected_version: 4 }]]);
  assert.equal(server.remotes.get(OBJECT).deleted, true);
  assert.equal(p.els["sync-group-preview"].hidden, true);
  assert.equal(p.els["sync-group-found"].children.length, 0, "listing is invalidated");
  assert.match(p.status(), /삭제했습니다.*버전 5/);
  assert.equal(JSON.stringify(chrome.store), snapshot);
  assert.equal(chrome.sets.length, 0);
  assert.equal(server.puts().length, 0);
});

test("server copy delete: conflict or server error never retries or replaces, and forces a fresh read", async () => {
  const chrome = storeChrome();
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) });
  const p = await page({ server, chrome });
  await p.click("sync-group-read");
  await p.click("sync-group-delete");
  server.remotes.set(OBJECT, object(OBJECT, 5, wire({ name: "제5" })));
  await p.click("sync-group-delete-yes");
  assert.equal(server.deletes().length, 1);
  assert.equal(server.remotes.get(OBJECT).value.name, "제5");
  assert.match(p.status(), /현재 버전 5.*삭제하지 않았습니다/);
  assert.equal(p.els["sync-group-delete"].hidden, true, "no stale delete is offered");
  await p.click("sync-group-delete-yes");
  assert.equal(server.deletes().length, 1, "no silent retry");
  assert.equal(chrome.sets.length, 0);

  for (const status of [403, 500]) {
    const failing = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) });
    const base = failing.command;
    const q = await page({ server: { ...failing, command: async (c) => c.operation === "object_delete" ? reply(status, {}) : base(c) }, chrome: storeChrome([entry("local-aaaa-1111")]) });
    await q.click("sync-group-read");
    await q.click("sync-group-delete");
    await q.click("sync-group-delete-yes");
    assert.equal(failing.remotes.get(OBJECT).version, 4);
    assert.equal(q.els["sync-group-status"].attributes["data-error"], "");
    assert.equal(q.chrome.sets.length, 0);
    assert.equal(Object.keys(q.chrome.store).length, 1);
  }
});

test("server copy delete is refused for other kinds and tombstones, and goes stale on any change", async () => {
  const client = gs.createGroupSync(fakeServer().command);
  const t = { endpoint: SERVER, account_id: "account", object_id: OBJECT };
  await assert.rejects(client.deleteCopy(t, token, 0), GroupErr);
  await assert.rejects(client.deleteCopy(t, "no-token", 3), /기기 토큰/);
  const wrongKind = await page({ server: fakeServer({ [OBJECT]: object(OBJECT, 2, { kind: "naru_bookmark_v1", title: "t", url: "https://a.test/" }) }) });
  await wrongKind.click("sync-group-read");
  assert.equal(wrongKind.els["sync-group-delete"].hidden, true);
  const gone = await page({ server: fakeServer({ [OBJECT]: object(OBJECT, 2, null, true) }) });
  await gone.click("sync-group-read");
  assert.equal(gone.els["sync-group-delete"].hidden, true);
  assert.equal(gone.server.deletes().length, 0);

  for (const [id, value] of [["sync-endpoint", "https://other.example.test"], ["sync-account", "other"],
    ["sync-token", "dev-2." + "B".repeat(43)], ["sync-group-id", "other-list"]]) {
    const p = await page({ server: fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) }) });
    await p.click("sync-group-read");
    await p.click("sync-group-delete");
    await p.type(id, value);
    assert.equal(p.els["sync-group-delete-confirm"].hidden, true, id);
    assert.equal(p.els["sync-group-delete-yes"].disabled, true, id);
    await p.click("sync-group-delete-yes");
    assert.equal(p.server.deletes().length, 0, id);
  }
  // An edit while the delete is in flight: the outcome is not applied to the new inputs.
  const gate = deferred();
  const server = fakeServer({ [OBJECT]: object(OBJECT, 4, wire()) });
  const base = server.command;
  const p = await page({ server: { ...server, command: async (c) => { if (c.operation !== "object_delete") return base(c); const r = await base(c); await gate.promise; return r; } } });
  await p.click("sync-group-read");
  await p.click("sync-group-delete");
  const sending = p.click("sync-group-delete-yes");
  await p.type("sync-account", "other");
  gate.resolve();
  await sending;
  assert.match(p.status(), /결과를 반영하지 않았습니다/);
  assert.equal(p.els["sync-group-delete"].hidden, true);
});

test("cloud-sync.html has accessible Korean delete controls and well-formed attributes", () => {
  const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../../cef-host/extension/cloud-sync.html"), "utf8");
  for (const id of ["sync-group-delete", "sync-group-delete-confirm", "sync-group-delete-note", "sync-group-delete-yes", "sync-group-delete-no"]) assert.match(html, new RegExp(`id="${id}"`), id);
  assert.match(html, /id="sync-group-delete-confirm"[^>]*role="group"[^>]*aria-labelledby="sync-group-delete-title"/);
  assert.match(html, /id="sync-group-delete-yes"[^>]*>서버 사본 삭제 확인</);
  assert.doesNotMatch(html, /"[^"\s>]*"(?=[a-z-]+=")/, "attributes are separated by spaces");
});

test("the token is never stored and pagehide drops the preview", async () => {
  const chrome = storeChrome([entry("local-aaaa-1111")]);
  const p = await page({ chrome, server: fakeServer({ [OBJECT]: object(OBJECT, 1, wire()) }) });
  await p.click("sync-group-read");
  assert.equal(p.els["sync-group-preview"].hidden, false);
  for (const fn of p.win.listeners.pagehide) fn();
  await p.els["sync-group-confirm"].click();
  assert.equal(chrome.sets.length, 0);
  assert.ok(!JSON.stringify(chrome.store).includes("AAAA"));
});
