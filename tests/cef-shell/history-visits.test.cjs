"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const hv = require("../../cef-host/extension/history-visits.js");
const D = require("./fake-dom.cjs");

const at = (y, m, d, h = 0, mi = 0, s = 0) => new Date(y, m - 1, d, h, mi, s).getTime();
const NOW = at(2026, 11, 20, 15, 30);

function page({ search, getVisits, tabs, deleteUrl = null, deleteRange = null, removals = null, exporter, now = NOW, debounceMs = 250, hash = "" } = {}) {
  const doc = D.makeDoc();
  const names = ["range-delete", "range-delete-note", "range-confirm", "range-confirm-interval",
    "site-data", "range-delete-title", "range-confirm-info", "range-confirm-yes", "range-confirm-cancel", "range-delete-status","today", "yesterday", "week", "month", "custom", "custom-box", "from", "to", "apply", "range-label", "query", "status",
    "results", "more", "detail", "detail-url", "detail-summary", "detail-list", "open", "delete", "confirm", "confirm-url", "confirm-yes", "confirm-cancel", "delete-status", "top-load", "top-status", "top-list"];
  const nodes = Object.fromEntries(names.map((n) => [n, doc.createElement("div")]));
  doc.getElementById = (id) => nodes[id.slice(3)];
  const win = D.fakeWin();
  const navigations = [];
  const headingActions = [];
  win.location = { hash, assign: (url) => navigations.push(url) };
  const title = nodes["range-delete-title"];
  const focus = title.focus.bind(title);
  title.focus = (options) => { headingActions.push(["focus", options]); focus(); };
  title.scrollIntoView = (options) => headingActions.push(["scroll", options]);
  if (tabs) win.chrome = { tabs };
  const calls = { search: [], visits: [], deleted: [], ranges: [] };
  const historyApi = {
    search: async (q) => { calls.search.push(q); return search ? search(q) : []; },
    getVisits: async (q) => { calls.visits.push(q); return getVisits ? getVisits(q) : []; },
  };
  if (removals) historyApi.onVisitRemoved = removals;
  if (deleteUrl !== null) historyApi.deleteUrl = async (q) => { calls.deleted.push(q); return deleteUrl ? deleteUrl(q) : undefined; };
  if (deleteRange !== null) historyApi.deleteRange = async (q) => { calls.ranges.push(q); return deleteRange ? deleteRange(q) : undefined; };
  const ready = hv.mount({ doc, win, historyApi, now: () => now, debounceMs, exporter });
  return { doc, nodes, win, calls, navigations, headingActions, ready };
}
const rows = (p) => p.nodes.results.children.map((li) => li.children[0]);
const flat = (el) => [el.textContent, ...el.children.map(flat)].filter(Boolean).join("|");

test("external history removals invalidate exports, selected details and in-flight visits before refresh", async () => {
  const gone = "https://history.test/gone", keep = "https://history.test/keep";
  const active = new Set();
  const event = {addListener: fn => active.add(fn), removeListener: fn => active.delete(fn)};
  let view, finish;
  let records = [gone,keep].map(url => ({url,title:url}));
  const p = page({search: () => records, getVisits: () => new Promise(resolve => {finish=resolve;}),
    exporter: model => {view=model;}, removals:event});
  await p.ready;
  const reading = rows(p)[0].click();
  assert.equal(p.nodes["detail-url"].textContent,gone);
  assert.equal(view.snapshot().items.length,2);
  records=records.slice(1);
  for (const notify of active) notify({allHistory:false,urls:[gone]});
  assert.equal(view.snapshot(),null);
  assert.deepEqual(rows(p).map(item => item.getAttribute("data-url")),[keep]);
  assert.equal(p.nodes.detail.hidden,true);
  assert.equal(p.nodes.open.getAttribute("href"),null);
  finish([{visitTime:NOW}]); await reading;
  assert.equal(p.nodes["detail-list"].children.length,0);
  p.win.runTimers(); await new Promise(setImmediate);
  assert.deepEqual(view.snapshot().items.map(item => item.url),[keep]);
  for (const notify of active) notify({allHistory:true});
  assert.equal(rows(p).length,0);
  for (const listener of p.win.listeners.pagehide) listener({persisted:true});
  assert.equal(active.size,0);
  records=[];
  for (const listener of p.win.listeners.pageshow) listener({persisted:true});
  p.win.runTimers(); await new Promise(setImmediate);
  assert.equal(active.size,1);
  assert.deepEqual(view.snapshot().items,[]);
});

