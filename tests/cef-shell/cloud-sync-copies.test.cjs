"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const sync = require("../../cef-host/extension/cloud-sync.js");
const D = require("./fake-dom.cjs");

const token = "test-device." + "A".repeat(43);
const KIND = "naru_bookmark_v1";
const FOLDER = "naru_bookmark_folder_v1";
const ENDPOINT = "https://sync.example.test";
const reply = (status, body) => ({ ok: true, status, body });
const live = (id, version, value) => ({ id, version, cursor: version, deleted: false, value });
const bookmark = (title) => ({ kind: KIND, title, url: `https://example.test/${encodeURIComponent(title)}` });
const folder = (title) => ({
  kind: FOLDER, title,
  children: [{ type: "bookmark", title: "안", url: "https://example.test/in" }],
});
const server = () => sync.serverOf({ endpoint: ENDPOINT, account_id: "account" });
const target = (object_id) => sync.targetOf({ endpoint: ENDPOINT, account_id: "account", object_id });

// An in-memory server speaking the same contract as the Naru server and the native operations.
function fakeServer(objects = new Map(), { hold = () => null } = {}) {
  const log = [];
  const handler = async (cmd) => {
    log.push(cmd);
    await hold(cmd);
    if (cmd.operation === "bookmark_copies_list") {
      const all = [...objects.values()]
        .filter((o) => !o.deleted && [KIND, FOLDER].includes(o.value?.kind))
        .sort((a, b) => (a.id < b.id ? -1 : 1))
        .filter((o) => !cmd.object_id || o.id > cmd.object_id);
      const page = all.slice(0, 50);
      return reply(200, {
        copies: page.map((o) => ({ id: o.id, version: o.version, kind: o.value.kind === FOLDER ? "folder" : "bookmark", title: o.value.title })),
        ...(all.length > 50 ? { next_after: page.at(-1).id } : {}),
      });
    }
    if (cmd.operation === "object_get") {
      const found = objects.get(cmd.object_id);
      return found ? reply(200, found) : reply(404, { error: "not_found" });
    }
    if (cmd.operation === "object_delete") {
      const current = objects.get(cmd.object_id);
      const version = current?.version ?? 0;
      if (version !== cmd.body.expected_version) return reply(409, { error: "version_conflict", current_version: version });
      if (current.deleted) return reply(200, current);
      const tombstone = { id: cmd.object_id, version: version + 1, cursor: version + 1, deleted: true };
      objects.set(cmd.object_id, tombstone);
      return reply(200, tombstone);
    }
    throw new Error(`unexpected operation ${cmd.operation}`);
  };
  return { handler, log, objects, deletes: () => log.filter((c) => c.operation === "object_delete") };
}

function fakeBookmarks() {
  const bar = { id: "1", title: "북마크바", folderType: "bookmarks-bar", children: [{ id: "2", title: "기존", url: "https://example.test/keep" }] };
  const root = { id: "0", title: "", children: [bar] };
  const calls = { getTree: 0, create: 0, remove: 0, other: 0 };
  return {
    bar, calls,
    getTree: async () => { calls.getTree += 1; return [root]; },
    create: async () => { calls.create += 1; },
    remove: async () => { calls.remove += 1; },
    update: async () => { calls.other += 1; },
    move: async () => { calls.other += 1; },
  };
}

async function openPage(command) {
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
  for (const name of ["bookmarks", "folders", "copies"]) {
    Object.defineProperty(nodes[name], "firstChild", { get: () => nodes[name].children[0] });
  }
  const bookmarksApi = fakeBookmarks();
  await sync.mount({ doc, win: D.fakeWin(), api: { command }, bookmarksApi });
  const fill = async (object = "c00") => {
    nodes.endpoint.value = ENDPOINT;
    nodes.account.value = "account";
    nodes.object.value = object;
    nodes.token.value = token;
    await nodes.token.fire("input");
  };
  const items = () => nodes.copies.children.map((item) => item.attributes["data-copy-id"]);
  return { nodes, bookmarksApi, fill, items };
}

