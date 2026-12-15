"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const hv = require("../../cef-host/extension/history-visits.js");
const he = require("../../cef-host/extension/history-export.js");
const ht = require("../../cef-host/extension/history-transfer.js");
const D = require("./fake-dom.cjs");

const at = (y, m, d, h = 0) => new Date(y, m - 1, d, h).getTime();
const NOW = at(2026, 11, 20, 15);
const IN = at(2026, 11, 20, 9);

const VIEW_IDS = ["today", "yesterday", "week", "month", "custom", "custom-box", "from", "to", "apply", "range-label", "query", "status",
  "results", "more", "detail", "detail-url", "detail-summary", "detail-list", "open"];
const EXPORT_IDS = ["build", "build-all", "cancel", "status", "preview", "summary", "download", "discard"];

function page({ search, getVisits, saved = [], failDownload = false } = {}) {
  const doc = D.makeDoc();
  const nodes = {};
  for (const n of VIEW_IDS) nodes[`hv-${n}`] = doc.createElement("div");
  for (const n of EXPORT_IDS) nodes[`he-${n}`] = doc.createElement("div");
  doc.getElementById = (id) => nodes[id];
  const calls = { search: [], visits: [], writes: [], active: 0, maxActive: 0 };
  const historyApi = {
    search: async (q) => { calls.search.push(q); return search ? search(q) : []; },
    getVisits: async (q) => {
      calls.visits.push(q);
      calls.active += 1; calls.maxActive = Math.max(calls.maxActive, calls.active);
      await new Promise((r) => setImmediate(r));
      calls.active -= 1;
      return getVisits ? getVisits(q) : [{ visitTime: IN }];
    },
    addUrl: async (q) => { calls.writes.push(["addUrl", q]); },
    deleteUrl: async (q) => { calls.writes.push(["deleteUrl", q]); },
    deleteRange: async (q) => { calls.writes.push(["deleteRange", q]); },
  };
  const win = D.fakeWin();
  const exporter = (view) => he.attach({
    doc, win, historyApi,
    download: (text, name) => { if (failDownload) throw new Error("x"); saved.push({ text, name }); },
  }, view);
  const ready = hv.mount({ doc, win, historyApi, now: () => NOW, debounceMs: 250, exporter });
  const n = (k) => nodes[`hv-${k}`], e = (k) => nodes[`he-${k}`];
  return { n, e, win, calls, saved, ready };
}

const rows = (urls) => urls.map((url, i) => ({ url, title: `T${i}`, lastVisitTime: IN }));

