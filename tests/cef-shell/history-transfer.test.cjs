"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const ht = require("../../cef-host/extension/history-transfer.js");
const D = require("./fake-dom.cjs");

const tick = () => new Promise((r) => setImmediate(r));
const usec = (y, m, d, h = 0) => new Date(y, m - 1, d, h).getTime() * 1000;
const NAMES = ["file", "status", "summary", "filter", "list", "pager", "previous", "next", "page", "go", "range", "select-all", "deselect-matches", "select-none", "count", "import",
  "confirm", "confirm-text", "confirm-yes", "confirm-cancel", "progress", "progress-text", "stop", "retry", "clear", "tools",
  "source-scan", "source-picker", "source", "source-preview", "source-cancel"];

function fileOf(obj, size) {
  const text = typeof obj === "string" ? obj : JSON.stringify(obj);
  return { name: "history.json", size: size === undefined ? text.length : size, text: async () => text };
}
const ROWS = [
  { url: "https://a.test/1", title: "<img onerror=x>", time_usec: usec(2026, 1, 3), ignored: "x" },
  { url: "https://b.test/2", title: "B", time_usec: String(usec(2026, 1, 1)) },
  { url: "https://c.test/3", title: "C", time_usec: usec(2026, 1, 2) },
];

function page({ getVisits, addUrl, locks, debounceMs = 250, noApi = false, installedApi } = {}) {
  const doc = D.makeDoc();
  const nodes = Object.fromEntries(NAMES.map((n) => [n, doc.createElement(n === "file" || n === "filter" ? "input" : "div")]));
  doc.getElementById = (id) => nodes[id.slice(3)];
  const win = D.fakeWin();
  const calls = { visits: [], added: [], other: [] };
  const historyApi = noApi ? {} : {
    getVisits: async (q) => { calls.visits.push(q.url); return getVisits ? getVisits(q) : []; },
    addUrl: async (q) => { calls.added.push(q.url); if (addUrl) return addUrl(q); },
    search: async () => { calls.other.push("search"); return []; },
    deleteUrl: async () => { calls.other.push("deleteUrl"); },
    deleteRange: async () => { calls.other.push("deleteRange"); },
  };
  ht.mount({ doc, win, historyApi, locks, debounceMs, installedApi });
  return { nodes, win, calls };
}
async function pick(p, file) { p.nodes.file.files = file ? [file] : []; await p.nodes.file.fire("change"); }
const rows = (p) => p.nodes.list.children.map((li) => li.children[0]);
const box = (row) => row.children[0];
const urlOf = (row) => row.children[1].children[1].textContent;
async function choose(p, urls) {
  for (const r of rows(p)) if (urls.includes(urlOf(r))) { box(r).checked = true; await box(r).fire("change"); }
}

test("parse: reads only url/title/time_usec of 'Browser History', converts microseconds, counts categories", () => {
  const r = ht.parseExport(JSON.stringify({
    "Browser History": [
      ...ROWS,
      { url: "https://a.test/1", title: "newer", time_usec: usec(2026, 2, 1) },   // duplicate: newest kept
      { url: "chrome://settings", time_usec: usec(2026, 1, 1) },                  // omitted
      { url: "javascript:alert(1)", time_usec: usec(2026, 1, 1) },                // omitted
      { url: "https://user:pw@secret.test/", time_usec: usec(2026, 1, 1) },       // omitted (userinfo)
      { url: "not a url", time_usec: usec(2026, 1, 1) },                          // invalid
      { url: "https://d.test/", time_usec: "abc" },                               // invalid time
      { url: "https://d.test/", time_usec: -5 },                                  // invalid time
      null,
    ],
    "Other Field": [{ url: "https://never.test/", time_usec: 1 }],
  }));
  assert.deepEqual(r.stats, { total: 11, scanned: 11, valid: 3, omitted: 3, invalid: 4, duplicates: 1, overLimit: 0 });
  assert.deepEqual(r.entries.map((e) => e.url), ["https://a.test/1", "https://c.test/3", "https://b.test/2"]);
  assert.equal(r.entries[0].ms, new Date(2026, 1, 1).getTime());
  assert.equal(r.entries[0].title, "newer");
  assert.ok(!r.entries.some((e) => e.url.includes("never")));
  assert.deepEqual(Object.keys(r.entries[0]).sort(), ["ms", "title", "url"]);
});