const manyObjects = () => {
  const objects = new Map();
  for (let index = 0; index <= 50; index += 1) {
    const id = `c${String(index).padStart(2, "0")}`;
    objects.set(id, live(id, 1, bookmark(`제목 ${index}`)));
  }
  objects.set("f1", live("f1", 3, folder("폴더")));
  objects.set("note", live("note", 1, { kind: "other", title: "비공개" }));
  objects.set("gone", { id: "gone", version: 2, cursor: 2, deleted: true });
  return objects;
};

test("copy pages are validated, keep ids ascending, and never read values or records", async () => {
  const fake = fakeServer(manyObjects());
  const client = sync.createSync(fake.handler);
  const first = await client.listCopies(server(), token);
  assert.equal(first.copies.length, 50);
  assert.equal(first.next, "c49");
  assert.deepEqual(fake.log[0], { type: "naru_device_request", endpoint: ENDPOINT, account_id: "account", token, operation: "bookmark_copies_list" });
  assert.equal("body" in fake.log[0] || "object_id" in fake.log[0], false);
  const second = await client.listCopies(server(), token, first.next);
  assert.deepEqual(second.copies.map((copy) => copy.id), ["c50", "f1"]);
  assert.equal(second.next, null);
  assert.equal(fake.log[1].object_id, "c49");
  assert.equal(JSON.stringify([first, second]).includes("example.test"), false);
  assert.equal(client.recordFor(target("c00")).remote, null, "listing does not read any object");

  const serve = (body, status = 200) => sync.createSync(async () => reply(status, body)).listCopies(server(), token, "b");
  const copy = (id, over = {}) => ({ id, version: 1, kind: "bookmark", title: "t", ...over });
  await assert.rejects(serve({ copies: [copy("c"), copy("d")], next_after: "c" }), /사본 목록/);
  await assert.rejects(serve({ copies: [copy("d"), copy("c")] }), /사본 목록/, "descending");
  await assert.rejects(serve({ copies: [copy("a")] }), /사본 목록/, "not after the cursor");
  await assert.rejects(serve({ copies: [copy("c"), copy("c")] }), /사본 목록/, "duplicate");
  await assert.rejects(serve({ copies: [copy("c", { kind: "other" })] }), /사본 목록/);
  await assert.rejects(serve({ copies: [copy("c", { version: 0 })] }), /사본 목록/);
  await assert.rejects(serve({ copies: [copy("bad id")] }), /사본 목록/);
  await assert.rejects(serve({ copies: [], next_after: "c" }), /사본 목록/, "next without a copy");
  await assert.rejects(serve({ copies: Array.from({ length: 51 }, (_, i) => copy(`c${String(i).padStart(2, "0")}`)) }), /사본 목록/);
  await assert.rejects(serve({}, 404), /지원하지 않습니다/);
  await assert.rejects(serve({}, 403), /기기 토큰/);
  await assert.rejects(client.listCopies(server(), "not-a-token"), /기기 토큰/);
  assert.equal(fake.log.length, 2, "invalid input never reaches the server");
});