test("date helpers: real local dates, inclusive end via next local midnight, invalid and reversed refused", () => {
  assert.equal(hv.parseDay("2026-02-30"), null);
  assert.equal(hv.parseDay("2026-2-3"), null);
  assert.deepEqual(hv.parseDay("2026-03-08"), { y: 2026, mo: 3, d: 8 });
  const r = hv.rangeFromDays("2026-03-08", "2026-03-09");
  assert.equal(r.start, at(2026, 3, 8));
  assert.equal(r.end, at(2026, 3, 10), "end day included: next local midnight, exclusive");
  assert.ok(hv.rangeFromDays("2026-03-09", "2026-03-08").error);
  assert.ok(hv.rangeFromDays("", "2026-03-08").error);
  const week = hv.presetRange("week", NOW);
  assert.equal(week.start, at(2026, 11, 14));
  assert.equal(week.end, at(2026, 11, 21));
  const yesterday = hv.presetRange("yesterday", at(2026, 1, 1));
  assert.equal(yesterday.start, at(2025, 12, 31));
  assert.equal(yesterday.end, at(2026, 1, 1));
  const month = hv.presetRange("month", NOW);
  assert.equal(month.start, at(2026, 10, 22));
  assert.equal(month.end, at(2026, 11, 21));
  const today = hv.presetRange("today", NOW);
  assert.equal(today.start, at(2026, 11, 20));
  assert.equal(today.end, at(2026, 11, 21));
});

test("safeUrl admits only ordinary http/https", () => {
  assert.equal(hv.safeUrl("https://a.test/x"), "https://a.test/x");
  for (const bad of ["javascript:alert(1)", "file:///c/x", "chrome://history", "data:text/html,x", "", null, 5]) {
    assert.equal(hv.safeUrl(bad), null);
  }
});

test("opens on Today with explicit bounds and a bounded count, rendering only safe results via textContent", async () => {
  const p = page({
    search: () => [
      { url: "https://a.test/<b>", title: "<img onerror=x>", lastVisitTime: at(2026, 11, 20, 9), visitCount: 99 },
      { url: "javascript:alert(1)", title: "bad" },
      { url: "chrome://settings", title: "internal" },
      { url: "http://b.test/", title: "" },
    ],
  });
  await p.ready;
  assert.deepEqual(p.calls.search[0], { text: "", startTime: at(2026, 11, 20), endTime: at(2026, 11, 21), maxResults: hv.MAX_RESULTS + 1 });
  assert.equal(p.calls.visits.length, 0, "no per-address read until selected");
  const r = rows(p);
  assert.equal(r.length, 2);
  assert.equal(r[0].children[0].textContent, "<img onerror=x>");
  assert.equal(r[1].children[0].textContent, "http://b.test/", "missing title falls back to the address");
  assert.ok(!flat(p.nodes.results).includes("99"), "all-time visitCount is never shown");
  assert.match(flat(r[0]), /마지막 방문 2026-11-20 09:00:00/);
  assert.equal(p.nodes.today.getAttribute("aria-pressed"), "true");
  assert.equal(p.nodes.week.getAttribute("aria-pressed"), "false");
});

