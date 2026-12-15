const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const actions = require("../../cef-host/extension/browser-import-actions.js");
const bookmark = require("../../cef-host/extension/bookmark-transfer.js");
const history = require("../../cef-host/extension/history-transfer.js");

const label = "Chrome / 기본 프로필";
const link = (name, url) => ({ type: "url", name, url });
const group = (name, children) => ({ type: "folder", name, children });
const row = (url, time, title = "") => ({ url, time_usec: time * 1000, title });

function browserBookmarks(children) {
  const data = { roots: { bookmark_bar: group("북마크바", children) } };
  return { kind: "chromium", label, base64: Buffer.from(JSON.stringify(data)).toString("base64") };
}

function bookmarkApi() {
  const bar = { id: "1", title: "북마크바", folderType: "bookmarks-bar", children: [] };
  const other = { id: "2", title: "기타 북마크", children: [] };
  const nodes = new Map([[bar.id, bar], [other.id, other]]);
  const writes = [];
  const api = {
    blocked: null,
    readCount: 0,
    async getTree() {
      api.readCount += 1;
      return structuredClone([{ id: "0", title: "", children: [bar, other] }]);
    },
    async create(details) {
      if (api.blocked?.(details)) throw new Error("cannot create");
      const node = { ...details, id: String(nodes.size + 1) };
      if (!node.url) node.children = [];
      nodes.get(details.parentId).children.push(node);
      nodes.set(node.id, node);
      writes.push(node);
      return structuredClone(node);
    },
  };
  return { api, bar, other, writes };
}

function exclusiveLocks() {
  const held = new Set();
  return {
    async request(name, options, callback) {
      assert.deepEqual(options, { ifAvailable: true });
      if (held.has(name)) return callback(null);
      held.add(name);
      try { return await callback({ name }); }
      finally { held.delete(name); }
    },
  };
}

test("browser scripts expose combined actions without mounting standalone controls", () => {
  const lookedUp = [];
  const context = vm.createContext({
    document: { getElementById(id) { lookedUp.push(id); return null; } },
    chrome: { bookmarks: {}, history: {} },
  });
  const files = ["safari-bookmark-plist.js", "bookmark-transfer.js", "history-transfer.js", "browser-import-actions.js"];
  for (const name of files) {
    const file = path.join(__dirname, "../../cef-host/extension", name);
    vm.runInContext(fs.readFileSync(file, "utf8"), context, { filename: file });
  }
  assert.deepEqual(lookedUp, ["bt-file", "ht-file"]);
  assert.deepEqual(Object.keys(context.NaruBrowserImportActions), Object.keys(actions));
});

test("bookmark preview is read-only and shows unique new addresses in document order", async () => {
  const { api, other, writes } = bookmarkApi();
  other.children.push({ id: "outside", url: "https://existing.test/" });
  const reply = browserBookmarks([
    link("already saved", "https://existing.test"),
    group("Folder", [link("first", "https://new.test"), link("same folder", "https://new.test/")]),
    link("other folder", "https://new.test"),
    link("second", "https://second.test"),
    link("hidden", "https://user:pass@skip.test"),
  ]);
  await assert.rejects(actions.prepareBookmarks(reply, api, "other profile"), /위치가 바뀌었습니다/);
  assert.equal(api.readCount, 0);
  const prepared = await actions.prepareBookmarks(reply, api, label);
  assert.deepEqual(prepared.previewEntries, [
    { title: "first", url: "https://new.test/" },
    { title: "second", url: "https://second.test/" },
  ]);
  assert.equal(prepared.bookmarks, 2);
  assert.equal(prepared.folders, 3);
  assert.equal(prepared.skipped, 3);
  assert.equal(writes.length, 0);
  other.children.push({ id: "added-after-preview", url: "https://second.test/" });
  const locks = exclusiveLocks();
  await bookmark.withImportLock(locks, async () => {
    await assert.rejects(actions.applyBookmarks(prepared, api, locks), /진행 중/);
  });
  assert.equal(api.readCount, 1);
  assert.deepEqual(await actions.applyBookmarks(prepared, api, locks), { added: 1, folders: 3, skipped: 4 });
  assert.deepEqual(await actions.applyBookmarks(prepared, api, locks), { added: 0, folders: 0, skipped: 5 });
  const repeatPreview = await actions.prepareBookmarks(reply, api, label);
  assert.equal(repeatPreview.bookmarks, 0);
  assert.equal(repeatPreview.folders, 0);
  assert.deepEqual(await actions.applyBookmarks(repeatPreview, api, locks), { added: 0, folders: 0, skipped: 5 });
  assert.equal(writes.length, 4);
});