test("delete is conditional on the read version and never retried", async () => {
  const objects = new Map([["a", live("a", 2, bookmark("가"))], ["f", live("f", 5, folder("폴더"))], ["u", live("u", 1, { kind: "other" })]]);
  const fake = fakeServer(objects);
  const client = sync.createSync(fake.handler);
  await assert.rejects(client.deleteCopy(target("a"), token), /먼저 서버 사본을 읽으세요/);
  assert.equal(fake.log.length, 0);

  await client.read(target("a"), token);
  assert.deepEqual(await client.deleteCopy(target("a"), token), { deleted: true, current: 3 });
  assert.deepEqual(fake.deletes()[0], { type: "naru_device_request", endpoint: ENDPOINT, account_id: "account", object_id: "a", token, operation: "object_delete", body: { expected_version: 2 } });
  assert.equal(client.recordFor(target("a")).remote.deleted, true);
  await assert.rejects(client.deleteCopy(target("a"), token), /먼저 서버 사본을 읽으세요/, "a tombstone is not deletable");

  // A stale version conflicts, forgets the cached copy, and deletes nothing.
  await client.read(target("f"), token);
  objects.set("f", live("f", 6, folder("바뀐 폴더")));
  assert.deepEqual(await client.deleteCopy(target("f"), token), { deleted: false, current: 6 });
  assert.equal(client.recordFor(target("f")).remote, null);
  assert.equal(objects.get("f").deleted, false);
  await assert.rejects(client.deleteCopy(target("f"), token), /먼저 서버 사본을 읽으세요/);

  // Unsupported object types are never deletable from here.
  await assert.rejects(client.read(target("u"), token), /나루 북마크 또는 폴더/);
  await assert.rejects(client.deleteCopy(target("u"), token), /먼저 서버 사본을 읽으세요/);

  // An unreadable reply is ambiguous: forget the copy, say so, send nothing again.
  let sent = 0;
  const flaky = sync.createSync(async (cmd) => {
    if (cmd.operation === "object_get") return reply(200, live("a", 4, bookmark("가")));
    sent += 1;
    return { ok: false };
  });
  await flaky.read(target("a"), token);
  await assert.rejects(flaky.deleteCopy(target("a"), token), /삭제 결과를 확인하지 못했습니다/);
  assert.equal(sent, 1);
  assert.equal(flaky.recordFor(target("a")).remote, null);

  for (const answer of [reply(500, {}), reply(200, live("a", 5, bookmark("가"))), reply(200, { id: "a", version: 9, deleted: true }), reply(200, null)]) {
    const odd = sync.createSync(async (cmd) => (cmd.operation === "object_get" ? reply(200, live("a", 4, bookmark("가"))) : answer));
    await odd.read(target("a"), token);
    await assert.rejects(odd.deleteCopy(target("a"), token), /삭제 결과를 확인하지 못했습니다/);
    assert.equal(odd.recordFor(target("a")).remote, null);
  }
  const denied = sync.createSync(async (cmd) => (cmd.operation === "object_get" ? reply(200, live("a", 4, bookmark("가"))) : reply(403, {})));
  await denied.read(target("a"), token);
  await assert.rejects(denied.deleteCopy(target("a"), token), /기기 토큰/);
});

test("the page asks the server only when a button is pressed and fills the object id from a chosen copy", async () => {
  const fake = fakeServer(manyObjects());
  const page = await openPage(fake.handler);
  const { nodes } = page;
  assert.equal(fake.log.length, 0, "no request on load");
  assert.equal(nodes["copies-list"].disabled, true);
  await page.fill();
  nodes.endpoint.value = ENDPOINT;
  await nodes.object.fire("input");
  nodes.account.value = "account2";
  await nodes.account.fire("input");
  assert.equal(nodes.token.value, "", "changing the account clears the token");
  assert.equal(nodes["copies-list"].disabled, true, "the list needs a valid device token");
  nodes.account.value = "account";
  nodes.token.value = token;
  await nodes.token.fire("input");
  assert.equal(nodes["copies-list"].disabled, false);
  assert.equal(nodes.delete.disabled, true);
  assert.equal(nodes["delete-confirm"].hidden, true);
  assert.equal(fake.log.length, 0, "typing and credential changes never ask the server");

  await nodes["copies-list"].click();
  assert.equal(fake.log.length, 1);
  assert.equal(page.items().length, 50);
  assert.deepEqual(page.items().slice(0, 3), ["c00", "c01", "c02"]);
  assert.match(nodes.copies.children[0].textContent, /제목 0 · 북마크 · ID c00 · 버전 1/);
  assert.equal(nodes["copies-more"].hidden, false);
  assert.equal(page.items().includes("note") || page.items().includes("gone"), false);
  assert.equal(fake.log.some((cmd) => cmd.operation === "object_get"), false, "no value was read");

  await nodes["copies-more"].click();
  assert.equal(fake.log.at(-1).object_id, "c49");
  assert.deepEqual(page.items().slice(48), ["c48", "c49", "c50", "f1"]);
  assert.equal(nodes["copies-more"].hidden, true);
  assert.match(nodes["copies-summary"].textContent, /서버 사본 52개/);
  const f1 = nodes.copies.children.at(-1);
  assert.match(f1.textContent, /폴더 · 폴더 · ID f1 · 버전 3/);

  const before = fake.log.length;
  await f1.click();
  assert.equal(nodes.object.value, "f1");
  assert.equal(fake.log.length, before, "choosing a copy does not read or change anything");
  assert.equal(nodes.delete.disabled, true, "nothing to delete until the copy is read");
  assert.equal(nodes.read.disabled, false);

  // The list is for finding names only: local bookmarks were never touched.
  assert.deepEqual(page.bookmarksApi.calls, { getTree: 1, create: 0, remove: 0, other: 0 });
});