test("wiring: new script and controls exist, loaded before history-visits.js, no new permission", () => {
  const html = fs.readFileSync(path.join(__dirname, "../../cef-host/extension/history-visits.html"), "utf8");
  for (const id of EXPORT_IDS) assert.ok(html.includes(`id="he-${id}"`), id);
  assert.ok(html.indexOf("history-export.js") < html.indexOf("history-visits.js"));
  assert.ok(html.includes("history-transfer.js"));
  const js = fs.readFileSync(path.join(__dirname, "../../cef-host/extension/history-export.js"), "utf8");
  assert.doesNotMatch(js, /innerHTML|fetch\(|XMLHttpRequest|chrome\.downloads|localStorage|chrome\.storage|addUrl|deleteUrl|deleteRange/);
});

test("page load, typing and preview write nothing; download only after the explicit click", async () => {
  const p = page({ search: () => rows(["https://a.test/1"]) });
  await p.ready;
  assert.equal(p.saved.length, 0);
  assert.equal(p.calls.visits.length, 0, "no getVisits on load");
  p.n("query").value = "a";
  await p.n("query").fire("input");
  assert.equal(p.calls.visits.length, 0, "typing reads nothing");
  p.win.runTimers();
  await p.ready;
  await new Promise((r) => setImmediate(r));
  await p.e("build").click();
  assert.equal(p.saved.length, 0, "preview creates no file");
  assert.deepEqual(p.calls.writes, []);
  assert.equal(p.e("preview").hidden, false);
  await p.e("download").click();
  assert.equal(p.saved.length, 1);
  assert.deepEqual(p.calls.writes, [], "never writes history");
  assert.match(p.saved[0].name, /^naru-history-2026-11-20\.json$/);
});

test("only displayed addresses, exact interval, credential/non-web filtered, original time in usec, deterministic", async () => {
  const OUT = at(2026, 11, 19, 23);
  const EDGE_END = at(2026, 11, 21);
  const VISITS = {
    "https://a.test/": [{ visitTime: IN + 1.5 }, { visitTime: OUT }, { visitTime: EDGE_END }, { visitTime: at(2026, 11, 20, 0) }],
    "https://b.test/": [{ visitTime: IN }],
  };
  const p = page({
    search: () => [
      { url: "https://b.test/", title: "B" }, { url: "https://a.test/", title: "A" },
      { url: "https://u:p@secret.test/", title: "S" }, { url: "chrome://settings/", title: "C" },
      { url: "https://a.test/", title: "dup" },
    ],
    getVisits: ({ url }) => VISITS[url] || [{ visitTime: IN }],
  });
  await p.ready;
  await p.e("build").click();
  const asked = p.calls.visits.map((c) => c.url).sort();
  assert.deepEqual(asked, ["https://a.test/", "https://b.test/"], "other/credential/non-web URLs never read");
  assert.ok(p.calls.maxActive <= 4);
  await p.e("download").click();
  const data = JSON.parse(p.saved[0].text);
  assert.deepEqual(Object.keys(data), ["Browser History"]);
  assert.deepEqual(data["Browser History"], [
    { url: "https://a.test/", title: "A", time_usec: at(2026, 11, 20, 0) * 1000 },
    { url: "https://b.test/", title: "B", time_usec: IN * 1000 },
    { url: "https://a.test/", title: "A", time_usec: Math.round((IN + 1.5) * 1000) },
  ].sort((x, y) => x.time_usec - y.time_usec));
  assert.doesNotMatch(p.saved[0].text, /secret|chrome:|OUT/);
  assert.match(p.e("summary").textContent || "", /^$/, "summary cleared after save");
  // history-transfer can read it back with original times
  const parsed = ht.parseExport(p.saved[0].text);
  assert.equal(parsed.stats.valid, 2);
  assert.equal(parsed.entries.find((x) => x.url === "https://b.test/").ms, IN);
});

test("whole-range export uses the applied search and includes addresses past the visible list", async () => {
  const start = at(2026, 11, 19), end = at(2026, 11, 21);
  const matches = rows(Array.from({ length: 150 }, (_, i) => `https://match.test/${i}`));
  const data = [
    { url: "chrome://settings/" },
    { url: "https://u:p@secret.test/" },
    ...matches,
  ];
  const p = page({
    search: (q) => q.text === "match" && q.startTime === start && q.endTime === end ? data.slice(0, q.maxResults) : [],
    getVisits: () => [{ visitTime: start - 1 }, { visitTime: start }, { visitTime: IN + 1.5 }, { visitTime: end }],
  });
  await p.ready;
  await p.n("custom").click();
  p.n("from").value = "2026-11-19";
  p.n("to").value = "2026-11-20";
  p.n("query").value = "  match  ";
  await p.n("apply").click();
  const shown = p.n("results").children.length;
  assert.ok(shown <= hv.MAX_RESULTS && shown < matches.length);
  assert.equal(p.n("more").hidden, false);
  assert.equal(p.calls.search.length, 3, "full export does not search automatically");
  assert.equal(p.calls.visits.length, 0);
  await p.e("build-all").click();
  assert.deepEqual(p.calls.search.at(-1), { text: "match", startTime: start, endTime: end, maxResults: he.limits.MAX_URLS + 1 });
  assert.equal(p.n("results").children.length, shown, "export does not grow the list");
  assert.deepEqual(p.calls.visits, matches.map(({ url }) => ({ url })));
  assert.ok(p.calls.maxActive <= 4);
  assert.match(p.e("summary").textContent, /기간·검색 결과 전체 · 주소 150개 · 방문 300회/);
  assert.match(p.e("summary").textContent, /검색어 "match"/);
  assert.match(p.e("summary").textContent, /로그인 정보가 들어 있어 제외한 주소 1개/);
  assert.match(p.e("summary").textContent, /http·https가 아니어서 제외한 주소 1개/);
  assert.deepEqual(p.saved, []);
  await p.e("download").click();
  assert.equal(p.saved[0].name, "naru-history-2026-11-19_2026-11-20.json");
  const exported = JSON.parse(p.saved[0].text)["Browser History"];
  assert.equal(exported.length, 300);
  assert.deepEqual(exported.filter(({ url }) => url === matches.at(-1).url), [
    { url: matches.at(-1).url, title: matches.at(-1).title, time_usec: start * 1000 },
    { url: matches.at(-1).url, title: matches.at(-1).title, time_usec: Math.round((IN + 1.5) * 1000) },
  ]);
  assert.deepEqual(p.calls.writes, []);
  const searches = p.calls.search.length;
  const visibleMatches = matches.slice(0, hv.MAX_RESULTS - 2);
  await p.e("build").click();
  assert.equal(p.calls.search.length, searches, "displayed export uses the visible list directly");
  assert.deepEqual(p.calls.visits.slice(matches.length), visibleMatches.map(({ url }) => ({ url })));
  assert.match(p.e("summary").textContent, /화면에 표시된 주소/);
});

test("whole-range search is invalidated by cancellation, query edits and unapplied date edits", async () => {
  let release;
  const p = page({
    search: (q) => q.maxResults === he.limits.MAX_URLS + 1
      ? new Promise((resolve) => { release = resolve; })
      : rows(["https://a.test/"]),
  });
  await p.ready;
  const cancelled = p.e("build-all").click();
  await p.e("cancel").click();
  release(rows(["https://stale.test/"]));
  await cancelled;
  assert.equal(p.e("preview").hidden, true);
  assert.match(p.e("status").textContent, /취소/);

  const oldQuery = p.e("build-all").click();
  p.n("query").value = "updated";
  await p.n("query").fire("input");
  assert.equal(p.e("build-all").disabled, true);
  release(rows(["https://stale.test/"]));
  await oldQuery;
  assert.equal(p.calls.visits.length, 0, "stale searches never start reading visits");
  assert.equal(p.e("preview").hidden, true);

  await p.n("custom").click();
  const preview = p.e("build-all").click();
  release(rows(["https://a.test/"]));
  await preview;
  assert.equal(p.e("preview").hidden, false);
  p.n("to").value = "2026-11-22";
  await p.n("to").fire("input");
  assert.equal(p.e("build-all").disabled, true);
  assert.equal(p.e("preview").hidden, true);
  await p.e("download").click();
  assert.deepEqual(p.saved, []);
});

test("preview shows address count, visit count, range, skips; text only", async () => {
  const p = page({
    search: () => rows(["https://a.test/", "https://bad.test/", "https://u:p@x.test/"]),
    getVisits: ({ url }) => { if (url.includes("bad")) throw new Error("x"); return [{ visitTime: IN }, { visitTime: IN + 1000 }]; },
  });
  await p.ready;
  p.n("query").value = "test";
  await p.n("query").fire("keydown", { key: "Enter" });
  await p.e("build").click();
  const s = p.e("summary").textContent;
  assert.match(s, /주소 1개 · 방문 2회/);
  assert.match(s, /2026-11-20 00:00:00부터 2026-11-20 23:59:59/);
  assert.match(s, /검색어 "test"/);
  assert.match(s, /읽지 못해 빠진 주소 1개/);
  assert.match(s, /로그인 정보가 들어 있어 제외한 주소 1개/);
  assert.match(s, /한도/);
});

test("changing query/date, pending debounce or more-results make building and preview stale", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  const p = page({ search: () => rows(["https://a.test/1"]), getVisits: async () => { await gate; return [{ visitTime: IN }]; } });
  await p.ready;
  // building, then the query changes (pending debounce)
  const run = p.e("build").click();
  await new Promise((r) => setImmediate(r));
  assert.equal(p.e("cancel").hidden, false);
  p.n("query").value = "x";
  await p.n("query").fire("input");
  release();
  await run;
  assert.equal(p.e("preview").hidden, true, "stale build discarded");
  assert.equal(p.e("build").disabled, true, "no export while a debounced search is pending");
  await p.e("download").click();
  assert.equal(p.saved.length, 0);
  p.win.runTimers();
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  assert.equal(p.e("build").disabled, false);
  // preview open, then a date change
  await p.e("build").click();
  assert.equal(p.e("preview").hidden, false);
  await p.n("yesterday").click();
  assert.equal(p.e("preview").hidden, true);
  assert.equal(p.e("summary").textContent, "");
  await p.e("download").click();
  assert.equal(p.saved.length, 0, "stale download never applies");
  // custom date edited but not applied
  await p.n("custom").click();
  await p.e("build").click();
  p.n("to").value = "2026-11-22";
  await p.n("to").fire("input");
  assert.equal(p.e("preview").hidden, true);
  assert.equal(p.e("build").disabled, true);
  assert.equal(p.saved.length, 0);
});

