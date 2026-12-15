const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const test = require("node:test");
const vm = require("node:vm");
const script = "../../cef-host/extension/history-timeline.js";
const { create } = require(script);
const { safeUrl } = require("../../cef-host/extension/history-visits.js");

const url = (name) => `https://example.test/${name}`;
const item = (name, lastVisitTime) => ({ url: url(name), title: name, lastVisitTime });
const visit = (visitTime, visitId = String(visitTime), transition = "link") => ({ visitTime, visitId, transition });

function fixture(items, visits, overrides = {}) {
  const searches = [], requests = [];
  const cursor = create({
    historyApi: {
      async search(options) {
        searches.push(options);
        return items;
      },
      async getVisits({ url }) {
        requests.push(url);
        return visits(url);
      },
    },
    range: { start: 10, end: 100000 },
    safeUrl,
    ...overrides,
  });
  return { cursor, searches, requests };
}

test("loads as a browser script and as a globalThis-only script", () => {
  const source = readFileSync(require.resolve(script), "utf8");
  const context = { window: {} };
  vm.runInNewContext(source, context);
  assert.equal(typeof context.window.NaruHistoryTimeline.create, "function");
  const global = {};
  vm.runInNewContext(source, global);
  assert.equal(typeof global.NaruHistoryTimeline.create, "function");
});

test("filters exact visits within the period and preserves search text, title and transition", async () => {
  const items = [
    item("a", 100000),
    item("b", 25),
    { url: "file:///private", lastVisitTime: 99999 },
  ];
  const { cursor, searches, requests } = fixture(items, (address) => (
    address === url("a") ? [visit(10, "at-start", "typed"), visit(99999), visit(100000), visit(9), {}, null] : [visit(25)]
  ), { query: "검색어" });
  const result = await cursor.page(8);
  assert.deepEqual(searches, [{ text: "검색어", startTime: 10, endTime: 100000, maxResults: 5001 }]);
  assert.deepEqual(requests, [url("a"), url("b")]);
  assert.deepEqual(result, {
    rows: [
      { url: url("a"), title: "a", ...visit(99999) },
      { url: url("b"), title: "b", ...visit(25) },
      { url: url("a"), title: "a", ...visit(10, "at-start", "typed") },
    ],
    more: false,
    limited: false,
    failures: 0,
  });
});

test("consults unknown timestamps and resolves all potentially tied rows before paging", async () => {
  const items = [item("z", 60), item("b", 60), item("a", 60), item("e", 60), item("d", 60), item("unknown")];
  const { cursor, requests } = fixture(items, (address) => {
    if (address === url("unknown")) return [visit(70, "unknown-time")];
    if (address === url("a")) return [visit(60, "a-2"), visit(60, "a-1")];
    return [visit(60, "a-0")];
  });
  const result = await cursor.page(3);
  assert.equal(requests[0], url("unknown"));
  assert.equal(requests.length, items.length);
  assert.deepEqual(result.rows.map((row) => row.visitId), ["unknown-time", "a-1", "a-2"]);
  assert.equal(result.more, true);
});

test("uses the next upper bound and cached rows while limiting concurrent visits and candidates", async () => {
  const items = Array.from({ length: 5001 }, (_, index) => item(String(index), 90000 - index)).reverse();
  const times = new Map(items.map((entry) => [entry.url, entry.lastVisitTime]));
  let active = 0, peak = 0;
  const { cursor, searches, requests } = fixture(items, async (address) => {
    active++;
    peak = Math.max(peak, active);
    await Promise.resolve();
    active--;
    return [visit(times.get(address))];
  });
  const first = await cursor.page(5);
  assert.equal(peak, 4);
  assert.equal(requests.length, 8);
  assert.equal(first.limited, true);
  assert.equal(first.more, true);
  assert.deepEqual(first.rows.map((row) => row.visitTime), [90000, 89999, 89998, 89997, 89996]);

  const [second, complete] = await Promise.all([cursor.page(9), cursor.page(5000)]);
  assert.equal(searches.length, 1);
  assert.equal(requests.length, new Set(requests).size);
  assert.equal(requests.length, 5000);
  assert.deepEqual(first.rows, second.rows.slice(0, 5));
  assert.equal(second.rows.length, 9);
  assert.equal(second.more, true);
  assert.equal(complete.rows.length, 5000);
  assert.equal(complete.more, false);
  assert.equal(complete.limited, true);
  assert.equal(complete.rows.at(-1).visitTime, 85001);
});

test("keeps reading candidates with possible visits ahead of the current rows", async () => {
  const items = [
    item("a", 99999), item("b", 99998), item("c", 99997), item("d", 99996),
    item("e", 95), item("f", 90), item("g", 85),
  ];
  const { cursor } = fixture(items, (address) => ({
    [url("a")]: [visit(60)], [url("b")]: [visit(80)], [url("c")]: [visit(20)],
    [url("d")]: [], [url("e")]: [visit(95)], [url("f")]: [visit(90)], [url("g")]: [visit(85)],
  })[address]);
  const result = await cursor.page(2);
  assert.deepEqual(result.rows.map((row) => row.visitTime), [95, 90]);
  assert.equal(result.more, true);
});

test("deduplicates candidate URLs and keeps a cumulative count of failed addresses", async () => {
  const items = [item("a", 50), item("b", 40), { url: "https://EXAMPLE.test/a", lastVisitTime: 30 }];
  const { cursor, requests } = fixture(items, (address) => {
    if (address === url("a")) throw new Error("unavailable");
    return [visit(40)];
  });
  const first = await cursor.page(1);
  assert.deepEqual(requests, [url("a"), url("b")]);
  assert.deepEqual(first, {
    rows: [{ url: url("b"), title: "b", ...visit(40) }],
    more: false,
    limited: false,
    failures: 1,
  });
  const second = await cursor.page(2);
  assert.deepEqual(second, first);
  assert.equal(requests.length, 2);
});

test("exposes a search error and lets a later page retry the search", async () => {
  let attempts = 0;
  const cursor = create({
    historyApi: {
      async search() {
        if (++attempts === 1) throw new Error("search unavailable");
        return [];
      },
    },
    range: { start: 0, end: 1000 },
    safeUrl,
  });
  await assert.rejects(cursor.page(1), /search unavailable/);
  assert.deepEqual(await cursor.page(1), { rows: [], more: false, limited: false, failures: 0 });
  assert.equal(attempts, 2);
});

test("discards cancelled searches and does not start later visit batches or pages", async () => {
  const items = Array.from({ length: 10 }, (_, index) => item(String(index), 99 - index));
  let current = true;
  const duringSearch = fixture(items, () => [], { isCurrent: () => current });
  const searchPage = duringSearch.cursor.page(1);
  await Promise.resolve();
  current = false;
  assert.equal(await searchPage, null);
  assert.equal(duringSearch.searches.length, 1);
  assert.equal(duringSearch.requests.length, 0);

  current = true;
  const releases = [];
  const duringVisits = fixture(items, () => new Promise((resolve) => releases.push(resolve)), {
    isCurrent: () => current,
  });
  const visitPage = duringVisits.cursor.page(9);
  const laterPage = duringVisits.cursor.page(10);
  await new Promise(setImmediate);
  assert.equal(releases.length, 4);
  current = false;
  for (const release of releases) release([visit(80)]);
  assert.equal(await visitPage, null);
  assert.equal(await laterPage, null);
  assert.equal(duringVisits.requests.length, 4);
});
