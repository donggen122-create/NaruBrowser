"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const sync = require("../../cef-host/extension/cloud-sync.js");
const D = require("./fake-dom.cjs");

const token = "test-device." + "A".repeat(43);
const KEY = sync.CONNECTION_KEY;
const ENDPOINT = "https://sync.example.test";
const flush = () => new Promise((resolve) => setImmediate(resolve));

function fakeStorage(initial = {}, { hold = null, fail = false } = {}) {
  const data = { ...initial };
  const calls = [];
  return {
    data, calls,
    get: async (key) => { calls.push(["get", key]); if (fail) throw new Error("boom"); if (hold) await hold(); return key in data ? { [key]: data[key] } : {}; },
    set: async (items) => { calls.push(["set", items]); if (fail) throw new Error("boom"); Object.assign(data, JSON.parse(JSON.stringify(items))); },
    remove: async (key) => { calls.push(["remove", key]); if (fail) throw new Error("boom"); delete data[key]; },
  };
}

async function openPage(storageApi, { withControls = true } = {}) {
  const doc = D.makeDoc();
  const ids = [
    "endpoint", "account", "object", "token", "bookmarks", "upload", "read", "save",
    "local-address", "remote-summary", "remote-address", "conflict", "conflict-note", "status",
    "folders", "folder-summary", "folder-upload", "folder-import",
    "copies-list", "copies", "copies-more", "copies-summary",
    "delete", "delete-confirm", "delete-note", "delete-yes", "delete-no",
    ...(withControls ? ["remember", "remember-consent", "remember-save", "remember-use", "remember-forget", "remember-summary"] : []),
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, doc.createElement("div")]));
  nodes.object.value = "naru-bookmark"; // default shown by cloud-sync.html
  doc.getElementById = (id) => nodes[id.slice("sync-".length)];
  for (const name of ["bookmarks", "folders", "copies"]) {
    Object.defineProperty(nodes[name], "firstChild", { get: () => nodes[name].children[0] });
  }
  const commands = [];
  const bar = { id: "1", title: "북마크바", folderType: "bookmarks-bar", children: [] };
  const bookmarksApi = { getTree: async () => [{ id: "0", title: "", children: [bar] }], create: async () => {}, remove: async () => {} };
  const api = { command: async (cmd) => { commands.push(cmd); return { ok: true, status: 404, body: {} }; } };
  const loaded = sync.mount({ doc, win: D.fakeWin(), api, bookmarksApi, storageApi });
  await loaded;
  await flush();
  const type = async (name, value) => { nodes[name].value = value; await nodes[name].fire("input"); };
  return { nodes, commands, type };
}

test("controls stay hidden and manual flows work without a storage area", async () => {
  const page = await openPage(undefined);
  assert.equal(page.nodes.remember.hidden, true);
  await page.type("endpoint", ENDPOINT);
  await page.type("account", "account");
  await page.type("token", token);
  assert.equal(page.nodes.read.disabled, false);
  await page.nodes.read.click();
  assert.equal(page.commands.length, 1);
  const storage = fakeStorage();
  const bare = await openPage(storage, { withControls: false });
  assert.equal(bare.commands.length, 0);
  assert.deepEqual(storage.calls, [], "a page without the controls never touches storage");
});

test("remembering needs consent and stores only the origin and account id", async () => {
  const storage = fakeStorage();
  const page = await openPage(storage);
  const { nodes } = page;
  assert.equal(nodes.remember.hidden, false);
  assert.match(nodes["remember-summary"].textContent, /저장된 연결이 없습니다/);
  assert.equal(nodes["remember-forget"].disabled, true);
  await page.type("endpoint", ENDPOINT);
  await page.type("account", "account");
  await page.type("object", "secret-object");
  await page.type("token", token);
  assert.equal(nodes["remember-save"].disabled, true, "no consent yet");
  nodes["remember-consent"].checked = true;
  await nodes["remember-consent"].fire("change");
  assert.equal(nodes["remember-save"].disabled, false);
  await nodes["remember-save"].click();
  assert.deepEqual(storage.data, { [KEY]: { endpoint: ENDPOINT, account_id: "account" } });
  assert.equal(JSON.stringify(storage.data).includes("secret-object") || JSON.stringify(storage.data).includes("test-device"), false);
  assert.equal(nodes["remember-consent"].checked, false, "consent is per save");
  assert.equal(page.commands.length, 0, "no HTTP request");
  assert.match(nodes["remember-summary"].textContent, /sync\.example\.test · 계정 account/);

  // Invalid input is rejected without writing.
  await page.type("endpoint", "http://remote.example.test");
  nodes["remember-consent"].checked = true;
  await nodes["remember-consent"].fire("change");
  assert.equal(nodes["remember-save"].disabled, true);
  assert.equal(storage.calls.filter((call) => call[0] === "set").length, 1);
});

