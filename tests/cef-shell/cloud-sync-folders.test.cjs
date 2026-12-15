"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const sync = require("../../cef-host/extension/cloud-sync.js");
const D = require("./fake-dom.cjs");

const token = "test-device." + "A".repeat(43);
const FOLDER = "naru_bookmark_folder_v1";
const target = (object_id = "notes") => sync.targetOf({
  endpoint: "https://sync.example.test", account_id: "account", object_id,
});
const previous = { kind: "naru_bookmark_v1", title: "Earlier", url: "https://example.test/earlier" };
const local = { kind: "naru_bookmark_v1", title: "Local", url: "https://example.test/local" };
const object = (id, version, value) => ({ id, version, cursor: version, deleted: false, value });
const reply = (status, body) => ({ ok: true, status, body });
const bm = (title, url) => ({ type: "bookmark", title, url });
const fd = (title, ...children) => ({ type: "folder", title, children });
const folderValue = (title, ...children) => ({ kind: FOLDER, title, children });

// A small in-memory bookmark tree with chrome.bookmarks-like create/remove.
function fakeBookmarks({ failCreateAt = 0, failRemove = false } = {}) {
  let next = 10;
  const bar = { id: "1", title: "북마크바", folderType: "bookmarks-bar", children: [] };
  const root = { id: "0", title: "", children: [bar] };
  const parents = new Map();
  const find = (id, node = root) => {
    if (node.id === id) return node;
    for (const child of node.children || []) {
      const hit = find(id, child);
      if (hit) return hit;
    }
    return null;
  };
  const log = { created: [], removed: [] };
  let calls = 0;
  return {
    bar, log,
    getTree: async () => [root],
    create: async (details) => {
      calls += 1;
      if (calls === failCreateAt) throw new Error("create failed");
      const parent = find(details.parentId);
      const node = { id: String(next++), title: details.title, ...(details.url ? { url: details.url } : { children: [] }) };
      parent.children.push(node);
      parents.set(node.id, parent);
      log.created.push(node.id);
      return node;
    },
    remove: async (id) => {
      if (failRemove) throw new Error("remove failed");
      const parent = parents.get(id);
      parent.children = parent.children.filter((child) => child.id !== id);
      log.removed.push(id);
    },
  };
}
const titles = (node) => (node.children || []).map((child) => child.children ? [child.title, titles(child)] : child.title);

test("a local folder becomes a bounded ordered tree and unsupported addresses are skipped", () => {
  const node = { id: "5", title: "읽을거리", children: [
    { id: "6", title: "B", url: "https://example.test/b" },
    { id: "7", title: "하위", children: [{ id: "8", title: "A", url: "https://example.test/a" }] },
    { id: "9", title: "bad", url: "javascript:alert(1)" },
    { id: "10", title: "creds", url: "https://u:p@example.test/" },
  ] };
  const built = sync.folderFromNode(node);
  assert.equal(built.skipped, 2);
  assert.deepEqual(built.value, folderValue("읽을거리", bm("B", "https://example.test/b"),
    fd("하위", bm("A", "https://example.test/a"))));
  assert.equal(sync.describeFolder(built.value), "폴더 1개 · 북마크 2개");
});

test("folder limits reject instead of silently truncating", () => {
  const link = (index) => ({ title: `n${index}`, url: `https://example.test/${index}` });
  assert.throws(() => sync.folderFromNode({ title: "빈", children: [{ title: "x", url: "javascript:1" }] }), /북마크가 없습니다/);
  assert.throws(() => sync.folderFromNode({ title: "많음", children: Array.from({ length: 201 }, (_, i) => link(i)) }), /200개/);
  assert.equal(sync.folderFromNode({ title: "한도", children: Array.from({ length: 200 }, (_, i) => link(i)) }).value.children.length, 200);
  let deep = { title: "leaf", children: [link(1)] };
  for (let level = 0; level < 5; level += 1) deep = { title: `d${level}`, children: [deep] };
  assert.throws(() => sync.folderFromNode(deep), /5단계/);
  assert.throws(() => sync.folderFromNode({ title: "t".repeat(513), children: [link(1)] }), /512자/);
  const heavy = Array.from({ length: 10 }, (_, i) => ({ title: "가".repeat(400), url: `https://example.test/${"p".repeat(3000)}${i}` }));
  assert.throws(() => sync.folderFromNode({ title: "큼", children: heavy }), /40KB/);
  assert.throws(() => sync.folderValueOf({ kind: FOLDER, title: "x", children: [{ type: "script", title: "y" }] }));
  assert.throws(() => sync.folderValueOf({ kind: FOLDER, title: "x", children: [bm("y", "file:///C:/")] }));
});

