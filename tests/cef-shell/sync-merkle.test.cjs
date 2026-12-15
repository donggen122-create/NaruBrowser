"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { createHash, randomUUID } = require("node:crypto");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const vm = require("node:vm");

const extension = "../../cef-host/extension/";
const cloud = require(extension + "cloud-sync.js");
const merkle = require(extension + "sync-merkle.js");
const changes = require(extension + "sync-changes.js");
const D = require("./fake-dom.cjs");

const sha256Hex = (data) => createHash("sha256").update(data).digest("hex");
const EMPTY_BUCKET_HASH = sha256Hex(Buffer.from("naru-merkle-empty-v1\0"));
const SHORTCUT_ID = "naru-newtab-shortcuts-v1";

/**
 * In-memory Merkle tree helper mirroring `server/src/state/merkle.rs` (MERKLE_DEPTH = 3).
 * Produces exact projected shapes returned by `device_service::merkle::{project_node, project_leaves}`.
 */
function buildServerTree(objects) {
  const buckets = new Map();
  for (const obj of objects) {
    const key = sha256Hex(Buffer.from(obj.id, "utf8"));
    const bucket = key.slice(0, merkle.MERKLE_DEPTH);
    if (!buckets.has(bucket)) buckets.set(bucket, []);
    const content_sha256 = obj.deleted
      ? ""
      : sha256Hex(Buffer.from(JSON.stringify(obj.value ?? null), "utf8"));
    buckets.get(bucket).push({
      id: obj.id,
      version: obj.version,
      cursor: obj.cursor,
      deleted: !!obj.deleted,
      content_sha256,
    });
  }
  for (const list of buckets.values()) list.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));

  const bucketHash = (prefix) => {
    const list = buckets.get(prefix);
    if (!list || list.length === 0) return { hash_hex: EMPTY_BUCKET_HASH, item_count: 0 };
    const h = createHash("sha256").update("naru-merkle-bucket-v1\0");
    for (const item of list) {
      h.update(sha256Hex(`${item.id}:${item.version}:${item.deleted}:${item.content_sha256}`));
      h.update("\n");
    }
    return { hash_hex: h.digest("hex"), item_count: list.length };
  };

  const nodes = new Map();
  const computeNode = (prefix) => {
    if (nodes.has(prefix)) return nodes.get(prefix);
    if (prefix.length === merkle.MERKLE_DEPTH) return bucketHash(prefix);
    const h = createHash("sha256").update("naru-merkle-node-v1\0");
    const children = [];
    let item_count = 0;
    for (let i = 0; i < 16; i += 1) {
      const childPrefix = prefix + i.toString(16);
      const child = computeNode(childPrefix);
      item_count += child.item_count;
      h.update(`${childPrefix}:${child.hash_hex}\n`);
      children.push({ prefix: childPrefix, hash_hex: child.hash_hex, item_count: child.item_count });
    }
    const view = { prefix, hash_hex: h.digest("hex"), item_count, children };
    nodes.set(prefix, view);
    return view;
  };

  computeNode("");

  return {
    root: () => nodes.get(""),
    node: (prefix) => nodes.get(prefix),
    leaves: (prefix) => ({ prefix, leaves: buckets.get(prefix) || [] }),
    bucketOf: (id) => sha256Hex(Buffer.from(id, "utf8")).slice(0, merkle.MERKLE_DEPTH),
  };
}

function memoryArea(data = {}) {
  return {
    data,
    get: async (key) => (Object.hasOwn(data, key) ? { [key]: structuredClone(data[key]) } : {}),
    set: async (patch) => { Object.assign(data, structuredClone(patch)); },
    remove: async (key) => { delete data[key]; },
  };
}

