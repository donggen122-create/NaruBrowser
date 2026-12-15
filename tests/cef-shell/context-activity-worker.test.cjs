"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const { install } = require("../../cef-host/extension/context-activity-worker.js");

const CHANGED = { type: "naru-context-activity-changed" };
const PAGE = "chrome-extension://naru/context-activity.html";
const SENDER = { id: "naru", url: PAGE, frameId: 0, tab: { incognito: false } };
const flush = () => new Promise((resolve) => setImmediate(resolve));
const reply = (json, status = 200) => ({ status, json });
const policy = (revision, collecting = true) => reply({
  ok: true, collecting, revision, domains: ["example.test", "other.test"],
});

function event() {
  const listeners = [];
  return {
    addListener: (listener) => listeners.push(listener),
    fire: (...args) => listeners.forEach((listener) => listener(...args)),
    size: () => listeners.length,
  };
}

function fixture({ ready, initialPolicy = policy("1") } = {}) {
  const requests = [];
  const browserReads = [];
  const alarms = new Map();
  const f = {
    focused: { id: 7, focused: true, type: "normal", incognito: false },
    tab: { id: 17, windowId: 7, active: true, incognito: false, url: "https://user:password@ExAmPlE.test.:443/path?private=x#frag", title: "private title" },
    readPolicy: () => initialPolicy,
    observe: () => reply({ ok: true, accepted: true }),
  };
  f.query = () => [{ ...f.tab }];
  f.lookup = () => ({ ...f.focused });
  const chrome = {
    tabs: {
      onActivated: event(), onUpdated: event(), onRemoved: event(), onAttached: event(), onDetached: event(), onReplaced: event(),
      query: async (filter) => {
        browserReads.push({ api: "tabs.query", filter });
        return f.query(filter);
      },
    },
    windows: {
      onFocusChanged: event(), onRemoved: event(),
      getLastFocused: async () => {
        browserReads.push({ api: "windows.getLastFocused" });
        return f.lookup();
      },
      get: async (id) => {
        browserReads.push({ api: "windows.get", id });
        return f.lookup(id);
      },
    },
    runtime: { onInstalled: event(), onStartup: event(), onMessage: event(), id: "naru", getURL: (file) => "chrome-extension://naru/" + file },
    alarms: {
      onAlarm: event(),
      create: async (name, options) => alarms.set(name, options),
      clear: async (name) => alarms.delete(name),
    },
  };
  const api = async (method, path, body) => {
    assert.equal(method, "POST");
    assert.equal(path, "/v1/context-activity-worker");
    requests.push(body);
    return body.op === "policy" ? f.readPolicy() : f.observe(body);
  };
  install({ chrome, api, ready });
  return Object.assign(f, {
    chrome, requests, browserReads, alarms,
    observations: () => requests.filter(({ op }) => op === "observe"),
    navigate(url) {
      f.tab.url = url;
      chrome.tabs.onUpdated.fire(f.tab.id, { url }, f.tab);
    },
    message(sender = SENDER) {
      const responses = [];
      chrome.runtime.onMessage.fire(CHANGED, sender, (response) => responses.push(response));
      return responses;
    },
    alarm() {
      assert.equal(alarms.size, 1);
      const [name] = alarms.keys();
      alarms.delete(name);
      chrome.alarms.onAlarm.fire({ name });
    },
  });
}

test("registers before host readiness and keeps all browser reads off until opted in", async () => {
  const ready = Promise.withResolvers();
  const f = fixture({ ready: ready.promise, initialPolicy: policy("disabled", false) });
  assert.equal(f.chrome.tabs.onActivated.size(), 1);
  assert.equal(f.chrome.windows.onFocusChanged.size(), 1);
  assert.equal(f.chrome.runtime.onMessage.size(), 1);
  f.chrome.windows.onFocusChanged.fire(7);
  await flush();
  assert.deepEqual(f.requests, []);
  ready.resolve();
  await flush();
  f.navigate("https://example.test/disabled");
  f.chrome.tabs.onActivated.fire({ tabId: 17, windowId: 7 });
  f.chrome.windows.onFocusChanged.fire(-1);
  await flush();
  assert.deepEqual(f.requests, [{ op: "policy" }]);
  assert.deepEqual(f.browserReads, []);
  assert.equal(f.alarms.size, 0);
});

test("app-only collection and periodic reconciliation never query browser windows or tabs", async () => {
  const f = fixture({ initialPolicy: reply({ ok: true, collecting: true, revision: "app", domains: [] }) });
  await flush();
  f.chrome.tabs.onActivated.fire({ tabId: 17, windowId: 7 });
  f.chrome.windows.onFocusChanged.fire(7);
  f.alarm();
  await flush();
  assert.deepEqual(f.browserReads, []);
  assert.deepEqual(f.observations(), []);
});

test("only the exact approved hostname reaches native despite userinfo, path, title or suffix matches", async () => {
  const f = fixture();
  await flush();
  f.navigate("https://sub.example.test/payload");
  await flush();
  f.navigate("https://example.test@outside.test/path");
  await flush();
  f.navigate("file:///example.test");
  await flush();
  f.navigate("http://other.test:81/path");
  await flush();
  assert.deepEqual(f.requests, [
    { op: "policy" },
    { op: "observe", revision: "1", domain: "example.test" },
    { op: "observe", revision: "1", domain: null },
    { op: "observe", revision: "1", domain: null },
    { op: "observe", revision: "1", domain: null },
    { op: "observe", revision: "1", domain: "other.test" },
  ]);
  assert.deepEqual(f.browserReads.find(({ api }) => api === "tabs.query").filter, { windowId: 7, active: true });
});