test("bookmark retries reuse their partially written folder hierarchy even after pruning shifts the items", async () => {
  const { api, bar, writes } = bookmarkApi();
  const prepared = await actions.prepareBookmarks(browserBookmarks([
    link("written first", "https://first.test"),
    group("Same name", [link("nested", "https://nested.test")]),
    group("Same name", [link("later", "https://later.test")]),
  ]), api);
  api.blocked = ({ url }) => url === "https://nested.test/";
  await assert.rejects(actions.applyBookmarks(prepared, api), (error) => {
    assert.deepEqual(error.progress, { added: 1, bookmarks: 1, folders: 3, skipped: 0 });
    return true;
  });
  api.blocked = null;
  assert.deepEqual(await actions.applyBookmarks(prepared, api), { added: 2, folders: 1, skipped: 1 });
  assert.equal(bar.children.length, 1);
  const [first, left, right] = bar.children[0].children[0].children;
  assert.equal(first.url, "https://first.test/");
  assert.equal(left.children[0].url, "https://nested.test/");
  assert.equal(right.children[0].url, "https://later.test/");
  assert.equal(writes.length, 7);
});

test("bookmark confirmation imports only reviewed choices, with their original occurrence and ancestors", async () => {
  const { api, bar, other, writes } = bookmarkApi();
  const old = { id: "outside", url: "https://existing.test/" };
  other.children.push(old);
  const prepared = await actions.prepareBookmarks(browserBookmarks([
    group("First", [link("reviewed copy", "https://repeated.test")]),
    group("Second", [link("unreviewed copy", "https://repeated.test"), link("deselected", "https://deselected.test")]),
    link("excluded at preview", old.url),
    link("added elsewhere before confirmation", "https://later.test"),
  ]), api);
  assert.deepEqual(prepared.choices.map(({ title, url, path }) => ({ title, url, path })), [
    { title: "reviewed copy", url: "https://repeated.test/", path: "북마크바 / First" },
    { title: "deselected", url: "https://deselected.test/", path: "북마크바 / Second" },
    { title: "added elsewhere before confirmation", url: "https://later.test/", path: "북마크바" },
  ]);
  const [first, , last] = prepared.choices;
  const selection = actions.selectForImport(prepared, [last.key, "unknown", first.key, first.key]);
  assert.deepEqual(selection.choices, [first, last]);
  assert.equal(selection.bookmarks, 2);
  assert.equal(selection.folders, 3);
  assert.equal(writes.length, 0);
  assert.equal(api.readCount, 1);

  other.children.splice(0, 1, { id: "new", url: last.url });
  assert.deepEqual(await actions.applyBookmarks(selection, api), { added: 1, folders: 3, skipped: 3 });
  const [imported] = bar.children;
  const [sourceRoot] = imported.children;
  assert.deepEqual(sourceRoot.children.map(({ title, children }) => [title, children.map(({ url }) => url)]), [
    ["First", [first.url]],
  ]);
  assert.deepEqual(await actions.applyBookmarks(selection, api), { added: 0, folders: 0, skipped: 4 });
  assert.equal(bar.children.length, 1);
  assert.equal(writes.length, 4);
});