test("load more keeps equal-time visits, restores a failed page and resets on a new query", async () => {
  const batch = Array.from({ length: 104 }, (_, i) => ({
    url: "https://history.test/page-" + i, title: "page " + i, lastVisitTime: NOW,
  }));
  let fail = false;
  const p = page({ search: ({ text, maxResults }) => {
    if (fail) throw new Error("busy");
    return (text ? batch.slice(-1) : batch).slice(0, maxResults);
  }, getVisits: () => [] });
  await p.ready;
  assert.equal(rows(p).length, 100);
  assert.equal(p.nodes.more.hidden, false);
  await rows(p)[3].click();
  fail = true;
  await p.nodes.more.click();
  assert.equal(rows(p).length, 100);
  assert.equal(p.nodes.more.disabled, false);
  fail = false;
  await p.nodes.more.click();
  assert.equal(new Set(rows(p).map((b) => b.getAttribute("data-url"))).size, 104);
  assert.equal(rows(p)[3].getAttribute("aria-current"), "true");
  assert.equal(p.nodes.more.hidden, true);
  p.nodes.query.value = "page 103";
  await p.nodes.query.fire("keydown", { key: "Enter" });
  assert.equal(p.calls.search.at(-1).maxResults, 101);
  assert.equal(rows(p).length, 1);
});

test("selecting an address reads only that address and counts visits inside the range", async () => {
  const p = page({
    search: () => [{ url: "https://a.test/", title: "A" }, { url: "https://c.test/", title: "C" }],
    getVisits: () => [
      { visitTime: at(2026, 11, 19, 23, 59, 59) }, // before
      { visitTime: at(2026, 11, 20, 0, 0, 0) },
      { visitTime: at(2026, 11, 20, 14, 5, 7) },
      { visitTime: at(2026, 11, 21, 0, 0, 0) },    // end is exclusive
    ],
  });
  await p.ready;
  await rows(p)[0].click();
  assert.deepEqual(p.calls.visits, [{ url: "https://a.test/" }]);
  assert.equal(p.nodes.detail.hidden, false);
  assert.match(p.nodes["detail-summary"].textContent, /선택한 기간 안 방문 2회/);
  const text = p.nodes["detail-list"].children.map((c) => c.textContent);
  assert.deepEqual(text, ["2026-11-20", "14:05:07", "00:00:00"]);
  assert.equal(p.nodes.open.getAttribute("href"), "https://a.test/");
  assert.equal(rows(p)[0].getAttribute("aria-current"), "true");
  assert.equal(rows(p)[1].getAttribute("aria-current"), null);
  assert.equal(p.nodes.detail.doc.activeElement, p.nodes.detail);
});

test("visit details open site data for the selected origin only and preserve history", async () => {
  const url = "https://calendar.test:8443/private/path?account=example#details";
  const opened = [];
  const p = page({ search: () => [{ url }], tabs: { create: async (tab) => opened.push(tab) } });
  await p.ready;
  await p.nodes["site-data"].click();
  assert.deepEqual(p.navigations, []);
  await rows(p)[0].click();
  await p.nodes["site-data"].click();
  assert.deepEqual(p.navigations, ["settings.html#site-permissions?origin=https%3A%2F%2Fcalendar.test%3A8443"]);
  assert.deepEqual(opened, []);
  assert.deepEqual(p.calls.ranges, []);
  assert.deepEqual(p.calls.deleted, []);
});

test("empty visits inside the range and failures are stated plainly", async () => {
  const p = page({ search: () => [{ url: "https://a.test/" }], getVisits: () => [{ visitTime: at(2026, 1, 1) }] });
  await p.ready;
  await rows(p)[0].click();
  assert.match(p.nodes["detail-summary"].textContent, /방문 시각이 없습니다/);
  const q = page({ search: () => { throw new Error("x"); } });
  await q.ready;
  assert.match(q.nodes.status.textContent, /읽지 못했습니다/);
  assert.notEqual(q.nodes.status.getAttribute("data-error"), null);
  const e = page({ search: () => [] });
  await e.ready;
  assert.match(e.nodes.status.textContent, /방문한 주소가 없습니다/);
});