test("sync-merkle.js binds NaruSyncMerkle on globalThis without window or document", () => {
  const context = vm.createContext({});
  for (const file of ["cloud-sync.js", "sync-merkle.js"]) {
    vm.runInContext(readFileSync(join(__dirname, extension, file), "utf8"), context, { filename: file });
  }
  assert.equal(typeof context.NaruSyncMerkle, "object");
  assert.equal(context.NaruSyncMerkle.MERKLE_DEPTH, 3);
  assert.equal(typeof context.NaruSyncMerkle.diff, "function");
  assert.equal(typeof context.NaruSyncMerkle.commitAfterSync, "function");
});

test("cloud-sync createSync exposes merkleRoot, merkleNode, and merkleLeaves device requests", async () => {
  const calls = [];
  const sync = cloud.createSync(async (cmd) => {
    calls.push(cmd);
    return { ok: true, status: 200, body: { ok: true } };
  });
  const server = { endpoint: "https://sync.example.test", account_id: "acct" };
  const token = "dev." + "A".repeat(43);

  await sync.merkleRoot(server, token);
  await sync.merkleNode(server, token, "a3");
  await sync.merkleLeaves(server, token, "a3f");

  assert.deepEqual(
    calls.map((c) => ({ type: c.type, operation: c.operation, object_id: c.object_id })),
    [
      { type: "naru_device_request", operation: "merkle_root", object_id: undefined },
      { type: "naru_device_request", operation: "merkle_node", object_id: "a3" },
      { type: "naru_device_request", operation: "merkle_leaves", object_id: "a3f" },
    ]
  );
});

test("validateNode, validateLeaves, and load reject corrupted or tampered data fail-closed", async () => {
  const hash = "a".repeat(64);
  assert.throws(() => merkle.validateNode({ prefix: "0", hash_hex: hash, item_count: 0, children: [] }, ""));
  assert.throws(() => merkle.validateNode({ prefix: "", hash_hex: "A".repeat(64), item_count: 0, children: [] }, ""));
  assert.throws(() => merkle.validateNode({
    prefix: "a",
    hash_hex: hash,
    item_count: 1,
    children: [{ prefix: "b0", hash_hex: hash, item_count: 1 }],
  }, "a"));
  assert.throws(() => merkle.validateNode({
    prefix: "a",
    hash_hex: hash,
    item_count: 2,
    children: [
      { prefix: "a0", hash_hex: hash, item_count: 1 },
      { prefix: "a0", hash_hex: hash, item_count: 1 },
    ],
  }, "a"));
  assert.throws(() => merkle.validateLeaves({
    prefix: "a0f",
    leaves: [{ id: "one", version: 1, cursor: 1, deleted: false, content_sha256: "" }],
  }, "a0f"));
  // Deleted leaf may have empty content_sha256
  const okDeleted = merkle.validateLeaves({
    prefix: "a0f",
    leaves: [{ id: "one", version: 2, cursor: 2, deleted: true, content_sha256: "" }],
  }, "a0f");
  assert.equal(okDeleted.length, 1);

  // Corrupted cache in storage safely loads as null instead of throwing
  const server = { endpoint: "https://sync.example.test", account_id: "acct" };
  const area = memoryArea({ [merkle.storageKey(server)]: { generation: "not-a-uuid", rootHash: "bad" } });
  assert.equal(await merkle.load(area, server, randomUUID()), null);
});