test("bookmark confirmation with no remaining eligible choices creates no folders", async () => {
  const { api, bar, other, writes } = bookmarkApi();
  other.children.push({ id: "outside", url: "https://unreviewed.test/" });
  const prepared = await actions.prepareBookmarks(browserBookmarks([
    link("already saved", "https://unreviewed.test"),
    link("reviewed", "https://reviewed.test"),
  ]), api);
  const selectedAll = actions.selectForImport(prepared, prepared.choices.map(choice => choice.key));
  other.children.splice(0, 1, { id: "new", url: "https://reviewed.test/" });
  assert.deepEqual(await actions.applyBookmarks(selectedAll, api), { added: 0, folders: 0, skipped: 2 });
  assert.deepEqual(await actions.applyBookmarks(actions.selectForImport(prepared, []), api), { added: 0, folders: 0, skipped: 1 });
  assert.deepEqual(bar.children, []);
  assert.deepEqual(writes, []);
});

test("empty user-created folders import once, and empty browser roots do not make a wrapper", async () => {
  const { api, other, bar, writes } = bookmarkApi();
  const noFolders = browserBookmarks([link("excluded", "javascript:void(0)")]);
  const blank = await actions.prepareBookmarks(noFolders, api);
  assert.equal(blank.folders, 0);
  assert.deepEqual(await actions.applyBookmarks(blank, api), { added: 0, folders: 0, skipped: 0 });

  other.children.push({ title: "북마크바", children: [{ title: "Parent", children: [{ title: "Also empty", children: [] }] }] });
  const reply = browserBookmarks([group("Parent", [group("Also empty", []), group("Also empty", [])])]);
  const first = await actions.prepareBookmarks(reply, api);
  assert.equal(first.bookmarks, 0);
  assert.equal(first.folders, 5);
  assert.equal(writes.length, 0);
  assert.deepEqual(await actions.applyBookmarks(first, api), { added: 0, folders: 5, skipped: 0 });
  assert.equal(bar.children[0].children[0].children[0].children.length, 2);
  const second = await actions.prepareBookmarks(reply, api);
  assert.equal(second.folders, 0);
  assert.deepEqual(await actions.applyBookmarks(second, api), { added: 0, folders: 0, skipped: 0 });
  assert.equal(writes.length, 5);
});

test("bookmark confirmation retains only selected empty occurrences after reserving preview matches", async () => {
  const { api, bar, writes } = bookmarkApi();
  const wrapper = { title: `가져온 북마크 (${label})`, children: [
    { title: "북마크바", children: [{ title: "Parent", children: [{ title: "Same empty", children: [] }] }] },
  ] };
  bar.children.push(wrapper);
  const prepared = await actions.prepareBookmarks(browserBookmarks([
    group("Parent", [group("Same empty", []), group("Same empty", []), group("Same empty", [])]),
    group("Unselected", [group("Also empty", [])]),
  ]), api);
  assert.deepEqual(prepared.choices.map(({ title, path }) => [title, path]), [
    ["Same empty", "북마크바 / Parent"],
    ["Same empty", "북마크바 / Parent"],
    ["Also empty", "북마크바 / Unselected"],
  ]);
  assert.notEqual(prepared.choices[0].key, prepared.choices[1].key);
  const selection = actions.selectForImport(prepared, [prepared.choices[1].key]);
  assert.equal(selection.bookmarks, 0);
  assert.equal(selection.folders, 4);
  assert.equal(writes.length, 0);
  assert.deepEqual(await actions.applyBookmarks(selection, api), { added: 0, folders: 4, skipped: 0 });
  const parent = bar.children[1].children[0].children[0];
  assert.deepEqual(parent.children.map(({ title, children }) => [title, children]), [["Same empty", []]]);
  assert.deepEqual(await actions.applyBookmarks(selection, api), { added: 0, folders: 0, skipped: 0 });
  assert.equal(bar.children.length, 2);
  assert.equal(writes.length, 4);
});

