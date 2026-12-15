"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const sync = require("../../cef-host/extension/cloud-sync.js");
const D = require("./fake-dom.cjs");

const token = "test-device." + "A".repeat(43);
const target = (object_id = "notes") => sync.targetOf({
  endpoint: "https://sync.example.test",
  account_id: "account",
  object_id,
});
const previous = { kind: "naru_bookmark_v1", title: "Earlier", url: "https://example.test/earlier" };
const local = { kind: "naru_bookmark_v1", title: "Local", url: "https://example.test/local" };
const otherDevice = { kind: "naru_bookmark_v1", title: "Elsewhere", url: "https://example.test/remote" };
const object = (id, version, value) => ({ id, version, cursor: version, deleted: false, value });
const reply = (status, body) => ({ ok: true, status, body });

test("only an explicit HTTPS or development loopback origin is accepted", () => {
  for (const endpoint of [
    "http://localhost:48730", "http://127.0.0.1:48730",
    "http://[::1]:48730", "https://sync.example.test",
  ]) {
    assert.equal(sync.targetOf({ ...target(), endpoint }).endpoint, endpoint);
  }
  for (const endpoint of [
    "http://sync.example.test", "http://localhost.example.test", "https://a:b@example.test",
    "https://example.test/path", "https://example.test/?key=data", "https://example.test#token",
    "https://example.test/?", "file:///C:/", "",
  ]) {
    assert.throws(() => sync.targetOf({ ...target(), endpoint }));
  }
  assert.throws(() => sync.targetOf({ ...target(), object_id: "path/escape" }));
});

test("version conflicts preserve both copies and only a new ID permits another upload", async () => {
  const commands = [];
  const remotes = new Map([["notes", object("notes", 1, previous)]]);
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

  assert.deepEqual((await client.read(target(), token)).bookmark, previous);
  assert.deepEqual(commands[0], { type: "naru_device_request", ...target(), token, operation: "object_get" });

  remotes.set("notes", object("notes", 2, otherDevice));
  assert.equal(await client.upload(target(), token, local), false);
  assert.deepEqual(commands[1].body, { expected_version: 1, value: local });
  assert.equal(client.recordFor(target()).conflict.current, 2);
  assert.deepEqual(remotes.get("notes").value, otherDevice);
  assert.deepEqual((await client.read(target(), token)).bookmark, otherDevice);
  await assert.rejects(client.upload(target(), token, local), /객체 ID/);
  assert.equal(commands.length, 3, "no blind retry, even after reading the newer version");
  assert.equal(await client.upload(target("notes-local"), token, local), true);
  assert.equal(commands[3].body.expected_version, 0);
  assert.deepEqual(remotes.get("notes-local").value, local);
  assert.deepEqual(remotes.get("notes").value, otherDevice);
});

test("the screen sends selected data only, saves a remote bookmark on demand, and clears the token", async () => {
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
  Object.defineProperty(nodes.bookmarks, "firstChild", { get: () => nodes.bookmarks.children[0] });
  Object.defineProperty(nodes.folders, "firstChild", { get: () => nodes.folders.children[0] });
  const win = D.fakeWin();
  const bar = { id: "1", folderType: "bookmarks-bar", children: [
    { title: local.title, url: local.url },
    { title: "<script>", url: "javascript:alert(1)" },
    { title: "URL credentials", url: "https://user:pass@example.test/" },
  ] };
  const created = [];
  const commands = [];
  const remote = object("notes", 1, otherDevice);
  await sync.mount({
    doc,
    win,
    api: { command: async (body) => {
      commands.push(body);
      return body.operation === "object_get"
        ? reply(200, remote) : reply(200, object("notes", 2, body.body.value));
    } },
    bookmarksApi: {
      getTree: async () => [{ children: [bar] }],
      create: async (bookmark) => { created.push(bookmark); bar.children.push(bookmark); },
    },
  });
  assert.deepEqual(commands, []);
  assert.equal(nodes.bookmarks.children.length, 2);
  nodes.endpoint.value = target().endpoint;
  nodes.account.value = target().account_id;
  nodes.object.value = target().object_id;
  nodes.token.value = token;
  await nodes.token.fire("input");
  await nodes.read.click();
  assert.deepEqual(created, []);
  await nodes.save.click();
  await nodes.save.click();
  assert.deepEqual(created, [{ parentId: "1", title: otherDevice.title, url: otherDevice.url }]);
  nodes.bookmarks.value = "0";
  await nodes.bookmarks.fire("change");
  await nodes.upload.click();
  assert.deepEqual(commands[1].body, { expected_version: 1, value: local });
  assert.equal(nodes.status.textContent.includes(token), false);
  win.listeners.pagehide[0]();
  assert.equal(nodes.token.value, "");
});
