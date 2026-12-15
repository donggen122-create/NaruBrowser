"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const D = require("./fake-dom.cjs");
const { PREF_KEY } = require("../../cef-host/extension/newtab-top-sites.js");
const P = require("../../cef-host/extension/pages.js");

const flush = () => new Promise((resolve) => setImmediate(resolve));
const PINNED = "naru.newtab.shortcuts.v1";
const DAY = 86400000;

function event() {
  const listeners = new Set();
  return {
    addListener: (fn) => listeners.add(fn),
    removeListener: (fn) => listeners.delete(fn),
    emit: (...args) => { for (const fn of listeners) fn(...args); },
  };
}

function fixture(initial = {}) {
  const store = { ...initial };
  const prefs = {
    onChanged: event(),
    local: {
      get: async () => ({ ...store }),
      set: async (update) => {
        Object.assign(store, update);
        prefs.onChanged.emit(Object.fromEntries(Object.keys(update).map((key) => [key, { newValue: update[key] }])), "local");
      },
    },
  };
  const byUrl = new Map();
  const searches = [];
  const history = {
    onVisited: event(),
    onVisitRemoved: event(),
    search: async (query) => {
      searches.push(query);
      return [...byUrl.keys()].map((url) => ({ url }));
    },
    getVisits: async ({ url }) => (byUrl.get(url) || []).map((visitTime) => ({ visitTime })),
  };
  async function tab(incognito = false, visibilityState = "visible") {
    const doc = D.makeDoc();
    doc.visibilityState = visibilityState;
    const win = D.fakeWin();
    const chrome = D.fakeChrome();
    chrome.tabs.getCurrent = async () => ({ id: 7, incognito });
    Object.assign(chrome, { history, storage: prefs });
    P.PAGES.newtab({ doc, win, chrome, api: D.fakeApi() });
    await flush();
    const section = D.one(doc.app, "start-top-sites");
    return {
      doc, section, win, chrome, toggle: D.one(section, "start-top-sites-toggle"),
      links: () => D.byRole(section, "start-top-site"),
      async refresh() { win.runTimers(); await flush(); },
    };
  }
  return { tab, store, history, byUrl, searches };
}

test("new tabs group actual recent web visits and render only deliberate origin links", async () => {
  const p = fixture();
  const now = Date.now() - 1000;
  p.byUrl.set("http://a.test/first", [now, now]);
  p.byUrl.set("https://a.test/second?q=private", [now]);
  p.byUrl.set("https://b.test/", [now, now, now - 10 * DAY]);
  p.byUrl.set("https://once.test/", [now, now - 10 * DAY]);
  p.byUrl.set("https://u:p@credentials.test/", [now, now, now, now]);
  p.byUrl.set("chrome://settings/", [now, now, now, now]);
  const page = await p.tab();
  assert.equal(page.section.hidden, false);
  assert.equal(page.toggle.getAttribute("aria-pressed"), "true");
  await page.refresh();
  assert.deepEqual(page.links().map((link) => [link.tagName, D.text(link), link.getAttribute("href")]), [
    ["A", "a.test", "https://a.test"],
    ["A", "b.test", "https://b.test"],
  ]);
  assert.equal(page.links()[0].getAttribute("rel"), "noreferrer");
  assert.ok(!D.tags(page.section).includes("IMG"));
  assert.deepEqual(page.chrome.log.updated, []);
  assert.deepEqual(page.chrome.log.created, []);
  assert.deepEqual(p.searches.map(({ maxResults }) => maxResults), [120]);
  await page.refresh();
  assert.equal(p.searches.length, 1, "no periodic lookup");
});

test("the profile preference follows open and fresh new tabs and leaves pinned links intact", async () => {
  const pinned = [{ id: "pinned", title: "내 바로가기", url: "https://pinned.test/" }];
  const p = fixture({ [PINNED]: pinned });
  const a = await p.tab();
  const b = await p.tab();
  await a.toggle.click();
  assert.equal(p.store[PREF_KEY], false);
  assert.equal(b.toggle.getAttribute("aria-pressed"), "false");
  const c = await p.tab();
  assert.equal(c.toggle.getAttribute("aria-pressed"), "false");
  for (const page of [a, b, c]) await page.refresh();
  assert.equal(p.searches.length, 0);
  await c.toggle.click();
  assert.equal(a.toggle.getAttribute("aria-pressed"), "true");
  assert.equal(p.store[PREF_KEY], true);
  assert.deepEqual(p.store[PINNED], pinned);
});

test("private and hidden tabs do not read history", async () => {
  const p = fixture();
  const privateTab = await p.tab(true);
  const hiddenTab = await p.tab(false, "hidden");
  assert.equal(privateTab.section.hidden, true);
  p.history.onVisited.emit({ url: "https://a.test/" });
  await privateTab.refresh();
  await hiddenTab.refresh();
  assert.deepEqual(p.searches, []);
  hiddenTab.doc.visibilityState = "visible";
  await hiddenTab.doc.fire("visibilitychange");
  await hiddenTab.refresh();
  assert.equal(p.searches.length, 1);
});

test("visit and deletion events rerank and invalidate an in-flight stale result", async () => {
  const p = fixture();
  const page = await p.tab();
  await page.refresh();
  const url = "https://added.test/";
  const time = Date.now() - 1000;
  p.byUrl.set(url, [time, time]);
  p.history.onVisited.emit({ url });
  await page.refresh();
  assert.deepEqual(page.links().map(D.text), ["added.test"]);

  const originalVisits = p.history.getVisits;
  let release;
  p.history.getVisits = () => new Promise((resolve) => { release = resolve; });
  p.history.onVisited.emit({ url });
  await page.refresh();
  assert.equal(typeof release, "function");
  p.byUrl.delete(url);
  p.history.onVisitRemoved.emit({ urls: [url] });
  assert.deepEqual(page.links(), []);
  p.history.getVisits = originalVisits;
  release([{ visitTime: time }, { visitTime: time }]);
  await page.refresh();
  assert.deepEqual(page.links(), []);
  await page.refresh();
  assert.match(D.one(page.section, "start-top-sites-status").textContent, /아직 없습니다/);
});