test("cancel stops reading and leaves nothing; a later preview is independent", async () => {
  let n = 0;
  const p = page({
    search: () => rows(Array.from({ length: 40 }, (_, i) => `https://s.test/${i}`)),
    getVisits: () => { n += 1; return [{ visitTime: IN }]; },
  });
  await p.ready;
  const run = p.e("build").click();
  await new Promise((r) => setImmediate(r));
  await p.e("cancel").click();
  await run;
  const after = n;
  await new Promise((r) => setImmediate(r));
  await new Promise((r) => setImmediate(r));
  assert.ok(after < 40, "stopped early");
  assert.equal(n, after, "no further reads after cancel");
  assert.equal(p.e("preview").hidden, true);
  assert.match(p.e("status").textContent, /취소/);
  assert.equal(p.saved.length, 0);
  await p.e("build").click();
  assert.equal(p.e("preview").hidden, false);
  await p.e("discard").click();
  assert.equal(p.e("preview").hidden, true);
  await p.e("download").click();
  assert.equal(p.saved.length, 0);
});

test("oversize is rejected clearly, never truncated", async () => {
  const urls = Array.from({ length: he.limits.MAX_URLS + 1 }, (_, i) => `https://s.test/${i}`);
  let p = page({ search: () => rows(urls) });
  await p.ready;
  // The list shows 100 at a time; "더 보기" grows it to the full 5001 addresses.
  for (let i = 0; i < 50; i += 1) await p.n("more").click();
  assert.equal(p.n("results").children.length, urls.length);
  await p.e("build").click();
  assert.match(p.e("status").textContent, /넘습니다/);
  assert.equal(p.e("preview").hidden, true);
  assert.equal(p.calls.visits.length, 0);

  p = page({ search: (q) => rows(urls.slice(0, q.maxResults)) });
  await p.ready;
  await p.e("build-all").click();
  assert.equal(p.calls.search.at(-1).maxResults, he.limits.MAX_URLS + 1);
  assert.match(p.e("status").textContent, /5000개를 넘습니다\. 기간이나 검색어로 좁혀/);
  assert.equal(p.e("preview").hidden, true);
  assert.equal(p.calls.visits.length, 0);

  p = page({
    search: () => rows(["https://a.test/"]),
    getVisits: () => Array.from({ length: he.limits.MAX_ROWS + 1 }, () => ({ visitTime: IN })),
  });
  await p.ready;
  await p.e("build-all").click();
  assert.match(p.e("status").textContent, /넘어 내보낼 수 없습니다/);
  assert.equal(p.e("preview").hidden, true);
  assert.equal(p.saved.length, 0);
});

