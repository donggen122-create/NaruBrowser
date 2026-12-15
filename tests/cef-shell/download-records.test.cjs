"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const rec = require("../../cef-host/extension/download-records.js");

const EXT = path.join(__dirname, "../../cef-host/extension");
const flush = () => new Promise((resolve) => setImmediate(resolve));
const dl = (id, over = {}) => ({
  id, url: "https://example.com/f" + id + ".zip", filename: "C:\\Secret\\Dir\\report" + id + ".zip",
  state: "complete", incognito: false, fileSize: 2048, exists: true,
  startTime: new Date(Date.UTC(2026, 10, 20, 9) - id).toISOString(),
  endTime: "2026-11-20T10:00:00.000Z", ...over,
});

// Entirely in-memory: no real download is ever read, opened or erased.
function fakeChrome(items, opts = {}) {
  const calls = [];
  const listeners = { onAdded: new Set(), onRemoved: new Set() };
  const api = (set) => ({ addListener: (f) => set.add(f), removeListener: (f) => set.delete(f) });
  const chrome = {
    calls, listeners, granted: opts.granted !== false,
    permissions: { contains: async () => chrome.granted, onAdded: api(listeners.onAdded), onRemoved: api(listeners.onRemoved) },
    downloads: {
      search: async (q) => {
        calls.push(["search", q]);
        if (opts.searchFail) throw new Error("denied");
        let out = items.filter((x) => (q.id === undefined || x.id === q.id) && (q.state === undefined || x.state === q.state));
        if (q.urlRegex) out = out.filter((x) => new RegExp(q.urlRegex).test(x.url));
        if (q.filenameRegex) out = out.filter((x) => new RegExp(q.filenameRegex.replace(/^\(\?i\)/, ""), "i").test(x.filename));
        if (q.startedBefore) out = out.filter((x) => x.startTime < q.startedBefore);
        if (q.orderBy?.[0] === "-startTime") {
          out.sort((a, b) => Date.parse(b.startTime) - Date.parse(a.startTime) || a.id - b.id);
        }
        return out.slice(0, q.limit === undefined ? undefined : q.limit).map((x) => ({ ...x }));
      },
      erase: async (q) => {
        calls.push(["erase", q]);
        if (opts.eraseFail) throw new Error("no");
        if (!opts.noEffect) { const i = items.findIndex((x) => x.id === q.id); if (i >= 0) items.splice(i, 1); }
        return [q.id];
      },
      show: opts.noShow ? undefined : (...args) => {
        calls.push(["show", ...args]);
        if (opts.showFail) throw new Error("C:\\Secret\\Dir\\report1.zip");
      },
    },
  };
  return chrome;
}

async function open(items, opts) {
  const chrome = fakeChrome(items, opts);
  const ctrl = rec.createRecords({ chrome });
  ctrl.setVisible(true);
  await flush(); await flush();
  return { chrome, ctrl };
}
const searches = (chrome) => chrome.calls.filter((c) => c[0] === "search").map((c) => c[1]);
const erases = (chrome) => chrome.calls.filter((c) => c[0] === "erase");
const shows = (chrome) => chrome.calls.filter((c) => c[0] === "show");

test("nothing is read until an explicit search; a blank search lists a bounded recent page", async () => {
  const items = Array.from({ length: 25 }, (_, i) => dl(i + 1));
  const { chrome, ctrl } = await open(items);
  assert.equal(searches(chrome).length, 0);
  await ctrl.search("");
  assert.equal(searches(chrome).length, 1);
  assert.equal(ctrl.state.results.length, rec.SHOW_LIMIT);
  assert.equal(ctrl.state.scope, "recent");
  assert.equal(ctrl.state.capped, true);
  assert.match(rec.scopeText(ctrl.state), /최근 완료된 웹 다운로드를 모두 확인했습니다\. 지금 20개를 표시 중/);
  await flush();
  assert.equal(searches(chrome).length, 1, "no automatic extra reads");
});