test("ignores unfocused, incognito and non-normal windows and mismatched active tabs", async () => {
  for (const changes of [{ focused: false }, { type: "popup" }, { incognito: true }, { state: "minimized" }]) {
    const f = fixture();
    Object.assign(f.focused, changes);
    await flush();
    assert.deepEqual(f.browserReads, [{ api: "windows.getLastFocused" }]);
    assert.deepEqual(f.observations(), [{ op: "observe", revision: "1", domain: null }]);
  }
  for (const changes of [{ windowId: 9 }, { id: -1 }, { active: false }, { incognito: true }, { discarded: true }]) {
    const f = fixture();
    Object.assign(f.tab, changes);
    await flush();
    assert.deepEqual(f.observations(), [{ op: "observe", revision: "1", domain: null }]);
  }
});

test("coalesces navigation and tab switches while an old tab query is pending", async () => {
  const f = fixture();
  const delayed = Promise.withResolvers();
  const queried = Promise.withResolvers();
  f.query = () => {
    queried.resolve();
    return delayed.promise;
  };
  const previous = { ...f.tab };
  await queried.promise;
  f.tab.id = 19;
  f.navigate("https://outside.test/path");
  f.chrome.tabs.onActivated.fire({ tabId: 19, windowId: 7 });
  f.navigate("https://other.test/path");
  f.query = () => [{ ...f.tab }];
  delayed.resolve([previous]);
  await flush();
  assert.deepEqual(f.observations(), [{ op: "observe", revision: "1", domain: "other.test" }]);
  assert.equal(f.browserReads.filter(({ api }) => api === "tabs.query").length, 2);
});

test("honors focus loss and removal even when a previous sample would report an approved address", async () => {
  const f = fixture();
  await flush();
  f.chrome.windows.onFocusChanged.fire(7);
  const delayed = Promise.withResolvers();
  const queried = Promise.withResolvers();
  f.query = () => {
    queried.resolve();
    return delayed.promise;
  };
  await queried.promise;
  f.chrome.windows.onFocusChanged.fire(-1);
  delayed.resolve([{ ...f.tab }]);
  await flush();
  assert.deepEqual(f.observations().map(({ domain }) => domain), ["example.test", null]);
  f.chrome.windows.onFocusChanged.fire(7);
  await flush();
  f.chrome.windows.onRemoved.fire(7);
  await flush();
  assert.deepEqual(f.observations().map(({ domain }) => domain), ["example.test", null, "example.test", null]);
});

test("an activated normal tab rechecks real focus after a missed window event", async () => {
  const f = fixture();
  await flush();
  f.chrome.windows.onFocusChanged.fire(-1);
  await flush();
  f.chrome.tabs.onActivated.fire({tabId: f.tab.id, windowId: f.tab.windowId});
  await flush();
  assert.deepEqual(f.observations().map(({domain}) => domain), ["example.test", null, "example.test"]);
});

test("checks whether the window stayed focused during the active tab lookup", async () => {
  const f = fixture();
  f.query = () => {
    f.focused.focused = false;
    return [{ ...f.tab }];
  };
  await flush();
  assert.deepEqual(f.observations(), [{ op: "observe", revision: "1", domain: null }]);
});

test("ignores forged settings senders and drops an old policy reply when settings change", async () => {
  const f = fixture();
  const delayed = Promise.withResolvers();
  f.readPolicy = () => delayed.promise;
  await flush();
  for (const sender of [
    { ...SENDER, id: "foreign" },
    { ...SENDER, frameId: 1 },
    { ...SENDER, tab: { incognito: true } },
    { ...SENDER, url: "https://host.test/context-activity.html" },
    { ...SENDER, url: PAGE + "/extra" },
    { ...SENDER, url: new URL("settings.html#context-awareness", PAGE).href },
  ]) assert.deepEqual(f.message(sender), []);
  assert.deepEqual(f.requests, [{ op: "policy" }]);
  assert.deepEqual(f.message(), [{ ok: true }]);
  f.readPolicy = () => policy("paused", false);
  delayed.resolve(policy("old"));
  await flush();
  assert.deepEqual(f.requests, [{ op: "policy" }, { op: "policy" }]);
  assert.deepEqual(f.browserReads, []);
  assert.equal(f.alarms.size, 0);
});

test("policy change discards a pending foreground sample and accepts only the new revision", async () => {
  const f = fixture();
  const delayed = Promise.withResolvers();
  const queried = Promise.withResolvers();
  f.query = () => {
    queried.resolve();
    return delayed.promise;
  };
  await queried.promise;
  f.readPolicy = () => policy("paused", false);
  f.message();
  delayed.resolve([{ ...f.tab }]);
  await flush();
  f.readPolicy = () => policy("resumed");
  f.query = () => [{ ...f.tab }];
  f.message({ ...SENDER, url: PAGE + "#settings-context" });
  await flush();
  assert.deepEqual(f.observations(), [{ op: "observe", revision: "resumed", domain: "example.test" }]);
});

test("recovers a failed policy check through a low-frequency alarm and stops scheduling while paused", async () => {
  const f = fixture({ initialPolicy: reply({ ok: false }, 503) });
  await flush();
  assert.deepEqual(f.browserReads, []);
  assert.deepEqual([...f.alarms.values()], [{ delayInMinutes: 2 }]);
  f.readPolicy = () => policy("enabled");
  f.alarm();
  await flush();
  assert.deepEqual(f.observations(), [{ op: "observe", revision: "enabled", domain: "example.test" }]);
  f.readPolicy = () => policy("paused", false);
  f.alarm();
  await flush();
  assert.equal(f.observations().length, 1);
  assert.equal(f.alarms.size, 0);
});