test("folder upload keeps revision semantics, shows conflict, and does not cross object kinds", async () => {
  const commands = [];
  const remotes = new Map();
  const client = sync.createSync(async (command) => {
    commands.push(command);
    const existing = remotes.get(command.object_id);
    if (command.operation === "object_get") return existing ? reply(200, existing) : reply(404, {});
    const version = existing?.version ?? 0;
    if (version !== command.body.expected_version) return reply(409, { current_version: version });
    const saved = object(command.object_id, version + 1, command.body.value);
    remotes.set(command.object_id, saved);
    return reply(200, saved);
  });
  const mine = folderValue("내 폴더", bm("A", "https://example.test/a"), fd("하위", bm("B", "https://example.test/b")));
  const theirs = folderValue("다른 기기", bm("C", "https://example.test/c"));
  const t = target("folders");
  assert.equal((await client.read(t, token)).version, 0);
  assert.equal(await client.uploadFolder(t, token, mine), true);
  assert.deepEqual(commands[1].body, { expected_version: 0, value: mine });
  assert.deepEqual(client.recordFor(t).remote.folder, mine);

  remotes.set("folders", object("folders", 2, theirs));
  assert.equal(await client.uploadFolder(t, token, mine), false);
  assert.equal(client.recordFor(t).conflict.current, 2);
  assert.deepEqual(remotes.get("folders").value, theirs);
  await assert.rejects(client.uploadFolder(t, token, mine), /객체 ID/);
  assert.deepEqual((await client.read(t, token)).folder, theirs);
  assert.equal(commands.length, 4, "no blind retry after a conflict");

  // A bookmark object is never overwritten by a folder, nor a folder by a bookmark.
  remotes.set("single", object("single", 1, previous));
  await client.read(target("single"), token);
  await assert.rejects(client.uploadFolder(target("single"), token, mine), /북마크 사본/);
  remotes.set("folders2", object("folders2", 1, mine));
  await client.read(target("folders2"), token);
  await assert.rejects(client.upload(target("folders2"), token, local), /폴더 사본/);
  assert.equal(commands.filter((c) => c.operation === "object_put").length, 2);

  // A server value outside the limits is refused, not partially shown.
  remotes.set("big", object("big", 1, folderValue("x", ...Array.from({ length: 201 }, (_, i) => bm("b", `https://example.test/${i}`)))));
  await assert.rejects(client.read(target("big"), token), /200개/);
  assert.equal(client.recordFor(target("big")).remote, null);
});

test("folder import merges, skips duplicates, and keeps the bar order", async () => {
  const api = fakeBookmarks();
  api.bar.children.push({ id: "2", title: "읽을거리", children: [{ id: "3", title: "A", url: "https://example.test/a" }] });
  const value = folderValue("읽을거리", bm("A", "https://example.test/a"), bm("B", "https://example.test/b"),
    fd("하위", bm("C", "https://example.test/c")), bm("B", "https://example.test/b"));
  assert.deepEqual(await sync.importFolder(api, value), { folders: 1, bookmarks: 2 });
  assert.deepEqual(titles(api.bar), [["읽을거리", ["A", "B", ["하위", ["C"]]]]]);
  assert.deepEqual(await sync.importFolder(api, value), { folders: 0, bookmarks: 0 });
  assert.deepEqual(api.log.removed, []);
});