test("더 보기 pages 20 eligible rows at a time from one read, skipping gaps and duplicates, and ends on a partial page", async () => {
  const items = Array.from({ length: 70 }, (_, i) => dl(i + 1, i % 4 === 3 ? { incognito: true } : {}));
  items.splice(10, 0, { ...items[4] }); // the same id returned twice
  for (const term of ["", "report"]) {
    const { chrome, ctrl } = await open(items.map((x) => ({ ...x })));
    await ctrl.search(term);
    assert.equal(searches(chrome).length, 1);
    assert.equal(searches(chrome)[0].limit, rec.SCAN_LIMIT);
    assert.equal(ctrl.state.results.length, 20);
    assert.equal(ctrl.state.capped, true);
    assert.equal(ctrl.state.scope, term ? "all" : "recent");
    ctrl.more();
    assert.equal(ctrl.state.results.length, 40);
    assert.equal(ctrl.state.capped, true);
    assert.match(rec.scopeText(ctrl.state), /지금 40개를 표시 중/);
    ctrl.more();
    assert.equal(ctrl.state.results.length, 53);
    assert.equal(ctrl.state.capped, false);
    assert.ok(!/더 보기/.test(rec.scopeText(ctrl.state)));
    const ids = ctrl.state.results.map((x) => x.id);
    assert.equal(new Set(ids).size, ids.length, "no repeated rows");
    assert.ok(ids.every((id) => id % 4 !== 0));
    ctrl.more();
    assert.equal(ctrl.state.results.length, 53);
    assert.equal(searches(chrome).length, 1, "paging never reads again");
  }
});

test("a new term clears rows at once, a late answer is ignored, and 더 보기 is not offered while searching or after hiding", async () => {
  const items = Array.from({ length: 30 }, (_, i) => dl(i + 1, i < 5 ? { filename: "C:\\d\\special" + i + ".zip" } : {}));
  const { chrome, ctrl } = await open(items);
  await ctrl.search("");
  assert.equal(ctrl.state.capped, true);
  const real = chrome.downloads.search;
  let finish;
  chrome.downloads.search = () => new Promise((resolve) => { finish = resolve; });
  const pending = ctrl.search("special");
  assert.deepEqual(ctrl.state.results, [], "old rows are gone as soon as the term changes");
  ctrl.more();
  assert.deepEqual(ctrl.state.results, []);
  ctrl.setVisible(false);
  finish([dl(1)]);
  await pending;
  assert.deepEqual(ctrl.state.results, []);
  chrome.downloads.search = real;
  ctrl.setVisible(true);
  await flush(); await flush();
  ctrl.more();
  assert.deepEqual(ctrl.state.results, [], "nothing to page after hide");
  await ctrl.search("special");
  assert.equal(ctrl.state.results.length, 5);
  assert.equal(ctrl.state.capped, false);
});

test("typed search matches the filename leaf, not the directory, and shows no path or address", async () => {
  const items = [dl(1, { filename: "C:\\Secret\\Dir\\notes.txt" }), dl(2, { filename: "C:\\Secret\\Dir\\Report.PDF" }), dl(3, { filename: "C:\\report\\other.bin" })];
  const { chrome, ctrl } = await open(items);
  await ctrl.search("  report ");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [2]);
  assert.equal(ctrl.state.scope, "all");
  assert.match(rec.scopeText(ctrl.state), /전체에서 검색/);
  const q = searches(chrome)[0];
  assert.equal(q.state, "complete");
  assert.equal(q.urlRegex, "^https?://.*");
  const json = JSON.stringify(ctrl.state.results);
  assert.ok(!json.includes("Secret") && !json.includes("example.com"));
  assert.equal(ctrl.state.results[0].name, "Report.PDF");
});

test("regex characters in the term are escaped", async () => {
  const { chrome, ctrl } = await open([dl(1, { filename: "C:\\d\\a.b(1).zip" }), dl(2, { filename: "C:\\d\\axb(1).zip" })]);
  await ctrl.search("a.b(1)");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [1]);
  assert.ok(searches(chrome)[0].filenameRegex.startsWith("(?i)a\\.b\\(1\\)"));
});

test("directory-only matches never take a candidate slot: an older real filename is still found", async () => {
  const dirs = Array.from({ length: rec.SCAN_LIMIT + 20 }, (_, i) => dl(i + 1, { filename: "C:\\report-archive\\run" + i + "\\data" + i + ".zip" }));
  const real = dl(10000, { filename: "C:\\old\\Report-final.pdf" });
  const { ctrl } = await open([...dirs, real]);
  await ctrl.search("report");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [10000]);
  assert.equal(ctrl.state.scope, "all");
});