test("last 7 days and custom ranges; reversed or invalid custom dates do not search", async () => {
  const p = page({ search: () => [] });
  await p.ready;
  await p.nodes.week.click();
  assert.equal(p.calls.search.at(-1).startTime, at(2026, 11, 14));
  assert.equal(p.calls.search.at(-1).endTime, at(2026, 11, 21));
  await p.nodes.custom.click();
  assert.equal(p.nodes["custom-box"].hidden, false);
  assert.equal(p.nodes.from.value, "2026-11-20");
  p.nodes.from.value = "2026-11-10"; p.nodes.to.value = "2026-11-12";
  await p.nodes.apply.click();
  assert.equal(p.calls.search.at(-1).startTime, at(2026, 11, 10));
  assert.equal(p.calls.search.at(-1).endTime, at(2026, 11, 13));
  assert.match(p.nodes["range-label"].textContent, /2026-11-10부터 2026-11-12까지, 끝 날짜 포함/);
  const before = p.calls.search.length;
  p.nodes.from.value = "2026-11-12"; p.nodes.to.value = "2026-11-10";
  await p.nodes.apply.click();
  p.nodes.to.value = "nope";
  await p.nodes.apply.click();
  assert.equal(p.calls.search.length, before);
  assert.notEqual(p.nodes.status.getAttribute("data-error"), null);
  assert.equal(p.nodes.results.children.length, 0);
});

test("typing is debounced, Enter searches at once, and a stale slow result never overwrites a newer one", async () => {
  const pending = [];
  const p = page({ search: (q) => new Promise((res) => pending.push({ q, res })) });
  // the initial search (empty text) is in flight
  p.nodes.query.value = "ab";
  await p.nodes.query.fire("input");
  p.nodes.query.value = "abc";
  await p.nodes.query.fire("input");
  assert.equal(p.win.timers.length, 1, "only the latest debounce timer is kept");
  p.win.runTimers();
  assert.equal(pending.length, 2);
  assert.equal(pending[1].q.text, "abc");
  pending[1].res([{ url: "https://new.test/", title: "new" }]);
  await new Promise((r) => setImmediate(r));
  pending[0].res([{ url: "https://old.test/", title: "old" }]);
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(rows(p).map((b) => b.getAttribute("data-url")), ["https://new.test/"]);
  p.nodes.query.value = "z";
  const e = { prevented: false }; p.nodes.query.fire("keydown", { key: "Enter", preventDefault() { e.prevented = true; } });
  assert.equal(e.prevented, true);
  assert.equal(pending.at(-1).q.text, "z");
});

test("a slow visit read for an earlier selection is ignored", async () => {
  const waits = {};
  const p = page({
    search: () => [{ url: "https://a.test/" }, { url: "https://b.test/" }],
    getVisits: ({ url }) => new Promise((res) => { waits[url] = res; }),
  });
  await p.ready;
  const first = rows(p)[0].click();
  const second = rows(p)[1].click();
  waits["https://b.test/"]([{ visitTime: at(2026, 11, 20, 8) }]);
  await second;
  waits["https://a.test/"]([{ visitTime: at(2026, 11, 20, 9) }, { visitTime: at(2026, 11, 20, 10) }]);
  await first;
  assert.equal(p.nodes["detail-url"].textContent, "https://b.test/");
  assert.match(p.nodes["detail-summary"].textContent, /방문 1회/);
});

test("a DST-length day still spans exactly local midnight to next local midnight", () => {
  // Whatever zone this runs in, the range must equal the local-midnight pair, not +24h arithmetic.
  for (const [a, b] of [["2026-03-08", "2026-03-08"], ["2026-03-29", "2026-03-29"], ["2026-10-25", "2026-11-01"]]) {
    const r = hv.rangeFromDays(a, b);
    const [y, m, d] = b.split("-").map(Number);
    assert.equal(r.end, new Date(y, m - 1, d + 1).getTime());
    assert.equal(new Date(r.end).getHours(), 0);
  }
});