test("bookmark retry keeps completed empty occurrences tied to their source and never replaces a moved wrapper", async () => {
  const { api, bar, other, writes } = bookmarkApi();
  const stopUrl = "https://stop.test/";
  const prepared = await actions.prepareBookmarks(browserBookmarks([
    group("Same path", [group("Empty", []), link("Left", "https://left.test")]),
    group("Same path", [group("Empty", []), link("Right", "https://right.test")]),
    link("Stop", stopUrl),
  ]), api);
  const selection = actions.selectForImport(prepared, prepared.choices.map(choice => choice.key));
  const overlap = { title: `가져온 북마크 (${label})`, children: [
    { title: "북마크바", children: [{ title: "Same path", children: [{ title: "Empty", children: [] }] }] },
  ] };
  bar.children.push(overlap);
  api.blocked = ({ url }) => url === stopUrl;
  await assert.rejects(actions.applyBookmarks(selection, api), /cannot create/);
  const [, wrapper] = bar.children;
  const [left, right] = wrapper.children[0].children;
  assert.deepEqual(left.children.map(({ title }) => title), ["Left"]);
  assert.deepEqual(right.children.map(({ title }) => title), ["Empty", "Right"]);

  const partialWrites = writes.length;
  bar.children.splice(0);
  other.children.push(wrapper);
  api.blocked = null;
  await assert.rejects(actions.applyBookmarks(selection, api), /다시 미리본 뒤/);
  assert.equal(writes.length, partialWrites);
  assert.deepEqual(bar.children, []);

  other.children.pop();
  wrapper.title = "Renamed";
  bar.children.push(wrapper);
  assert.deepEqual(await actions.applyBookmarks(selection, api), { added: 1, folders: 1, skipped: 2 });
  assert.deepEqual(left.children.map(({ title }) => title), ["Left", "Empty"]);
  assert.deepEqual(right.children.map(({ title }) => title), ["Empty", "Right"]);
  assert.equal(bar.children.length, 1);
});

test("history preview validates rows, deduplicates, and reports the 5000-address limit", () => {
  const rows = Array.from({ length: 5001 }, (_, i) => row(`https://example.test/${i}`, i + 1));
  rows.push(row("https://example.test/1", 5002, "new title"), row("data:text/plain,new", 10), row("bad", 10));
  const result = actions.prepareHistory({ rows });
  assert.equal(result.entries.length, 5000);
  assert.deepEqual(result.entries[0], { url: "https://example.test/1", title: "new title", ms: 5002 });
  assert.equal(result.truncated, true);
  assert.equal(result.skipped, 3);
  assert.equal(actions.prepareHistory({ rows: [], truncated: true }).truncated, true);
});

test("history confirmation reads and retries only selected visits in oldest-first order", async () => {
  const older = "https://older.test/";
  const deselected = "https://deselected.test/";
  const newer = "https://newer.test/";
  const prepared = actions.prepareHistory({ rows: [row(older, 1, "Older"), row(deselected, 2), row(newer, 3, "Newer")] });
  const [last, , first] = prepared.choices;
  assert.deepEqual([first.title, first.url, first.ms], ["Older", older, 1]);
  const selection = actions.selectForImport(prepared, new Set([last.key, first.key]));
  assert.deepEqual(selection.choices, [last, first]);
  assert.deepEqual(selection.entries.map(({ url }) => url), [newer, older]);

  const requests = [];
  const visited = new Set([newer]);
  const api = {
    async getVisits({ url }) {
      requests.push(["get", url]);
      return visited.has(url) ? [{}] : [];
    },
    async addUrl({ url }) {
      requests.push(["add", url]);
      visited.add(url);
    },
  };
  let stop = false;
  assert.deepEqual(await actions.applyHistory(selection, api, undefined, () => { stop = true; }, () => stop),
    { added: 1, skipped: 0, failed: 0, remaining: 1 });
  visited.delete(older);
  assert.deepEqual(await actions.applyHistory(selection, api), { added: 0, skipped: 1, failed: 0, remaining: 0 });
  assert.deepEqual(requests, [["get", older], ["add", older], ["get", newer]]);
});