test("a server copy is deleted only after reading it live and confirming by name", async () => {
  const fake = fakeServer(manyObjects());
  const page = await openPage(fake.handler);
  const { nodes } = page;
  await page.fill("c07");
  await nodes["copies-list"].click();
  await nodes.copies.children[7].click();
  assert.equal(nodes.object.value, "c07");
  await nodes.read.click();
  assert.equal(nodes.delete.disabled, false);
  const afterRead = fake.log.length;

  await nodes.delete.click();
  assert.equal(fake.deletes().length, 0, "the first click only asks");
  assert.equal(nodes["delete-confirm"].hidden, false);
  assert.match(nodes["delete-note"].textContent, /제목 7/);
  assert.match(nodes["delete-note"].textContent, /c07/);
  assert.match(nodes["delete-note"].textContent, /이 기기의 북마크는 바뀌지 않으며/);
  assert.equal(fake.log.length, afterRead);

  await nodes["delete-no"].click();
  assert.equal(nodes["delete-confirm"].hidden, true);
  assert.equal(fake.deletes().length, 0);
  assert.equal(fake.objects.get("c07").deleted, false);
  await nodes["delete-yes"].click();
  assert.equal(fake.deletes().length, 0, "a hidden confirmation cannot be triggered");
  assert.equal(nodes.status.attributes["data-error"], "");

  await nodes.delete.click();
  await nodes["delete-yes"].click();
  assert.deepEqual(fake.deletes().map((cmd) => [cmd.object_id, cmd.body]), [["c07", { expected_version: 1 }]]);
  assert.equal(fake.objects.get("c07").deleted, true);
  assert.equal(nodes["delete-confirm"].hidden, true);
  assert.equal(nodes.delete.disabled, true);
  assert.match(nodes["remote-summary"].textContent, /삭제된 사본/);
  assert.match(nodes.status.textContent, /서버 사본을 삭제했습니다/);
  assert.equal(page.items().length, 0, "the old list is dropped after a change");
  assert.equal(nodes.token.value, token);
  assert.equal(nodes.status.textContent.includes(token), false);
  assert.deepEqual(page.bookmarksApi.calls, { getTree: 1, create: 0, remove: 0, other: 0 });
  assert.equal(nodes.bookmarks.children.length, 2, "the local bookmark choices are unchanged");

  // A new list no longer shows it; deleting again needs a fresh read and confirmation.
  await nodes["copies-list"].click();
  assert.equal(page.items().includes("c07"), false);
  await nodes.delete.click();
  assert.equal(fake.deletes().length, 1);
});

test("a stale delete conflicts, then needs a fresh read and a renewed confirmation", async () => {
  const fake = fakeServer(new Map([["notes", live("notes", 1, bookmark("원본"))]]));
  const page = await openPage(fake.handler);
  const { nodes } = page;
  await page.fill("notes");
  await nodes.read.click();
  await nodes.delete.click();
  // Another device replaces the copy while the confirmation is open.
  fake.objects.set("notes", live("notes", 2, bookmark("다른 기기")));
  await nodes["delete-yes"].click();
  assert.deepEqual(fake.deletes().map((cmd) => cmd.body), [{ expected_version: 1 }]);
  assert.equal(fake.objects.get("notes").deleted, false, "the newer copy survived");
  assert.equal(nodes.status.attributes["data-error"], "");
  assert.match(nodes.status.textContent, /현재 버전 2/);
  assert.match(nodes.status.textContent, /다시 읽은 뒤 삭제를 다시 확인/);
  assert.equal(nodes["delete-confirm"].hidden, true);
  assert.equal(nodes.delete.disabled, true, "the stale copy is forgotten");
  await nodes["delete-yes"].click();
  assert.equal(fake.deletes().length, 1, "no automatic retry with the new version");

  await nodes.read.click();
  assert.match(nodes["remote-summary"].textContent, /버전 2 · 다른 기기/);
  assert.equal(nodes["delete-confirm"].hidden, true, "reading alone does not confirm");
  await nodes.delete.click();
  assert.equal(nodes["delete-confirm"].hidden, false);
  assert.match(nodes["delete-note"].textContent, /버전 2/);
  await nodes["delete-yes"].click();
  assert.deepEqual(fake.deletes().map((cmd) => cmd.body), [{ expected_version: 1 }, { expected_version: 2 }]);
  assert.equal(fake.objects.get("notes").deleted, true);

  // An ambiguous reply forgets the copy; reading shows the real state, and nothing was resent.
  fake.objects.set("again", live("again", 1, bookmark("모호")));
  const real = fake.handler;
  const page2 = await openPage(async (cmd) => {
    const answer = await real(cmd);
    return cmd.operation === "object_delete" ? { ok: false } : answer;
  });
  await page2.fill("again");
  await page2.nodes.read.click();
  await page2.nodes.delete.click();
  await page2.nodes["delete-yes"].click();
  assert.match(page2.nodes.status.textContent, /삭제 결과를 확인하지 못했습니다/);
  assert.equal(page2.nodes.status.attributes["data-error"], "");
  assert.equal(fake.log.filter((c) => c.operation === "object_delete" && c.object_id === "again").length, 1);
  assert.equal(page2.nodes.delete.disabled, true);
  await page2.nodes.read.click();
  assert.match(page2.nodes["remote-summary"].textContent, /삭제된 사본/, "the retry-free reread shows what happened");
  assert.deepEqual(page2.bookmarksApi.calls, { getTree: 1, create: 0, remove: 0, other: 0 });
});

