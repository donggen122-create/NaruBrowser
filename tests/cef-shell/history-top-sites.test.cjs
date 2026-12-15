"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const hv = require("../../cef-host/extension/history-visits.js");
const D = require("./fake-dom.cjs");

const at = (y, m, d, h = 0) => new Date(y, m - 1, d, h).getTime();
const NOW = at(2026, 11, 20, 15);
const IN = at(2026, 11, 20, 9);

function page({ search, getVisits } = {}) {
  const doc = D.makeDoc();
  const names = ["today", "yesterday", "week", "month", "custom", "custom-box", "from", "to", "apply", "range-label", "query", "status",
    "results", "more", "detail", "detail-url", "detail-summary", "detail-list", "open", "top-load", "top-status", "top-list"];
  const nodes = Object.fromEntries(names.map((n) => [n, doc.createElement("div")]));
  doc.getElementById = (id) => nodes[id.slice(3)];
  const calls = { search: [], visits: [], active: 0, maxActive: 0 };
  const historyApi = {
    search: async (q) => { calls.search.push(q); return search ? search(q) : []; },
    getVisits: async (q) => {
      calls.visits.push(q);
      calls.active += 1; calls.maxActive = Math.max(calls.maxActive, calls.active);
      await new Promise((r) => setImmediate(r));
      calls.active -= 1;
      return getVisits ? getVisits(q) : [{ visitTime: IN }];
    },
  };
  const ready = hv.mount({ doc, win: D.fakeWin(), historyApi, now: () => NOW, debounceMs: 250 });
  return { nodes, calls, ready };
}
const flat = (el) => [el.textContent, ...el.children.map(flat)].filter(Boolean).join("|");

test("topUrl rejects non-http and credential URLs", () => {
  assert.equal(hv.topUrl("https://a.test/x"), "https://a.test/x");
  assert.equal(hv.topUrl("https://u:p@a.test/"), null);
  assert.equal(hv.topUrl("https://u@a.test/"), null);
  assert.equal(hv.topUrl("chrome://x"), null);
});

test("groupTopSites merges by hostname, sorts by visits, limits", () => {
  const sites = hv.groupTopSites([
    { url: "http://a.test/1", count: 2 }, { url: "https://a.test/2", count: 3 },
    { url: "https://b.test/", count: 9 }, { url: "https://c.test/", count: 0 },
  ], 5);
  assert.deepEqual(sites.map((s) => [s.host, s.visits, s.urls, s.origin]),
    [["b.test", 9, 1, "https://b.test"], ["a.test", 5, 2, "https://a.test"]]);
  assert.equal(hv.groupTopSites([{ url: "https://a.test/", count: 1 }, { url: "https://b.test/", count: 1 }], 1).length, 1);
});

test("loads only on request, with explicit bounds, bounded concurrency and in-range counts", async () => {
  const p = page({
    search: (q) => (q.text === "" && q.maxResults === 1000 ? Array.from({ length: 10 }, (_, i) => ({ url: `https://s${i % 2}.test/${i}` }))
      .concat([{ url: "https://u:p@x.test/" }, { url: "javascript:1" }]) : []),
    getVisits: () => [{ visitTime: IN }, { visitTime: at(2026, 11, 1) }],
  });
  await p.ready;
  assert.equal(p.calls.visits.length, 0, "no getVisits before explicit request");
  await p.nodes["top-load"].click();
  const q = p.calls.search[p.calls.search.length - 1];
  assert.equal(q.startTime, at(2026, 11, 20));
  assert.equal(q.endTime, at(2026, 11, 21));
  assert.equal(p.calls.visits.length, 10);
  assert.ok(p.calls.maxActive <= 4);
  const out = flat(p.nodes["top-list"]);
  assert.match(out, /s0\.test.*방문 5회 · 주소 5개/);
  assert.doesNotMatch(out, /x\.test/);
  const a = p.nodes["top-list"].children[0].children[0];
  assert.equal(a.attributes.href, "https://s0.test");
  assert.equal(a.attributes.rel, "noopener noreferrer");
  assert.match(p.nodes["top-status"].textContent, /서로 다른 주소 10개/);
  assert.equal(p.nodes["top-load"].textContent, "새로 고침");
});

test("expanding a ranked site reuses its period counts and selects only the requested page's visits", async () => {
  const a="https://example.test/a", b="https://example.test/b";
  const p=page({search:()=>[{url:a,title:"첫 페이지"},{url:b,title:"둘째 페이지"}],getVisits:({url})=>
    (url===b ? [IN,IN+3600000,at(2026,11,21,1)] : [IN]).map(visitTime=>({visitTime}))});
  await p.ready; await p.nodes["top-load"].click();
  const details=p.nodes["top-list"].children[0].children[1];
  assert.equal(details.children.length,1);
  details.open=true; await details.fire("toggle");
  const pages=details.children[1].children.map(item=>item.children[0]);
  assert.deepEqual(pages.map(item=>item.getAttribute("data-url")),[b,a]);
  assert.equal(p.calls.visits.length,2);
  assert.match(flat(pages[0]),/둘째 페이지.*방문 2회/);
  await pages[0].click();
  assert.equal(p.calls.visits.length,3);
  assert.equal(p.nodes["detail-url"].textContent,b);
  assert.equal(p.nodes.open.getAttribute("href"),b);
});

test("empty and error states", async () => {
  let p = page();
  await p.ready;
  await p.nodes["top-load"].click();
  assert.match(p.nodes["top-status"].textContent, /방문한 웹사이트가 없습니다/);
  p = page({ search: (q) => { if (q.text === "" && q.maxResults === 1000) throw new Error("x"); return []; } });
  await p.ready;
  await p.nodes["top-load"].click();
  assert.match(p.nodes["top-status"].textContent, /읽지 못했습니다/);
  assert.equal(p.nodes["top-load"].attributes.disabled, undefined, "can retry");
});

test("changing the range discards stale top-sites results", async () => {
  let release;
  const gate = new Promise((r) => { release = r; });
  const p = page({ search: async (q) => { if (q.maxResults === 1000) { await gate; return [{ url: "https://a.test/" }]; } return []; } });
  await p.ready;
  const run = p.nodes["top-load"].click();
  await p.nodes.week.click();
  release();
  await run;
  assert.equal(p.nodes["top-list"].children.length, 0);
  assert.equal(p.nodes["top-status"].textContent, "");
});