test("names match for Windows, POSIX and bare paths; a term with a separator matches no file name; punctuation stays literal", async () => {
  const items = [
    dl(1, { filename: "/home/u/reports/a.zip" }), dl(2, { filename: "/home/u/b/reports.txt" }), dl(3, { filename: "reports.bin" }),
    dl(4, { filename: "C:/Users/x/reports.md" }), dl(5, { filename: "C:\\w\\reports.md" }),
    dl(6, { filename: "C:\\d\\a+b[1].txt" }), dl(7, { filename: "C:\\d\\aab1.txt" }),
  ];
  const { ctrl } = await open(items);
  await ctrl.search("reports");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [2, 3, 4, 5]);
  await ctrl.search("b/reports");
  assert.deepEqual(ctrl.state.results, []);
  await ctrl.search("u\\b");
  assert.deepEqual(ctrl.state.results, []);
  await ctrl.search("a+b[1]");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [6]);
});

test("only normal completed web downloads are listed", async () => {
  const items = [
    dl(1), dl(2, { state: "in_progress" }), dl(3, { state: "interrupted" }), dl(4, { incognito: true }),
    dl(5, { url: "file:///C:/x.zip" }), dl(6, { danger: "malware" }), dl(7, { finalUrl: "ftp://h/x" }), dl(8, { filename: "" }),
  ];
  const { ctrl } = await open(items);
  await ctrl.search("");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [1]);
});

test("a typed search that fills the scan window can reach the oldest matching filename", async () => {
  const items = Array.from({ length: rec.SCAN_LIMIT + 5 }, (_, i) => dl(i + 1, { filename: "C:\\d\\m" + i + ".zip" }));
  const { chrome, ctrl } = await open(items);
  await ctrl.search("m");
  assert.equal(ctrl.state.scope, "bounded");
  assert.equal(ctrl.state.results.length, rec.SHOW_LIMIT);
  assert.match(rec.scopeText(ctrl.state), /더 보기로 더 오래된 기록을 검색/);
  for (let i = rec.SHOW_LIMIT; i < rec.SCAN_LIMIT; i += rec.SHOW_LIMIT) await ctrl.more();
  assert.equal(searches(chrome).length, 1, "buffered rows need no additional Chromium read");
  assert.equal(ctrl.state.capped, true);
  await ctrl.more();
  assert.deepEqual(ctrl.state.results.map((x) => x.id), items.map((x) => x.id));
  assert.equal(searches(chrome).length, 2);
  assert.equal(searches(chrome)[1].startedBefore, items[rec.SCAN_LIMIT - 2].startTime);
  assert.equal(searches(chrome)[1].limit, rec.SCAN_LIMIT + 1);
  assert.equal(searches(chrome)[1].filenameRegex, searches(chrome)[0].filenameRegex);
  assert.equal(ctrl.state.scope, "all");
  assert.equal(ctrl.state.capped, false);
});

test("each click advances at most one read through empty filtered pages and oversized timestamp ties", async () => {
  const time = "2026-11-20T08:00:00.124Z";
  const count = rec.SCAN_LIMIT * 3 + 3;
  const tied = Array.from({ length: count }, (_, i) => dl(i + 2, {
    startTime: time, danger: i < count - 3 ? "malware" : "safe",
  }));
  tied.push({ ...tied[count - 2] });
  const items = [dl(1), ...tied, dl(count + 2, { startTime: "2026-11-20T08:00:00.123Z" })];
  const { chrome, ctrl } = await open(items);
  await ctrl.search("report");
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [1]);
  for (let i = 1; i <= 2; i += 1) {
    await ctrl.more();
    assert.equal(searches(chrome).length, i + 1);
    assert.deepEqual(ctrl.state.results.map((x) => x.id), [1]);
    assert.equal(ctrl.state.capped, true);
  }
  await ctrl.more();
  assert.deepEqual(searches(chrome).map((q) => q.startedBefore), [
    undefined, "2026-11-20T08:00:00.125Z", "2026-11-20T08:00:00.125Z", "2026-11-20T08:00:00.125Z",
  ]);
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [1, count - 1, count, count + 1, count + 2]);
  assert.equal(ctrl.state.capped, false);
});

test("older read errors preserve visible rows and retry the same cursor", async () => {
  const items = Array.from({ length: rec.SCAN_LIMIT + 1 }, (_, i) => dl(i + 1, {
    incognito: i > 0 && i < rec.SCAN_LIMIT,
  }));
  const opts = {};
  const { chrome, ctrl } = await open(items, opts);
  await ctrl.search("report");
  opts.searchFail = true;
  await ctrl.more();
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [1]);
  assert.equal(ctrl.state.capped, true);
  assert.equal(ctrl.state.failed, false);
  assert.match(ctrl.state.notice.text, /다시 시도/);
  opts.searchFail = false;
  await ctrl.more();
  assert.deepEqual(searches(chrome)[1], searches(chrome)[2]);
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [1, rec.SCAN_LIMIT + 1]);
  assert.equal(ctrl.state.notice, null);
});