test("history locks, rechecks visits, reports failures and stops after a completed address", async () => {
  const urls = ["https://one.test/", "https://two.test/", "https://three.test/", "https://four.test/"];
  const prepared = actions.prepareHistory({ rows: urls.map((url, i) => row(url, i + 1)) });
  const requests = [];
  const saved = new Set([urls[0]]);
  let fail = true;
  const api = {
    async getVisits({ url }) {
      requests.push(["get", url]);
      if (fail && url === urls[1]) throw new Error("read failed");
      return saved.has(url) ? [{}] : [];
    },
    async addUrl({ url }) {
      requests.push(["add", url]);
      saved.add(url);
    },
  };
  const locks = exclusiveLocks();
  await history.withImportLock(locks, async () => {
    await assert.rejects(actions.applyHistory(prepared, api, locks), /진행 중/);
  });
  assert.deepEqual(requests, []);
  const progress = [];
  const firstRun = await actions.applyHistory(prepared, api, locks,
    (processed, total) => progress.push([processed, total]), () => progress.length >= 3);
  assert.deepEqual(firstRun, { added: 1, skipped: 1, failed: 1, remaining: 1 });
  assert.deepEqual(progress, [[1, 4], [2, 4], [3, 4]]);
  assert.deepEqual(requests, [["get", urls[0]], ["get", urls[1]], ["get", urls[2]], ["add", urls[2]]]);
  fail = false;
  saved.delete(urls[2]); // The user removed an imported visit while stopped.
  assert.deepEqual(await actions.applyHistory(prepared, api, locks), { added: 2, skipped: 0, failed: 0, remaining: 0 });
  assert.deepEqual(requests.slice(4), [["get", urls[1]], ["add", urls[1]], ["get", urls[3]], ["add", urls[3]]]);
  assert.equal(saved.has(urls[2]), false);
});

test("permissions preview filters whitelist, preserves v20 skip notice, and applies selected rules under lock", async () => {
  const prepared = actions.preparePermissions({
    rules: [
      { origin: "https://news.example", permission: "notifications", decision: "allow", already_exists: false },
      { origin: "https://meet.example", permission: "camera", decision: "block", already_exists: true },
      { origin: "https://ads.example", permission: "popups", decision: "allow", already_exists: false },
    ],
    stats: {
      skipped_invalid_origin: 1,
      skipped_unsupported_setting: 0,
      skipped_non_whitelisted_types: 2,
      skipped_scoped_or_expired: 0,
      skipped_over_limit: 0,
    },
    truncated: false,
    encrypted_skipped: {
      v20_count: 5,
      other_encrypted_count: 1,
      total_skipped: 6,
      locked_stores: 0,
      notice: "보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요.",
    },
  });
  assert.equal(prepared.entries.length, 2);
  assert.equal(prepared.alreadyExistsCount, 1);
  assert.equal(prepared.encryptedSkipped.v20_count, 5);
  assert.equal(
    prepared.encryptedSkipped.notice,
    "보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요."
  );

  const selected = actions.selectForImport(prepared, new Set(["p0"]));
  assert.equal(selected.entries.length, 1);
  assert.equal(selected.entries[0].origin, "https://news.example");

  const sent = [];
  const req = async body => {
    sent.push(body);
    return { ok: true, applied: true, added: 1, skipped_existing: 0 };
  };
  const locks = exclusiveLocks();
  await history.withImportLock(locks, async () => {
    // Check permissions uses its own lock key without interfering with history lock.
    const out = await actions.applyPermissions(selected, "chromium/chrome/Default", req, locks);
    assert.deepEqual(out, { added: 1, skippedExisting: 0 });
  });
  assert.deepEqual(sent, [
    {
      op: "apply_permissions",
      profile: "chromium/chrome/Default",
      rules: [{ origin: "https://news.example", permission: "notifications", decision: "allow" }],
    },
  ]);
});