test("parse: wrong shape and bad JSON give Korean errors; row limit is counted not read", () => {
  assert.match(ht.parseExport("{").error, /JSON/);
  assert.match(ht.parseExport("[]").error, /Browser History/);
  assert.match(ht.parseExport('{"Browser History": 5}').error, /Browser History/);
  const r = ht.parseExport(JSON.stringify({ "Browser History": ROWS }), { maxRows: 2 });
  assert.equal(r.stats.scanned, 2);
  assert.equal(r.stats.overLimit, 1);
  assert.equal(r.entries.length, 2);
});

test("preview: nothing is selected or written by default, titles render as text, unrelated history APIs are untouched", async () => {
  const p = page();
  await pick(p, fileOf({ "Browser History": ROWS }));
  assert.equal(rows(p).length, 3);
  assert.equal(urlOf(rows(p)[0]), "https://a.test/1");
  assert.equal(rows(p)[0].children[1].children[0].textContent, "<img onerror=x>");
  assert.match(rows(p)[0].children[1].children[2].textContent, /원래 방문 2026-01-03 00:00:00/);
  assert.ok(rows(p).every((r) => box(r).checked === false));
  assert.equal(p.nodes.import.disabled, true);
  assert.match(p.nodes.summary.textContent, /가져올 수 있는 주소 3개/);
  assert.match(p.nodes.summary.textContent, /기본으로 선택된 주소는 없습니다/);
  assert.deepEqual(p.calls.added, []);
  assert.deepEqual(p.calls.visits, []);
  assert.deepEqual(p.calls.other, []);
});

test("filter narrows the list and select-all applies only to the filtered addresses", async () => {
  const p = page();
  await pick(p, fileOf({ "Browser History": ROWS }));
  p.nodes.filter.value = "b.test";
  await p.nodes.filter.fire("input");
  p.win.runTimers();
  assert.deepEqual(rows(p).map(urlOf), ["https://b.test/2"]);
  await p.nodes["select-all"].click();
  assert.match(p.nodes.count.textContent, /선택한 주소 1개/);
  p.nodes.filter.value = "";
  await p.nodes.filter.fire("keydown", { key: "Enter" });
  assert.equal(rows(p).length, 3);
  assert.equal(rows(p).filter((r) => box(r).checked).length, 1);
});

test("bulk selection and confirmation use the search just typed before its timer fires", async () => {
  const p = page();
  await pick(p, fileOf({ "Browser History": ROWS }));
  p.nodes.filter.value = "b.test";
  await p.nodes.filter.fire("input");
  await p.nodes["select-all"].click();
  assert.match(p.nodes.count.textContent, /선택한 주소 1개/);
  p.nodes.filter.value = "c.test";
  await p.nodes.filter.fire("input");
  await p.nodes.import.click();
  p.win.runTimers();
  assert.equal(p.nodes.confirm.hidden, false);
  assert.match(p.nodes["confirm-text"].textContent, /현재 검색 조건 밖의 주소 1개/);
  assert.deepEqual(p.calls.added, []);
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, ["https://b.test/2"]);
});

test("remove matching selections across pages while keeping addresses outside the search", async () => {
  const p = page();
  const many = Array.from({ length: 125 }, (_, i) => ({
    url: "https://omit.test/" + i, title: "제외", time_usec: usec(2026, 1, 1) + i * 1000
  }));
  await pick(p, fileOf({ "Browser History": [...many, ROWS[0]] }));
  await p.nodes["select-all"].click();
  p.nodes.filter.value = "omit.test";
  await p.nodes.filter.fire("input");
  await p.nodes["deselect-matches"].click();
  assert.match(p.nodes.count.textContent, /선택한 주소 1개/);
  await p.nodes.import.click();
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, [ROWS[0].url]);
});