test("diff fast-path unchanged, partial 1-bucket delta traversal, and torn-read guard", async () => {
  const server = { endpoint: "https://sync.example.test", account_id: "acct" };
  const generation = randomUUID();
  const area = memoryArea();

  const baseObjects = [
    { id: "bm-1", version: 1, cursor: 1, deleted: false, value: { kind: "naru_bookmark_v1", title: "One", url: "https://one.test/" } },
    { id: "bm-2", version: 1, cursor: 2, deleted: false, value: { kind: "naru_bookmark_v1", title: "Two", url: "https://two.test/" } },
  ];
  let tree = buildServerTree(baseObjects);
  const calls = [];
  const transport = {
    root: async () => { calls.push(["root", ""]); return { status: 200, body: tree.root() }; },
    node: async (p) => { calls.push(["node", p]); return { status: 200, body: tree.node(p) }; },
    leaves: async (p) => { calls.push(["leaves", p]); return { status: 200, body: tree.leaves(p) }; },
  };

  // 1) Initial diff with cached=null returns bootstrap fallback with minimal snapshot
  const bootDiff = await merkle.diff({ transport, cached: null, generation });
  assert.equal(bootDiff.mode, "fallback");
  assert.equal(bootDiff.reason, "bootstrap");
  assert.deepEqual(calls, [["root", ""]]);
  await merkle.commitAfterSync({ area, server, transport, generation, diffResult: bootDiff });

  // 2) Next diff with identical root hits unchanged fast-path (1 call total)
  calls.length = 0;
  const cached1 = await merkle.load(area, server, generation);
  const unchangedDiff = await merkle.diff({ transport, cached: cached1, generation });
  assert.equal(unchangedDiff.mode, "unchanged");
  assert.deepEqual(calls, [["root", ""]]);

  // 3) Mutate only bm-1 -> partial BFS traverses only bm-1's single changed branch
  const changedBucket = tree.bucketOf("bm-1");
  const d1 = changedBucket.slice(0, 1);
  const d2 = changedBucket.slice(0, 2);
  // Seed full branch cache for clean 1-branch delta test
  const fullCached = {
    generation,
    rootHash: tree.root().hash_hex,
    nodes: { "": tree.root(), [d1]: tree.node(d1), [d2]: tree.node(d2) },
    leaves: { [changedBucket]: tree.leaves(changedBucket).leaves },
  };
  await merkle.save(area, server, fullCached);

  tree = buildServerTree([
    { id: "bm-1", version: 2, cursor: 3, deleted: false, value: { kind: "naru_bookmark_v1", title: "One Updated", url: "https://one.test/v2" } },
    baseObjects[1],
  ]);
  calls.length = 0;
  const cached2 = await merkle.load(area, server, generation);
  const deltaDiff = await merkle.diff({ transport, cached: cached2, generation });
  assert.equal(deltaDiff.mode, "delta");
  assert.equal(deltaDiff.multiRoundTrip, true);
  assert.deepEqual(deltaDiff.changedIds, ["bm-1"]);
  assert.deepEqual(deltaDiff.removedIds, []);
  assert.deepEqual(calls, [["root", ""], ["node", d1], ["node", d2], ["leaves", changedBucket]]);

  // Storage is NOT mutated before commitAfterSync
  assert.equal((await merkle.load(area, server, generation)).rootHash, fullCached.rootHash);

  // 4) Commit with matching root confirms & persists full nextCache
  calls.length = 0;
  const committed = await merkle.commitAfterSync({ area, server, transport, generation, diffResult: deltaDiff });
  assert.deepEqual(committed, { committed: true, mode: "delta" });
  assert.deepEqual(calls, [["root", ""]]);
  assert.equal((await merkle.load(area, server, generation)).rootHash, tree.root().hash_hex);

  // 5) Torn-read guard: if server mutates before commit confirmation, cache is cleared instead of saving torn subtree
  const staleDelta = { ...deltaDiff };
  tree = buildServerTree([
    { id: "bm-1", version: 3, cursor: 4, deleted: false, value: { kind: "naru_bookmark_v1", title: "Concurrent", url: "https://one.test/v3" } },
    baseObjects[1],
  ]);
  const torn = await merkle.commitAfterSync({ area, server, transport, generation, diffResult: staleDelta });
  assert.deepEqual(torn, { committed: false, reason: "torn_read" });
  assert.equal(await merkle.load(area, server, generation), null);
});