test("many visits to a long URL are bounded before serializing the whole export", async () => {
  const url = "https://a.test/" + "x".repeat(8000);
  const p = page({ search: () => rows([url]), getVisits: () => Array(9000).fill({ visitTime: IN }) });
  await p.ready;
  await p.e("build").click();
  assert.match(p.e("status").textContent, /64 MiB/);
  assert.equal(p.e("preview").hidden, true);
});

test("empty result and failed save are reported", async () => {
  let p = page({ search: () => [] });
  await p.ready;
  assert.equal(p.e("build").disabled, true);
  assert.equal(p.e("build-all").disabled, false);
  await p.e("build-all").click();
  assert.deepEqual(p.calls.search.at(-1), {
    text: "", startTime: at(2026, 11, 20), endTime: at(2026, 11, 21), maxResults: he.limits.MAX_URLS + 1,
  });
  assert.match(p.e("status").textContent, /내보낼 방문이 없습니다/);

  p = page({ search: (q) => {
    if (q.maxResults === he.limits.MAX_URLS + 1) throw new Error("x");
    return rows(["https://a.test/"]);
  } });
  await p.ready;
  await p.e("build-all").click();
  assert.match(p.e("status").textContent, /주소를 읽지 못했습니다/);
  assert.equal(p.e("status").attributes["data-error"], "");
  assert.equal(p.e("build-all").disabled, false);
  assert.equal(p.calls.visits.length, 0);

  p = page({ search: () => rows(["https://a.test/"]), failDownload: true });
  await p.ready;
  await p.e("build").click();
  await p.e("download").click();
  assert.match(p.e("status").textContent, /저장하지 못했/);
  assert.equal(p.e("status").attributes["data-error"], "");
});