test("a pending older read cannot publish after a new term, hide or permission removal", async () => {
  for (const action of ["query", "hide", "revoke"]) {
    const items = Array.from({ length: rec.SCAN_LIMIT + 1 }, (_, i) => dl(i + 1, { incognito: i < rec.SCAN_LIMIT }));
    items.push(dl(rec.SCAN_LIMIT + 2, { filename: "new-result.txt" }));
    const { chrome, ctrl } = await open(items);
    await ctrl.search("report");
    assert.deepEqual(ctrl.state.results, []);
    assert.equal(ctrl.state.capped, true);
    const search = chrome.downloads.search;
    let settle;
    chrome.downloads.search = (q) => q.startedBefore
      ? new Promise((resolve, reject) => { settle = action === "query" ? reject : resolve; })
      : search(q);
    const pending = ctrl.more();
    await ctrl.more(); // A second click cannot start another read or replace its completion handler.
    if (action === "query") await ctrl.search("new-result");
    if (action === "hide") ctrl.setVisible(false);
    if (action === "revoke") {
      chrome.granted = false;
      for (const listener of chrome.listeners.onRemoved) listener({ permissions: ["downloads"] });
    }
    settle([items[rec.SCAN_LIMIT]]);
    await pending;
    assert.deepEqual(ctrl.state.results.map((x) => x.id), action === "query" ? [rec.SCAN_LIMIT + 2] : []);
    assert.equal(ctrl.state.capped, false);
    assert.equal(ctrl.state.loadingMore, false);
    assert.equal(ctrl.state.notice, null);
  }
});

test("an older result snapshot does not restore a record erased while loading", async () => {
  const count = rec.SCAN_LIMIT + 1;
  const items = Array.from({ length: count }, (_, i) => dl(i + 1, {
    startTime: "2026-11-20T08:00:00.124Z", incognito: i > 0 && i < count - 1,
  }));
  const { chrome, ctrl } = await open(items);
  await ctrl.search("report");
  const search = chrome.downloads.search;
  const stale = items.map((item) => ({ ...item }));
  let finish;
  chrome.downloads.search = (q) => q.startedBefore
    ? new Promise((resolve) => { finish = resolve; })
    : search(q);
  const pending = ctrl.more();
  ctrl.askErase(1);
  await ctrl.confirmErase(1);
  assert.deepEqual(ctrl.state.results, []);
  assert.match(ctrl.state.notice.text, /기록에서 지웠습니다/);
  finish(stale);
  await pending;
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [count]);
  assert.match(ctrl.state.notice.text, /기록에서 지웠습니다/);
});

test("a failing search is reported and leaves no results", async () => {
  const { ctrl } = await open([dl(1)], { searchFail: true });
  await ctrl.search("x");
  assert.equal(ctrl.state.failed, true);
  assert.deepEqual(ctrl.state.results, []);
  assert.equal(ctrl.state.notice.error, true);
});

test("without the permission nothing is searched or erased", async () => {
  const { chrome, ctrl } = await open([dl(1)], { granted: false });
  assert.equal(ctrl.state.permission, "missing");
  await ctrl.search("");
  assert.equal(searches(chrome).length, 0);
  assert.equal(erases(chrome).length, 0);
});

test("hiding the page or revoking the permission drops results and ignores a late answer", async () => {
  const { chrome, ctrl } = await open([dl(1)]);
  await ctrl.search("");
  assert.equal(ctrl.state.results.length, 1);
  chrome.granted = false;
  for (const f of chrome.listeners.onRemoved) f();
  await flush();
  assert.deepEqual(ctrl.state.results, []);
  assert.equal(ctrl.state.searched, false);
  chrome.granted = true;
  for (const f of chrome.listeners.onAdded) f();
  await flush();
  const pending = ctrl.search("");
  ctrl.setVisible(false);
  await pending;
  assert.deepEqual(ctrl.state.results, []);
  assert.equal(chrome.listeners.onAdded.size, 0);
});