test("confirm is required, states the import-time caveat first, cancel adds nothing", async () => {
  const p = page();
  await pick(p, fileOf({ "Browser History": ROWS }));
  await choose(p, ["https://a.test/1"]);
  assert.equal(p.nodes.import.disabled, false);
  await p.nodes.import.click();
  assert.equal(p.nodes.confirm.hidden, false);
  assert.match(p.nodes["confirm-text"].textContent, /원래 방문 시각·제목·방문 횟수를 남기지 않고.*지금 시각/);
  assert.equal(p.nodes.confirm.doc.activeElement, p.nodes["confirm-cancel"]);
  assert.deepEqual(p.calls.added, []);
  await p.nodes["confirm-cancel"].click();
  assert.equal(p.nodes.confirm.hidden, true);
  assert.deepEqual(p.calls.added, []);
  await p.nodes.import.click();
  await box(rows(p)[1]).fire("change"); // selection change closes the confirmation
  assert.equal(p.nodes.confirm.hidden, true);
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, []);
});

test("import adds selected, previously missing addresses oldest first, rechecking right before each add", async () => {
  const existing = new Set(["https://c.test/3"]);
  const p = page({ getVisits: ({ url }) => (existing.has(url) ? [{ visitTime: 1 }] : []), addUrl: ({ url }) => { existing.add(url); } });
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  await p.nodes.import.click();
  await Promise.all([p.nodes["confirm-yes"].click(), p.nodes["confirm-yes"].click()]);
  assert.deepEqual(p.calls.added, ["https://b.test/2", "https://a.test/1"], "chronological, existing address skipped, one run");
  assert.deepEqual(p.calls.visits, ["https://b.test/2", "https://c.test/3", "https://a.test/1"]);
  assert.match(p.nodes.status.textContent, /완료: 추가 2개 · 이미 있어 건너뜀 1개 · 실패 0개/);
  assert.match(rows(p)[0].children[1].children[2].textContent, /가져옴/);
  assert.equal(box(rows(p)[0]).disabled, true);
  assert.equal(p.nodes.import.disabled, true, "imported addresses leave the selection");
  assert.deepEqual(p.calls.other, []);
});

test("an address that another page added meanwhile is not added again", async () => {
  let n = 0;
  const p = page({ getVisits: ({ url }) => (url === "https://a.test/1" && n++ >= 0 ? [{ visitTime: 5 }] : []) });
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  await p.nodes.import.click();
  await p.nodes["confirm-yes"].click();
  assert.ok(!p.calls.added.includes("https://a.test/1"));
  assert.equal(p.calls.added.length, 2);
});

test("partial failure keeps failed addresses selectable for retry, which rechecks and adds only what is missing", async () => {
  const store = new Set();
  let failB = true;
  const p = page({
    getVisits: ({ url }) => (store.has(url) ? [{ visitTime: 1 }] : []),
    addUrl: ({ url }) => { if (url === "https://b.test/2" && failB) throw new Error("x"); store.add(url); },
  });
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  await p.nodes.import.click();
  await p.nodes["confirm-yes"].click();
  assert.match(p.nodes.status.textContent, /추가 2개.*실패 1개/);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes.retry.hidden, false);
  failB = false;
  const before = p.calls.added.length;
  await p.nodes.retry.click();
  assert.deepEqual(p.calls.added.slice(before), ["https://b.test/2"], "only the failed address is added");
  assert.match(p.nodes.status.textContent, /추가 1개/);
  assert.equal(p.nodes.retry.hidden, true);
});