// ---- exact-address deletion (mock history only) ----
const tick = () => new Promise((r) => setImmediate(r));
function mockHistory() {
  const store = new Map([["https://a.test/x", [at(2026, 11, 20, 9), at(2026, 11, 1, 9)]], ["https://b.test/", [at(2026, 11, 20, 10)]]]);
  return {
    store,
    search: ({ startTime, endTime }) => [...store].filter(([, v]) => v.some((t) => t >= startTime && t < endTime))
      .map(([url, v]) => ({ url, title: url, lastVisitTime: Math.max(...v) })),
    getVisits: ({ url }) => (store.get(url) || []).map((visitTime) => ({ visitTime })),
    deleteUrl: ({ url }) => { store.delete(url); },
  };
}
const delPage = (h, extra = {}) => page({ search: h.search, getVisits: h.getVisits, deleteUrl: h.deleteUrl, ...extra });

test("delete-url: needs a second confirmation showing the full URL and all-dates scope; cancel deletes nothing", async () => {
  const h = mockHistory();
  const p = delPage(h);
  await p.ready;
  assert.equal(p.nodes.delete.disabled, true, "nothing selected yet");
  await rows(p)[0].click();
  assert.equal(p.calls.deleted.length, 0, "selecting never deletes");
  assert.equal(p.nodes.confirm.hidden, true);
  await p.nodes.delete.click();
  assert.equal(p.calls.deleted.length, 0, "first click only opens the confirmation");
  assert.equal(p.nodes.confirm.hidden, false);
  assert.equal(p.nodes["confirm-url"].textContent, "https://a.test/x");
  assert.equal(p.nodes.confirm.doc.activeElement, p.nodes["confirm-cancel"]);
  await p.nodes["confirm-cancel"].click();
  assert.equal(p.nodes.confirm.hidden, true);
  assert.equal(p.calls.deleted.length, 0);
  assert.ok(h.store.has("https://a.test/x"));
});

test("delete-url: confirmed delete removes only that exact URL (all dates) and refreshes results and top sites", async () => {
  const h = mockHistory();
  const p = delPage(h);
  await p.ready;
  await p.nodes["top-load"].click();
  assert.ok(flat(p.nodes["top-list"]).includes("a.test"), "top sites loaded before the delete");
  await rows(p)[0].click();
  await p.nodes.delete.click();
  const twice = Promise.all([p.nodes["confirm-yes"].click(), p.nodes["confirm-yes"].click()]);
  await twice;
  assert.deepEqual(p.calls.deleted, [{ url: "https://a.test/x" }], "one exact-URL call despite a double click");
  assert.ok(!h.store.has("https://a.test/x"));
  assert.ok(h.store.has("https://b.test/"), "other addresses are preserved");
  assert.deepEqual(rows(p).map((b) => b.getAttribute("data-url")), ["https://b.test/"]);
  assert.equal(p.nodes.detail.hidden, true);
  assert.ok(!flat(p.nodes["top-list"]).includes("a.test") && flat(p.nodes["top-list"]).includes("b.test"), "top sites recounted without the deleted address");
  assert.match(p.nodes.status.textContent, /삭제했습니다.*https:\/\/a\.test\/x/);
});

test("delete-url: unavailable API is stated and nothing is called", async () => {
  const p = page({ search: () => [{ url: "https://a.test/" }] }); // no deleteUrl
  await p.ready;
  await rows(p)[0].click();
  assert.equal(p.nodes.delete.disabled, true);
  await p.nodes.delete.click();
  assert.equal(p.nodes.confirm.hidden, true);
  assert.deepEqual(p.calls.deleted, []);
});

test("delete-url: moving selection, query or date closes an open confirmation; a stale confirm cannot delete", async () => {
  const h = mockHistory();
  const p = delPage(h);
  await p.ready;
  await rows(p)[0].click();
  await p.nodes.delete.click();
  await rows(p)[1].click();
  assert.equal(p.nodes.confirm.hidden, true, "new selection closes it");
  await p.nodes["confirm-yes"].click();
  assert.equal(p.calls.deleted.length, 0);
  await p.nodes.delete.click();
  assert.equal(p.nodes["confirm-url"].textContent, "https://b.test/");
  p.nodes.query.value = "b";
  await p.nodes.query.fire("input");
  assert.equal(p.nodes.confirm.hidden, true, "typing closes it at once");
  await rows(p)[0]?.click();
  await p.nodes.delete.click();
  await p.nodes.week.click();
  assert.equal(p.nodes.confirm.hidden, true, "date change closes it");
  assert.equal(p.calls.deleted.length, 0);
});