test("a failed import removes only what it created and reports leftovers honestly", async () => {
  const value = folderValue("새 폴더", bm("A", "https://example.test/a"),
    fd("하위", bm("B", "https://example.test/b"), bm("C", "https://example.test/c")));
  const keep = { id: "2", title: "기존", url: "https://example.test/keep" };
  const api = fakeBookmarks({ failCreateAt: 5 });
  api.bar.children.push(keep);
  await assert.rejects(sync.importFolder(api, value), /되돌렸고 기존 북마크는 그대로/);
  assert.deepEqual(api.bar.children, [keep]);
  assert.equal(api.log.removed.length, 4);
  assert.deepEqual(api.log.removed, [...api.log.created].reverse(), "children are removed before their folders");

  const stuck = fakeBookmarks({ failCreateAt: 3, failRemove: true });
  await assert.rejects(sync.importFolder(stuck, value), /2개를 되돌리지 못했습니다/);

  const invalid = fakeBookmarks();
  await assert.rejects(sync.importFolder(invalid, folderValue("x", bm("y", "javascript:1"))));
  assert.deepEqual(invalid.log.created, []);
});

test("the folder controls upload a selected folder and import a server folder on demand", async () => {
  const doc = D.makeDoc();
  const ids = [
    "endpoint", "account", "object", "token", "bookmarks", "upload", "read", "save",
    "local-address", "remote-summary", "remote-address", "conflict", "conflict-note", "status",
    "folders", "folder-summary", "folder-upload", "folder-import",
    "copies-list", "copies", "copies-more", "copies-summary",
    "delete", "delete-confirm", "delete-note", "delete-yes", "delete-no",
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, doc.createElement("div")]));
  doc.getElementById = (id) => nodes[id.slice("sync-".length)];
  for (const name of ["bookmarks", "folders"]) {
    Object.defineProperty(nodes[name], "firstChild", { get: () => nodes[name].children[0] });
  }
  const api = fakeBookmarks();
  api.bar.children.push({ id: "2", title: "연구", children: [
    { id: "3", title: "A", url: "https://example.test/a" },
    { id: "4", title: "bad", url: "javascript:alert(1)" },
  ] });
  const commands = [];
  let stored = null;
  await sync.mount({
    doc,
    win: D.fakeWin(),
    api: { command: async (body) => {
      commands.push(body);
      if (body.operation === "object_get") return stored ? reply(200, stored) : reply(404, {});
      stored = object("folders", (stored?.version ?? 0) + 1, body.body.value);
      return reply(200, stored);
    } },
    bookmarksApi: api,
  });
  assert.deepEqual(commands, []);
  assert.equal(nodes.folders.children.length, 3, "placeholder, bookmark bar, and one nested folder");
  assert.equal(nodes["folder-upload"].disabled, true);
  nodes.endpoint.value = target().endpoint;
  nodes.account.value = "account";
  nodes.object.value = "folders";
  nodes.token.value = token;
  await nodes.token.fire("input");
  await nodes.read.click();
  nodes.folders.value = "1";
  await nodes.folders.fire("change");
  assert.match(nodes["folder-summary"].textContent, /북마크 1개 · 지원하지 않는 주소 1개/);
  assert.equal(nodes["folder-import"].disabled, true);
  await nodes["folder-upload"].click();
  assert.deepEqual(commands.at(-1).body, {
    expected_version: 0,
    value: folderValue("연구", bm("A", "https://example.test/a")),
  });
  assert.equal(nodes["folder-upload"].disabled, true, "identical to the server copy");
  assert.match(nodes["folder-summary"].textContent, /서버 폴더와 같습니다/);
  assert.equal(nodes["folder-import"].disabled, false);
  assert.equal(nodes.upload.disabled, true, "a bookmark cannot replace a folder object");
  await nodes["folder-import"].click();
  assert.match(nodes.status.textContent, /이미 모두 있습니다|추가했습니다/);
  assert.equal(nodes.status.textContent.includes(token), false);
});