test("a getVisits failure never adds that address (no blind add)", async () => {
  const p = page({ getVisits: () => { throw new Error("busy"); } });
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  await p.nodes.import.click();
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, []);
  assert.match(p.nodes.status.textContent, /실패 3개/);
});

test("Web Locks: a held lock stops the run before any write; a granted lock runs under the shared name", async () => {
  const seen = [];
  const busy = { request: async (name, opts, cb) => { seen.push([name, opts]); return cb(null); } };
  const p = page({ locks: busy });
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  await p.nodes.import.click();
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(seen, [[ht.LOCK_NAME, { ifAvailable: true }]]);
  assert.deepEqual(p.calls.visits.concat(p.calls.added), []);
  assert.match(p.nodes.status.textContent, /다른 방문 기록 가져오기가 진행 중/);
  assert.equal(p.nodes.retry.hidden, false);
  const free = { request: async (name, opts, cb) => cb({ name }) };
  const q = page({ locks: free });
  await pick(q, fileOf({ "Browser History": ROWS }));
  await q.nodes["select-all"].click();
  await q.nodes.import.click();
  await q.nodes["confirm-yes"].click();
  assert.equal(q.calls.added.length, 3);
});

test("progress is shown, controls lock while running, and Stop leaves the rest retryable", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  const p = page({ addUrl: async ({ url }) => { if (url === "https://b.test/2") await gate; } });
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  await p.nodes.import.click();
  const run = p.nodes["confirm-yes"].click();
  await tick();
  assert.equal(p.nodes.progress.hidden, false);
  assert.equal(p.nodes.stop.hidden, false);
  assert.equal(p.nodes.file.disabled, true);
  assert.equal(p.nodes.import.disabled, true);
  assert.match(p.nodes["progress-text"].textContent, /0\/3/);
  await p.nodes.stop.click();
  release();
  await run;
  assert.deepEqual(p.calls.added, ["https://b.test/2"]);
  assert.match(p.nodes.status.textContent, /중단됨: 추가 1개.*남은 주소 2개/);
  assert.equal(p.nodes.retry.hidden, false);
  assert.equal(p.nodes.file.disabled, false);
});

test("stale file selection: a slow earlier read cannot replace the newer file; cancel and clear reset", async () => {
  const p = page();
  let release;
  const slow = { name: "old.json", size: 10, text: () => new Promise((r) => { release = r; }) };
  p.nodes.file.files = [slow];
  const first = p.nodes.file.fire("change");
  await tick();
  await pick(p, fileOf({ "Browser History": [ROWS[1]] }));
  release(JSON.stringify({ "Browser History": ROWS }));
  await first;
  assert.deepEqual(rows(p).map(urlOf), ["https://b.test/2"]);
  await pick(p, null);
  assert.equal(rows(p).length, 0);
  assert.match(p.nodes.status.textContent, /취소/);
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes.clear.click();
  assert.equal(rows(p).length, 0);
  assert.equal(p.nodes.tools.hidden, true);
});

const SOURCES = [
  { id: "chromium-profile", label: "Chrome · 작업 프로필", kind: "chromium" },
  { id: "firefox-profile", label: "Firefox · <개인 프로필>", kind: "firefox" },
];
const reply = (json) => ({ status: 200, json });
async function chooseSource(p, id) {
  p.nodes.source.value = id;
  await p.nodes.source.fire("change");
}