// ---- selected-period deletion (mock history only) ----
function rangeMock() {
  const h = mockHistory();
  h.deleteRange = ({ startTime, endTime }) => {
    for (const [url, v] of [...h.store]) {
      const keep = v.filter((t) => t < startTime || t >= endTime);
      if (keep.length) h.store.set(url, keep); else h.store.delete(url);
    }
  };
  return h;
}
const rangePage = (h, extra = {}) => page({ search: h.search, getVisits: h.getVisits, deleteUrl: h.deleteUrl, deleteRange: h.deleteRange, ...extra });

test("range-delete: bounds helper accepts only exact local-midnight pairs", () => {
  for (const [a, b] of [["2026-03-08", "2026-03-08"], ["2026-03-29", "2026-03-29"], ["2026-10-25", "2026-11-01"], ["2026-12-31", "2026-12-31"]]) {
    assert.equal(hv.boundsAgree(hv.rangeFromDays(a, b)), true, `${a}..${b}`);
  }
  const r = hv.rangeFromDays("2026-11-20", "2026-11-20");
  assert.equal(hv.boundsAgree({ ...r, end: r.end + 3600 * 1000 }), false, "widened end refused");
  assert.equal(hv.boundsAgree({ ...r, start: r.start - 1 }), false, "widened start refused");
  assert.equal(hv.boundsAgree({ ...r, end: r.start }), false);
  assert.equal(hv.boundsAgree(null), false);
});

test("range-delete: opening, date change, search entry and URL selection never write; the confirmation names the interval and reads no history", async () => {
  const h = rangeMock();
  const p = rangePage(h);
  await p.ready;
  assert.equal(p.nodes["range-delete"].disabled, false);
  await rows(p)[0].click();
  await p.nodes.week.click();
  assert.equal(p.calls.ranges.length, 0);
  const searches = p.calls.search.length, visits = p.calls.visits.length;
  await p.nodes["range-delete"].click();
  assert.equal(p.calls.ranges.length, 0, "first click only opens the confirmation");
  assert.equal(p.calls.search.length, searches, "no extra search before the confirm action");
  assert.equal(p.calls.visits.length, visits);
  assert.equal(p.nodes["range-confirm"].hidden, false);
  assert.equal(p.nodes["range-confirm-yes"].disabled, false);
  assert.match(p.nodes["range-confirm-interval"].textContent, /2026-11-14 00:00:00부터 2026-11-20 23:59:59까지/);
  assert.doesNotMatch(p.nodes["range-confirm-interval"].textContent, /;/);
  assert.equal(p.nodes["range-confirm"].doc.activeElement, p.nodes["range-confirm-cancel"]);
  await p.nodes["range-confirm-cancel"].click();
  assert.equal(p.nodes["range-confirm"].hidden, true);
  assert.equal(p.calls.ranges.length, 0, "cancel makes zero writes");
  assert.ok(h.store.has("https://a.test/x") && h.store.has("https://b.test/"));
});

test("range-delete: confirmed delete passes the exact [start,end) bounds once and refreshes results and top sites", async () => {
  const h = rangeMock();
  const p = rangePage(h);
  await p.ready;
  await p.nodes["top-load"].click();
  await rows(p)[0].click();
  await p.nodes["range-delete"].click();
  await Promise.all([p.nodes["range-confirm-yes"].click(), p.nodes["range-confirm-yes"].click()]);
  assert.deepEqual(p.calls.ranges, [{ startTime: at(2026, 11, 20), endTime: at(2026, 11, 21) }], "one call despite a double click");
  assert.ok(h.store.has("https://a.test/x"), "address with an out-of-range visit survives");
  assert.deepEqual(h.store.get("https://a.test/x"), [at(2026, 11, 1, 9)]);
  assert.ok(!h.store.has("https://b.test/"));
  assert.equal(rows(p).length, 0);
  assert.equal(p.nodes.detail.hidden, true);
  assert.ok(!flat(p.nodes["top-list"]).includes("b.test"));
  assert.match(p.nodes["range-delete-status"].textContent, /2026-11-20 00:00:00부터 2026-11-20 23:59:59까지.*삭제했습니다/);
  assert.equal(p.calls.deleted.length, 0, "no per-address delete");
});