test("diff handles 404 fallback and maxRequests budget exceeded fallback cleanly", async () => {
  const generation = randomUUID();
  const baseObjects = Array.from({ length: 8 }, (_, i) => ({
    id: `item-${i}`,
    version: 1,
    cursor: i + 1,
    deleted: false,
    value: { kind: "naru_bookmark_v1", title: `Item ${i}`, url: `https://example.test/${i}` },
  }));
  const tree1 = buildServerTree(baseObjects);
  const tree2 = buildServerTree(baseObjects.map((obj, i) => ({
    ...obj,
    version: 2,
    cursor: 20 + i,
    value: { ...obj.value, title: `Updated ${i}` },
  })));

  // 404 on root -> unsupported fallback
  const fallback404 = await merkle.diff({
    transport: {
      root: async () => ({ status: 404, body: null }),
      node: async () => assert.fail("node should not be called"),
      leaves: async () => assert.fail("leaves should not be called"),
    },
    cached: merkle.minimalSnapshot(generation, tree1.root()),
    generation,
  });
  assert.deepEqual(fallback404, { mode: "fallback", reason: "unsupported" });

  // maxRequests = 2 triggers budget_exceeded and returns bootstrapCache for next cycle
  let reqCount = 0;
  const overBudget = await merkle.diff({
    transport: {
      root: async () => { reqCount += 1; return { status: 200, body: tree2.root() }; },
      node: async (p) => { reqCount += 1; return { status: 200, body: tree2.node(p) }; },
      leaves: async (p) => { reqCount += 1; return { status: 200, body: tree2.leaves(p) }; },
    },
    cached: merkle.minimalSnapshot(generation, tree1.root()),
    generation,
    maxRequests: 2,
  });
  assert.equal(overBudget.mode, "fallback");
  assert.equal(overBudget.reason, "budget_exceeded");
  assert.equal(reqCount, 2);
  assert.equal(overBudget.bootstrapCache.rootHash, tree2.root().hash_hex);
});

function changesHarness(handler, data = {}) {
  const doc = D.makeDoc(), win = D.fakeWin(), nodes = new Map(), ops = [];
  doc.getElementById = (id) => {
    if (!nodes.has(id)) nodes.set(id, doc.createElement("div"));
    return nodes.get(id);
  };
  const el = (name) => doc.getElementById("sync-changes-" + name);
  el("list").replaceChildren = function () { while (this.children.length) this.removeChild(this.children[0]); };
  const input = (name) => doc.getElementById("sync-" + name);
  win.crypto = { randomUUID };
  win.navigator = { locks: { request: (_key, fn) => fn() } };
  const area = memoryArea(data);
  changes.mount({
    doc,
    win,
    chrome: { storage: { local: area } },
    api: {
      command: async (c) => {
        ops.push(c);
        return handler(c);
      },
    },
    merkle,
  });
  input("endpoint").value = "https://sync.example.test";
  input("account").value = "my-account";
  input("token").value = "reader." + "A".repeat(43);
  input("token").fire("input");
  const server = { endpoint: input("endpoint").value, account_id: input("account").value };
  return {
    el,
    input,
    data,
    ops,
    changesKey: changes.storageKey(server),
    merkleKey: merkle.storageKey(server),
  };
}