test("using the saved connection clears the token, previews and confirmations, and sends nothing", async () => {
  const storage = fakeStorage({ [KEY]: { endpoint: ENDPOINT, account_id: "account" } });
  const page = await openPage(storage);
  const { nodes } = page;
  assert.equal(nodes["remember-use"].disabled, false);
  await page.type("endpoint", ENDPOINT);
  await page.type("account", "account");
  await page.type("object", "obj");
  await page.type("token", token);
  await nodes.read.click();
  assert.equal(page.commands.length, 1);
  nodes["remember-consent"].checked = false;
  await page.type("account", "other");
  await page.type("token", token);
  await nodes["remember-use"].click();
  assert.equal(nodes.endpoint.value, ENDPOINT);
  assert.equal(nodes.account.value, "account");
  assert.equal(nodes.object.value, "obj", "the object id is not part of the saved connection");
  assert.equal(nodes.token.value, "");
  assert.equal(nodes["delete-confirm"].hidden, true);
  assert.equal(nodes.read.disabled, true, "a token is needed again");
  assert.equal(page.commands.length, 1, "no automatic request");
  assert.match(nodes["remote-summary"].textContent, /서버에서 읽어온 사본이 여기에 표시됩니다/);
});

test("forgetting removes the entry; invalid or unreadable storage is handled", async () => {
  const storage = fakeStorage({ [KEY]: { endpoint: ENDPOINT, account_id: "account" } });
  const page = await openPage(storage);
  await page.nodes["remember-forget"].click();
  assert.deepEqual(storage.data, {});
  assert.equal(page.nodes["remember-use"].disabled, true);
  assert.equal(page.nodes["remember-forget"].disabled, true);

  for (const bad of [
    { endpoint: "http://remote.example.test", account_id: "account" },
    { endpoint: ENDPOINT + "/path", account_id: "account" },
    { endpoint: ENDPOINT, account_id: "bad id" },
    { endpoint: ENDPOINT },
    { endpoint: ENDPOINT, account_id: "account", token: "unexpected" },
    "text", null, [],
  ]) {
    const store = fakeStorage({ [KEY]: bad });
    const stale = await openPage(store);
    assert.match(stale.nodes["remember-summary"].textContent, /올바르지 않아/, JSON.stringify(bad));
    assert.equal(stale.nodes["remember-use"].disabled, true);
    assert.equal(stale.nodes["remember-forget"].disabled, false, "the bad entry can be removed");
    await stale.nodes["remember-forget"].click();
    assert.deepEqual(store.data, {});
  }

  const broken = await openPage(fakeStorage({}, { fail: true }));
  assert.match(broken.nodes["remember-summary"].textContent, /확인하지 못했습니다/);
  assert.equal(broken.nodes["remember-use"].disabled, true);
  await broken.type("endpoint", ENDPOINT);
  await broken.type("account", "account");
  await broken.type("token", token);
  assert.equal(broken.nodes.read.disabled, false, "manual flow still works");
  broken.nodes["remember-consent"].checked = true;
  await broken.nodes["remember-consent"].fire("change");
  await broken.nodes["remember-save"].click();
  assert.equal(broken.nodes.status.attributes["data-error"], "");
  assert.match(broken.nodes.status.textContent, /처리하지 못했습니다/);
});

test("a stored value that changed or an edit during the read is not applied late", async () => {
  let release;
  let gate = null;
  const storage = fakeStorage({ [KEY]: { endpoint: ENDPOINT, account_id: "account" } }, { hold: () => gate });
  const page = await openPage(storage);
  const { nodes } = page;
  await page.type("endpoint", "https://other.example.test");
  await page.type("account", "mine");
  await page.type("token", token);
  gate = new Promise((resolve) => { release = resolve; });
  const pending = nodes["remember-use"].click();
  await flush();
  assert.equal(nodes["remember-use"].disabled, true, "storage operations do not overlap");
  await page.type("account", "typed-meanwhile");
  release();
  await pending;
  gate = null;
  assert.equal(nodes.account.value, "typed-meanwhile");
  assert.equal(nodes.endpoint.value, "https://other.example.test");
  assert.match(nodes.status.textContent, /결과는 화면에 반영하지 않았습니다/);

  // Another tab changed the stored value to something invalid: it is re-checked on use.
  storage.data[KEY] = { endpoint: "ftp://x", account_id: "a" };
  await nodes["remember-use"].click();
  assert.equal(nodes.status.attributes["data-error"], "");
  assert.equal(nodes.endpoint.value, "https://other.example.test");
  assert.equal(nodes["remember-use"].disabled, true);
});