test("installed profiles: list on click, read only the chosen source on preview, import only selected addresses after confirmation", async () => {
  const requests = [];
  const p = page({ installedApi: async (method, path, body) => {
    requests.push([method, path, body]);
    return body.op === "list" ? reply({ sources: SOURCES }) : reply({ rows: ROWS, truncated: true });
  } });
  assert.deepEqual(requests, []);
  assert.equal(p.nodes["source-picker"].hidden, true);
  p.nodes["source-scan"].focus();
  await p.nodes["source-scan"].click();
  assert.deepEqual(requests, [["POST", "/v1/history-sources", { op: "list" }]]);
  assert.equal(p.nodes.source.doc.activeElement, p.nodes.source);
  assert.deepEqual(p.nodes.source.children.slice(1).map((option) => option.textContent), SOURCES.map((source) => source.label));
  assert.equal(p.nodes["source-preview"].disabled, true);
  await chooseSource(p, "firefox-profile");
  assert.equal(requests.length, 1);
  assert.equal(rows(p).length, 0);
  p.nodes["source-preview"].focus();
  await p.nodes["source-preview"].click();
  assert.deepEqual(requests[1], ["POST", "/v1/history-sources", { op: "read", id: "firefox-profile" }]);
  assert.equal(p.nodes.filter.doc.activeElement, p.nodes.filter);
  assert.match(p.nodes.summary.textContent, /Firefox · <개인 프로필>.*일부 방문 기록/);
  assert.match(rows(p)[0].children[1].children[2].textContent, /원래 방문 2026-01-03 00:00:00/);
  assert.ok(rows(p).every((row) => !box(row).checked));
  await choose(p, ["https://b.test/2"]);
  await p.nodes.import.click();
  assert.deepEqual(p.calls.added, []);
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, ["https://b.test/2"]);
});

test("changing profiles, closing the picker, and switching to a file discard stale profile previews", async () => {
  let finishRead;
  const p = page({ installedApi: async (_method, _path, body) =>
    body.op === "list" ? reply({ sources: SOURCES }) : new Promise((resolve) => { finishRead = resolve; }) });
  await p.nodes["source-scan"].click();
  await chooseSource(p, SOURCES[0].id);
  const first = p.nodes["source-preview"].click();
  await chooseSource(p, SOURCES[1].id);
  finishRead(reply({ rows: ROWS }));
  await first;
  assert.equal(rows(p).length, 0);
  const second = p.nodes["source-preview"].click();
  finishRead(reply({ rows: ROWS }));
  await second;
  await choose(p, [ROWS[0].url]);
  await p.nodes.import.click();
  const third = p.nodes["source-preview"].click();
  assert.equal(p.nodes.confirm.hidden, true);
  await pick(p, fileOf({ "Browser History": [ROWS[1]] }));
  finishRead(reply({ rows: ROWS }));
  await third;
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, []);
  assert.deepEqual(rows(p).map(urlOf), [ROWS[1].url]);
  assert.equal(p.nodes["source-picker"].hidden, true);
  await p.nodes["source-scan"].click();
  await chooseSource(p, SOURCES[0].id);
  const fourth = p.nodes["source-preview"].click();
  await p.nodes["source-cancel"].click();
  finishRead(reply({ rows: ROWS }));
  await fourth;
  assert.equal(rows(p).length, 0);
  assert.equal(p.nodes["source-picker"].hidden, true);
});

test("a closed or failed installed profile search leaves the preview empty and the search retryable", async () => {
  let finishSearch;
  const p = page({ installedApi: () => new Promise((resolve) => { finishSearch = resolve; }) });
  const first = p.nodes["source-scan"].click();
  await p.nodes["source-cancel"].click();
  finishSearch(reply({ sources: SOURCES }));
  await first;
  assert.equal(p.nodes["source-picker"].hidden, true);
  const second = p.nodes["source-scan"].click();
  finishSearch({ status: 403, json: null });
  await second;
  assert.equal(p.nodes["source-scan"].disabled, false);
  assert.match(p.nodes.status.textContent, /브라우저 프로필을 찾지 못했습니다/);
  assert.equal(p.nodes.status.getAttribute("role"), "alert");
  assert.deepEqual(p.calls.added, []);
});