test("erase needs a confirmation, calls erase({id}) once, and success is claimed only after a reread", async () => {
  const items = [dl(1), dl(2)];
  const { chrome, ctrl } = await open(items);
  await ctrl.search("");
  await ctrl.confirmErase(1);
  assert.equal(erases(chrome).length, 0, "no erase without askErase");
  ctrl.askErase(1);
  assert.equal(erases(chrome).length, 0);
  await ctrl.confirmErase(1);
  assert.deepEqual(erases(chrome), [["erase", { id: 1 }]]);
  assert.deepEqual(items.map((x) => x.id), [2]);
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [2]);
  assert.match(ctrl.state.notice.text, /컴퓨터의 파일은 그대로/);
  assert.equal(ctrl.state.notice.error, false);
  await ctrl.confirmErase(1);
  assert.equal(erases(chrome).length, 1, "a second click finds nothing to confirm");
});

test("hiding and reopening during the final lookup cancels the pending erase", async () => {
  const { chrome, ctrl } = await open([dl(1)]);
  await ctrl.search("");
  ctrl.askErase(1);
  let finish;
  chrome.downloads.search = () => new Promise(resolve => { finish = resolve; });
  const pending = ctrl.confirmErase(1);
  ctrl.setVisible(false);
  ctrl.setVisible(true);
  await flush();
  finish([dl(1)]);
  await pending;
  assert.deepEqual(erases(chrome), []);
});

test("dismissing the confirmation erases nothing", async () => {
  const { chrome, ctrl } = await open([dl(1)]);
  await ctrl.search("");
  ctrl.askErase(1);
  ctrl.dismissErase();
  await ctrl.confirmErase(1);
  assert.equal(erases(chrome).length, 0);
});

test("opening a folder rechecks only the selected visible record and sends Chromium only its id", async () => {
  const items = Array.from({ length: rec.SHOW_LIMIT + 1 }, (_, i) => dl(i + 1));
  const { chrome, ctrl } = await open(items);
  await ctrl.showFolder(1);
  assert.deepEqual(chrome.calls, []);
  await ctrl.search("");
  await ctrl.showFolder(rec.SHOW_LIMIT + 1);
  assert.equal(chrome.calls.length, 1);
  ctrl.more();
  const id = rec.SHOW_LIMIT + 1;
  await ctrl.showFolder(id);
  assert.deepEqual(chrome.calls.slice(1), [["search", { id }], ["show", id]]);
  assert.equal(ctrl.state.notice, null, "the void API cannot confirm the folder opened");
  assert.equal(ctrl.state.results.length, items.length);
});

test("folder actions handle unsupported environments and known or newly missing files", async () => {
  const unsupported = await open([dl(1)], { noShow: true });
  await unsupported.ctrl.search("");
  assert.equal(unsupported.ctrl.canShowFolder(), false);
  await unsupported.ctrl.showFolder(1);
  assert.equal(unsupported.chrome.calls.length, 1);
  assert.match(unsupported.ctrl.state.notice.text, /지원하지 않습니다/);

  const items = [dl(1, { exists: false }), dl(2)];
  const { chrome, ctrl } = await open(items);
  await ctrl.search("");
  await ctrl.showFolder(1);
  assert.equal(chrome.calls.length, 1);
  assert.match(ctrl.state.notice.text, /파일을 찾을 수 없습니다/);
  items[1].exists = false;
  await ctrl.showFolder(2);
  assert.deepEqual(chrome.calls.slice(1), [["search", { id: 2 }]]);
  assert.equal(ctrl.state.results[1].exists, false);
  assert.match(ctrl.state.notice.text, /파일을 찾을 수 없습니다/);
  ctrl.askErase(2);
  await ctrl.confirmErase(2);
  assert.deepEqual(erases(chrome), [["erase", { id: 2 }]]);
});

test("stale folder actions do not show disappeared, renamed or newly ineligible records", async () => {
  const items = [dl(1), dl(2), dl(3), dl(4)];
  const { chrome, ctrl } = await open(items);
  await ctrl.search("");
  items.shift();
  items[0].filename = "C:\\Dir\\renamed.zip";
  items[1].state = "interrupted";
  items[2].endTime = "2026-11-20T11:00:00.000Z";
  await ctrl.showFolder(1);
  assert.match(ctrl.state.notice.text, /이미 사라져/);
  assert.deepEqual(ctrl.state.results.map((x) => x.id), [2, 3, 4]);
  for (const id of [2, 3, 4]) {
    await ctrl.showFolder(id);
    assert.match(ctrl.state.notice.text, /다시 검색/);
  }
  assert.deepEqual(shows(chrome), []);
});