test("credential, object, and in-flight changes invalidate lists, selections, and pending deletes", async () => {
  let gate = null;
  const fake = fakeServer(manyObjects(), { hold: (cmd) => (gate && gate.operation === cmd.operation ? gate.wait : null) });
  const hold = (operation) => {
    let release;
    gate = { operation, wait: new Promise((resolve) => { release = resolve; }) };
    return () => { release(); gate = null; };
  };
  const page = await openPage(fake.handler);
  const { nodes } = page;
  await page.fill("c01");
  await nodes["copies-list"].click();
  assert.equal(page.items().length, 50);

  // Any field change drops the list and the selection state.
  nodes.object.value = "c02";
  await nodes.object.fire("input");
  assert.equal(page.items().length, 0);
  assert.equal(nodes["copies-more"].hidden, true);
  await nodes["copies-list"].click();
  assert.equal(page.items().length, 50);
  nodes.token.value = "";
  await nodes.token.fire("input");
  assert.equal(page.items().length, 0);
  assert.equal(nodes["copies-list"].disabled, true);

  // A list reply that arrives after the account changed is not shown.
  await page.fill("c01");
  let release = hold("bookmark_copies_list");
  const pendingList = nodes["copies-list"].click();
  nodes.account.value = "other";
  await nodes.account.fire("input");
  release();
  await pendingList;
  assert.equal(page.items().length, 0);
  assert.match(nodes.status.textContent, /결과는 화면에 반영하지 않았습니다/);

  // A read confirmation is void once the object id changes; the stale confirm click sends nothing.
  await page.fill("c03");
  await nodes.read.click();
  await nodes.delete.click();
  assert.equal(nodes["delete-confirm"].hidden, false);
  nodes.object.value = "c04";
  await nodes.object.fire("input");
  assert.equal(nodes["delete-confirm"].hidden, true);
  await nodes["delete-yes"].click();
  assert.equal(fake.deletes().length, 0);
  nodes.object.value = "c03";
  await nodes.object.fire("input");
  assert.equal(nodes["delete-confirm"].hidden, true, "returning to the old id does not revive the confirmation");

  // A delete in flight when the input changes still tells the truth about the server.
  await nodes.read.click();
  await nodes.delete.click();
  release = hold("object_delete");
  const pendingDelete = nodes["delete-yes"].click();
  nodes.token.value = "";
  await nodes.token.fire("input");
  release();
  await pendingDelete;
  assert.equal(fake.deletes().length, 1);
  assert.equal(fake.objects.get("c03").deleted, true);
  assert.equal(page.items().length, 0);
  assert.equal(nodes["delete-confirm"].hidden, true);
  assert.equal(nodes.delete.disabled, true);
  assert.match(nodes.status.textContent, /결과는 화면에 반영하지 않았습니다/);
  assert.deepEqual(page.bookmarksApi.calls, { getTree: 1, create: 0, remove: 0, other: 0 });
});