test("profile preview shows actionable native errors, suppresses diagnostic paths and reports a truncated empty preview", async () => {
  const actionable = "원본 브라우저를 완전히 종료한 뒤 방문 기록을 다시 불러오세요.";
  let result = { status: 422, json: { ok: false, error: actionable } };
  const p = page({ installedApi: async (_method, _path, body) =>
    body.op === "list" ? reply({ sources: SOURCES }) : result });
  await p.nodes["source-scan"].click();
  await chooseSource(p, SOURCES[0].id);
  await p.nodes["source-preview"].click();
  assert.equal(p.nodes.status.textContent, actionable);
  result = { status: 500, json: { ok: false, error: "방문 기록 오류 C:/Users/Private/History" } };
  await p.nodes["source-preview"].click();
  assert.match(p.nodes.status.textContent, /선택한 프로필의 방문 기록을 읽지 못했습니다/);
  assert.doesNotMatch(p.nodes.status.textContent, /Private/);
  result = reply({ rows: [], truncated: true });
  await p.nodes["source-preview"].click();
  assert.match(p.nodes.status.textContent, /읽기 한도 내에서/);
  assert.equal(p.nodes.tools.hidden, true);
  assert.deepEqual(p.calls.added, []);
});

test("oversized, unreadable and malformed files are refused with a Korean error and read nothing", async () => {
  const p = page();
  await pick(p, fileOf("{}", ht.limits.MAX_BYTES + 1));
  assert.match(p.nodes.status.textContent, /너무 큽니다/);
  await pick(p, { name: "x.json", size: 5, text: async () => { throw new Error("io"); } });
  assert.match(p.nodes.status.textContent, /읽지 못했습니다/);
  await pick(p, fileOf("not json"));
  assert.match(p.nodes.status.textContent, /JSON/);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes.tools.hidden, true);
});

test("all import pages stay reachable and only explicitly selected addresses are added", async () => {
  const many = Array.from({ length: 1501 }, (_, i) => ({ url: `https://h.test/p${i}`, title: `t${i}`, time_usec: usec(2026, 1, 1) + i * 1000 }));
  const p = page();
  await pick(p, fileOf({ "Browser History": many }));
  assert.equal(rows(p).length, ht.limits.PAGE);
  assert.equal(p.nodes.previous.disabled, true);
  await choose(p, [many[1500].url]);
  p.nodes.page.value = "11";
  await p.nodes.go.click();
  assert.equal(urlOf(rows(p)[0]), many[500].url);
  await p.nodes.next.click();
  await p.nodes.previous.click();
  assert.equal(p.nodes.range.textContent, "1001–1100 / 1501개");
  await choose(p, [many[500].url]);
  p.nodes.page.value = "16";
  await p.nodes.go.click();
  assert.equal(rows(p).length, 1);
  assert.equal(urlOf(rows(p)[0]), many[0].url);
  assert.equal(p.nodes.next.disabled, true);
  p.nodes.page.value = "17";
  await p.nodes.go.click();
  assert.equal(urlOf(rows(p)[0]), many[0].url);
  assert.match(p.nodes.status.textContent, /1에서 16 사이/);
  p.nodes.filter.value = "t1500";
  await p.nodes.filter.fire("input");
  p.win.runTimers();
  assert.equal(p.nodes.page.value, "1");
  assert.equal(p.nodes.pager.hidden, true);
  assert.equal(box(rows(p)[0]).checked, true);
  assert.deepEqual(p.calls.added, []);
  await p.nodes.import.click();
  await p.nodes["confirm-yes"].click();
  assert.deepEqual(p.calls.added, [many[500].url, many[1500].url]);
  p.nodes.filter.value = "";
  await p.nodes.filter.fire("input");
  p.win.runTimers();
  await p.nodes["select-all"].click();
  assert.match(p.nodes.count.textContent, /선택한 주소 1499개/);
});

test("without getVisits/addUrl the page can preview but never import", async () => {
  const p = page({ noApi: true });
  assert.match(p.nodes.status.textContent, /사용할 수 없습니다/);
  await pick(p, fileOf({ "Browser History": ROWS }));
  await p.nodes["select-all"].click();
  assert.equal(p.nodes.import.disabled, true);
});