test("sync-changes bootstraps Merkle cache, skips object_changes on unchanged while keeping shortcuts, and clears on reset", async () => {
  let objects = [
    { id: "bm-1", version: 1, cursor: 1, deleted: false, value: { kind: "naru_bookmark_v1", title: "Alpha", url: "https://alpha.test/" } },
  ];
  let tree = buildServerTree(objects);
  let shortcutVersion = 1;

  const h = changesHarness((c) => {
    if (c.operation === "merkle_root") return { ok: true, status: 200, body: tree.root() };
    if (c.operation === "merkle_node") return { ok: true, status: 200, body: tree.node(c.object_id) };
    if (c.operation === "merkle_leaves") return { ok: true, status: 200, body: tree.leaves(c.object_id) };
    if (c.operation === "shortcut_change_metadata") {
      return { ok: true, status: 200, body: { id: SHORTCUT_ID, version: shortcutVersion, deleted: false } };
    }
    if (c.operation === "object_changes") {
      const after = c.body.after;
      const rows = objects
        .filter((o) => o.cursor > after)
        .map((o) => ({ id: o.id, version: o.version, cursor: o.cursor, kind: "bookmark", title: o.value.title }));
      const next_cursor = rows.length ? rows.at(-1).cursor : after;
      return { ok: true, status: 200, body: { changes: rows, next_cursor, has_more: false } };
    }
    assert.fail("unexpected op: " + c.operation);
  });

  // Click 1: Initial sync bootstraps Merkle root cache
  await h.el("fetch").click();
  assert.equal(h.data[h.changesKey].cursor, 1);
  assert.equal(h.data[h.merkleKey].rootHash, tree.root().hash_hex);
  assert.equal(h.data[h.changesKey].shortcuts.version, 1);

  // Click 2: Unchanged root skips object_changes (0 calls) while still checking shortcut_change_metadata
  h.ops.length = 0;
  shortcutVersion = 2;
  await h.el("fetch").click();
  assert.deepEqual(h.ops.map((c) => c.operation), ["merkle_root", "shortcut_change_metadata"]);
  assert.equal(h.data[h.changesKey].shortcuts.version, 2);

  // Click 3: Reset clears BOTH syncChanges and syncMerkle keys
  await h.el("reset").click();
  await h.el("reset-yes").click();
  assert.equal(h.data[h.changesKey], undefined);
  assert.equal(h.data[h.merkleKey], undefined);
});

test("sync-changes does not commit Merkle cache on has_more:true and skips Merkle when previous.hasMore is true", async () => {
  const objects = [
    { id: "bm-1", version: 1, cursor: 1, deleted: false, value: { kind: "naru_bookmark_v1", title: "One", url: "https://one.test/" } },
    { id: "bm-2", version: 1, cursor: 2, deleted: false, value: { kind: "naru_bookmark_v1", title: "Two", url: "https://two.test/" } },
  ];
  const tree = buildServerTree(objects);
  let pageCount = 0;
  const h = changesHarness((c) => {
    if (c.operation === "merkle_root") return { ok: true, status: 200, body: tree.root() };
    if (c.operation === "merkle_node") return { ok: true, status: 200, body: tree.node(c.object_id) };
    if (c.operation === "merkle_leaves") return { ok: true, status: 200, body: tree.leaves(c.object_id) };
    if (c.operation === "shortcut_change_metadata") {
      return { ok: true, status: 200, body: { id: SHORTCUT_ID, version: 0, deleted: false } };
    }
    if (c.operation === "object_changes") {
      pageCount += 1;
      // First 8 pages return has_more: true so pagesPerClick ends with hasMore=true
      if (pageCount <= 8) {
        return {
          ok: true,
          status: 200,
          body: {
            changes: [{ id: `p-${pageCount}`, version: 1, cursor: pageCount, kind: "bookmark", title: `P${pageCount}` }],
            next_cursor: pageCount,
            has_more: true,
          },
        };
      }
      return {
        ok: true,
        status: 200,
        body: {
          changes: [{ id: "final", version: 1, cursor: 9, kind: "bookmark", title: "Final" }],
          next_cursor: 9,
          has_more: false,
        },
      };
    }
    assert.fail("unexpected op: " + c.operation);
  });

  // Click 1 hits 8 pages with has_more:true -> Merkle cache MUST NOT be committed, hasMore persisted as true
  await h.el("fetch").click();
  assert.equal(h.data[h.changesKey].cursor, 8);
  assert.equal(h.data[h.changesKey].hasMore, true);
  assert.equal(h.data[h.merkleKey], undefined);

  // Click 2 sees previous.hasMore === true -> skips Merkle completely and resumes object_changes directly
  h.ops.length = 0;
  await h.el("fetch").click();
  assert.equal(h.ops.some((c) => c.operation.startsWith("merkle_")), false);
  assert.equal(h.data[h.changesKey].cursor, 9);
  assert.equal(h.data[h.changesKey].hasMore, undefined);
});