test("range-delete: a nonempty query disables the range delete with an explanation and never reaches deleteRange", async () => {
  const h = rangeMock();
  const p = rangePage(h);
  await p.ready;
  p.nodes.query.value = "a.test";
  await p.nodes.query.fire("input");
  assert.equal(p.nodes["range-delete"].disabled, true, "disabled immediately, before the debounced search");
  assert.match(p.nodes["range-delete-note"].textContent, /검색어/);
  await p.nodes["range-delete"].click();
  assert.equal(p.nodes["range-confirm"].hidden, true);
  p.win.runTimers(); await tick();
  p.nodes.query.value = "   ";
  await p.nodes.query.fire("input");
  assert.equal(p.nodes["range-delete"].disabled, false, "whitespace-only is not a filter");
  assert.equal(p.calls.ranges.length, 0);
});

test("range-delete: query typed after opening the confirmation invalidates it; a stale confirm writes nothing", async () => {
  const h = rangeMock();
  const p = rangePage(h);
  await p.ready;
  await p.nodes["range-delete"].click();
  p.nodes.query.value = "b";
  await p.nodes.query.fire("input");
  assert.equal(p.nodes["range-confirm"].hidden, true);
  await p.nodes["range-confirm-yes"].click();
  assert.equal(p.calls.ranges.length, 0);
});

test("range-delete: changed or unapplied bounds invalidate the confirmation", async () => {
  const h = rangeMock();
  const p = rangePage(h);
  await p.ready;
  await p.nodes.custom.click();
  await p.nodes["range-delete"].click();
  p.nodes.to.value = "2026-11-25";
  await p.nodes.to.fire("input");
  assert.equal(p.nodes["range-confirm"].hidden, true, "input change closes it");
  await p.nodes["range-confirm-yes"].click();
  assert.equal(p.calls.ranges.length, 0);
  await p.nodes["range-delete"].click(); // inputs differ from the displayed range: refused until applied
  assert.equal(p.nodes["range-confirm"].hidden, true);
  assert.match(p.nodes["range-delete-status"].textContent, /적용/);
  await p.nodes.apply.click();
  await p.nodes["range-delete"].click();
  assert.match(p.nodes["range-confirm-interval"].textContent, /2026-11-20 00:00:00부터 2026-11-25 23:59:59까지/);
  await p.nodes["range-confirm-cancel"].click();
  assert.equal(p.calls.ranges.length, 0);
});

test("range-delete: a confirmation for an old interval cannot delete after the interval changes", async () => {
  const h = rangeMock();
  const p = rangePage(h);
  await p.ready;
  await p.nodes["range-delete"].click();
  await p.nodes.week.click(); // closes the confirmation
  assert.equal(p.nodes["range-confirm"].hidden, true);
  await p.nodes["range-confirm-yes"].click();
  assert.equal(p.calls.ranges.length, 0);
  await p.nodes["range-delete"].click();
  await p.nodes["range-confirm-yes"].click();
  assert.deepEqual(p.calls.ranges, [{ startTime: at(2026, 11, 14), endTime: at(2026, 11, 21) }]);
});