test("a folder action is canceled when the page is hidden during the lookup; duplicate actions are skipped", async () => {
  const { chrome, ctrl } = await open([dl(1)]);
  await ctrl.search("");
  let finish, lookups = 0;
  chrome.downloads.search = () => new Promise((resolve) => { lookups += 1; finish = resolve; });
  const pending = ctrl.showFolder(1);
  await ctrl.showFolder(1);
  ctrl.askErase(1);
  assert.equal(ctrl.state.confirm, null);
  assert.equal(lookups, 1);
  ctrl.setVisible(false);
  ctrl.setVisible(true);
  await flush();
  finish([dl(1)]);
  await pending;
  assert.deepEqual(shows(chrome), []);
  assert.equal(ctrl.state.notice, null);
});

test("a folder API error is reported without leaking the path", async () => {
  const { chrome, ctrl } = await open([dl(1)], { showFail: true });
  await ctrl.search("");
  await ctrl.showFolder(1);
  assert.deepEqual(shows(chrome), [["show", 1]]);
  assert.deepEqual(ctrl.state.notice, { text: "저장 폴더를 열지 못했습니다.", error: true });
  assert.equal(ctrl.state.busy.has(1), false);
});

test("a changed item is not erased: renamed, no longer complete, or already gone", async () => {
  for (const mutate of [(x) => { x.filename = "C:\\d\\other.zip"; }, (x) => { x.state = "in_progress"; }, (x) => { x.incognito = true; }]) {
    const items = [dl(1)];
    const { chrome, ctrl } = await open(items);
    await ctrl.search("");
    ctrl.askErase(1);
    mutate(items[0]);
    await ctrl.confirmErase(1);
    assert.equal(erases(chrome).length, 0);
    assert.equal(ctrl.state.notice.error, true);
    assert.equal(items.length, 1);
  }
  const items = [dl(1)];
  const { chrome, ctrl } = await open(items);
  await ctrl.search("");
  ctrl.askErase(1);
  items.length = 0;
  await ctrl.confirmErase(1);
  assert.equal(erases(chrome).length, 0);
  assert.deepEqual(ctrl.state.results, []);
  assert.match(ctrl.state.notice.text, /이미 사라져/);
});

test("an erase that has no effect or throws is not reported as success", async () => {
  let r = await open([dl(1)], { noEffect: true });
  await r.ctrl.search(""); r.ctrl.askErase(1); await r.ctrl.confirmErase(1);
  assert.equal(r.ctrl.state.notice.error, true);
  assert.match(r.ctrl.state.notice.text, /남아 있/);
  assert.equal(r.ctrl.state.results.length, 1);
  r = await open([dl(1)], { eraseFail: true });
  await r.ctrl.search(""); r.ctrl.askErase(1); await r.ctrl.confirmErase(1);
  assert.equal(r.ctrl.state.notice.error, true);
  assert.match(r.ctrl.state.notice.text, /지우지 못했습니다/);
  assert.equal(r.ctrl.state.results.length, 1);
});

test("the file's fate is stated, including when it is already missing", () => {
  assert.match(rec.fileNote({ exists: true }), /파일은 지워지지 않고 그대로/);
  assert.match(rec.fileNote({ exists: undefined }), /그대로 남습니다/);
  assert.match(rec.fileNote({ exists: false }), /찾을 수 없습니다/);
});

test("page wiring: scoped to the queue page, same permission, native link kept, keyboard-usable form", () => {
  const html = fs.readFileSync(path.join(EXT, "download-queue.html"), "utf8");
  const js = fs.readFileSync(path.join(EXT, "download-records.js"), "utf8");
  assert.match(html, /<script src="download-records\.js"><\/script>/);
  assert.match(html, /id="dq-native"/);
  assert.match(html, /<form id="dr-form"[^>]*role="search"/);
  assert.match(html, /<label for="dr-query">/);
  assert.match(html, /id="dr-submit"[^>]*type="submit"/);
  assert.match(html, /id="dr-list"/);
  assert.deepEqual(rec.PERMISSION, { permissions: ["downloads"] });
  assert.ok(!/permissions\.request|setInterval|fetch\(|XMLHttpRequest|\.open\(|removeFile|openNew|chrome\.storage|sendMessage/.test(js));
  assert.ok(!/downloads\.(open|showDefaultFolder|removeFile|acceptDanger|setShelfEnabled)\b/.test(js));
  assert.match(js, /button\("", "저장 폴더 열기", \(\) => ctrl\.showFolder\(id\)\)/);
  assert.match(js, /downloads\.show\(id\)/);
  assert.match(js, /downloads\.erase\(\{ id \}\)/);
});