test("sync-changes safely falls back to object_changes on 404 from legacy server", async () => {
  const h = changesHarness((c) => {
    if (c.operation === "merkle_root") return { ok: true, status: 404, body: null };
    if (c.operation === "shortcut_change_metadata") {
      return { ok: true, status: 200, body: { id: SHORTCUT_ID, version: 0, deleted: false } };
    }
    if (c.operation === "object_changes") {
      return {
        ok: true,
        status: 200,
        body: {
          changes: c.body.after === 0 ? [{ id: "legacy", version: 1, cursor: 1, kind: "bookmark", title: "Legacy" }] : [],
          next_cursor: 1,
          has_more: false,
        },
      };
    }
    assert.fail("unexpected op: " + c.operation);
  });

  await h.el("fetch").click();
  assert.equal(h.data[h.changesKey].cursor, 1);
  assert.equal(h.data[h.merkleKey], undefined);
  assert.equal(h.el("status").hasAttribute?.("data-error") || false, false);
});

test("sync-changes isolates Merkle cache write failure and still runs shortcut_change_metadata and follows", async () => {
  const tree = buildServerTree([
    {
      id: "bm-err",
      version: 1,
      cursor: 1,
      deleted: false,
      value: { kind: "naru_bookmark_v1", title: "OK", url: "https://ok.test/" },
    },
  ]);
  let shortcutCalls = 0;
  let followsCalls = 0;
  const data = {};
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const nodes = new Map();
  doc.getElementById = (id) => {
    if (!nodes.has(id)) nodes.set(id, doc.createElement("div"));
    return nodes.get(id);
  };
  const el = (name) => doc.getElementById("sync-changes-" + name);
  el("list").replaceChildren = function () {
    while (this.children.length) this.removeChild(this.children[0]);
  };
  const input = (name) => doc.getElementById("sync-" + name);
  win.crypto = { randomUUID };
  win.navigator = { locks: { request: (_key, fn) => fn() } };

  const baseArea = memoryArea(data);
  const server = { endpoint: "https://sync.example.test", account_id: "my-account" };
  const changesKey = changes.storageKey(server);
  const merkleKey = merkle.storageKey(server);
  const area = {
    get: (k) => baseArea.get(k),
    remove: (k) => baseArea.remove(k),
    set: async (items) => {
      if (Object.hasOwn(items, merkleKey)) {
        throw new Error("QUOTA_BYTES quota exceeded");
      }
      return baseArea.set(items);
    },
  };

  changes.mount({
    doc,
    win,
    chrome: { storage: { local: area } },
    api: {
      command: async (c) => {
        if (c.operation === "merkle_root") return { ok: true, status: 200, body: tree.root() };
        if (c.operation === "object_changes") {
          return {
            ok: true,
            status: 200,
            body: {
              changes: [{ id: "bm-err", version: 1, cursor: 1, kind: "bookmark", title: "OK" }],
              next_cursor: 1,
              has_more: false,
            },
          };
        }
        if (c.operation === "shortcut_change_metadata") {
          shortcutCalls += 1;
          return { ok: true, status: 200, body: { id: SHORTCUT_ID, version: 1, deleted: false } };
        }
        assert.fail("unexpected op: " + c.operation);
      },
    },
    merkle,
    follows: {
      receive: async () => {
        followsCalls += 1;
        return null;
      },
    },
  });
  input("endpoint").value = server.endpoint;
  input("account").value = server.account_id;
  input("token").value = "reader." + "A".repeat(43);
  input("token").fire("input");

  await el("fetch").click();
  assert.equal(data[changesKey].cursor, 1);
  assert.equal(data[merkleKey], undefined);
  assert.equal(followsCalls, 1);
  assert.equal(shortcutCalls, 1);
  assert.equal(data[changesKey].shortcuts.version, 1);
});