test("range-delete: failures and unavailable API leave data; controls lock while pending", async () => {
  const h = rangeMock();
  let release;
  const slow = new Promise((_, rej) => { release = rej; });
  const q = rangePage(h, { deleteRange: () => slow });
  await q.ready;
  await q.nodes["range-delete"].click();
  const run = q.nodes["range-confirm-yes"].click();
  await tick();
  assert.equal(q.nodes["range-confirm-yes"].disabled, true);
  assert.equal(q.nodes["range-delete"].disabled, true);
  await q.nodes["range-delete"].click();
  assert.equal(q.calls.ranges.length, 1, "no second request");
  release(new Error("boom"));
  await run; await tick();
  assert.match(q.nodes["range-delete-status"].textContent, /삭제하지 못했습니다/);
  assert.equal(q.nodes["range-delete"].disabled, false);
  assert.ok(h.store.has("https://b.test/"));
  const n = page({ search: h.search }); // no deleteRange
  await n.ready;
  assert.equal(n.nodes["range-delete"].disabled, true);
  await n.nodes["range-delete"].click();
  assert.equal(n.nodes["range-confirm"].hidden, true);
});

test("range-delete: a valid interval is cleared after confirmation even when history.search fails or finds nothing", async () => {
  const empty = rangePage(rangeMock(), { search: () => [] });
  await empty.ready;
  await empty.nodes["range-delete"].click();
  assert.equal(empty.nodes["range-confirm-yes"].disabled, false);
  await empty.nodes["range-confirm-yes"].click();
  assert.deepEqual(empty.calls.ranges, [{ startTime: at(2026, 11, 20), endTime: at(2026, 11, 21) }]);
  const bad = rangePage(rangeMock(), { search: () => { throw new Error("x"); } });
  await bad.ready;
  assert.equal(bad.nodes["range-delete"].disabled, false);
  const before = bad.calls.search.length;
  await bad.nodes["range-delete"].click();
  assert.equal(bad.calls.search.length, before, "opening reads nothing");
  await bad.nodes["range-confirm-yes"].click();
  assert.deepEqual(bad.calls.ranges, [{ startTime: at(2026, 11, 20), endTime: at(2026, 11, 21) }]);
  assert.match(bad.nodes["range-delete-status"].textContent, /삭제했습니다/);
});

test("delete-url: while a delete is pending, controls are locked, selection can move, and a failure leaves data", async () => {
  const h = mockHistory();
  let release;
  const slow = new Promise((_, rej) => { release = rej; });
  const q = page({ search: h.search, getVisits: h.getVisits, deleteUrl: () => slow });
  await q.ready;
  await rows(q)[0].click();
  await q.nodes.delete.click();
  const run = q.nodes["confirm-yes"].click();
  await tick();
  assert.equal(q.nodes["confirm-yes"].disabled, true);
  assert.equal(q.nodes.delete.disabled, true);
  await rows(q)[1].click();
  assert.equal(q.nodes.delete.disabled, true, "still locked for the new selection while pending");
  await q.nodes.delete.click();
  assert.equal(q.calls.deleted.length, 1, "no second request");
  release(new Error("boom"));
  await run; await tick();
  assert.equal(q.nodes.delete.disabled, false);
  assert.match(q.nodes.status.textContent, /삭제하지 못했습니다/);
  assert.ok(h.store.has("https://a.test/x"), "a failed delete leaves the data");
});


test("range deletion deep link scrolls and focuses the heading on load and hash changes", async () => {
  const hashTarget = "hv-range-delete-title";
  const p = page({ hash: "#" + hashTarget });
  const title = p.nodes["range-delete-title"];
  await p.ready;
  const actions = [["scroll", { block: "start" }], ["focus", { preventScroll: true }]];
  assert.deepEqual(p.headingActions, actions);
  assert.equal(title.getAttribute("tabindex"), "-1");
  assert.equal(p.doc.activeElement, title);
  await p.win.setHash("unrelated");
  assert.deepEqual(p.headingActions, actions);
  p.nodes.query.focus();
  await p.win.setHash(hashTarget);
  assert.deepEqual(p.headingActions, [...actions, ...actions]);
  assert.equal(p.doc.activeElement, title);
  assert.deepEqual(p.calls.ranges, []);
});
