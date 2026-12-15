"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const D = require("./fake-dom.cjs");
globalThis.NaruLocalSearch = require("../../cef-host/extension/local-search.js");
const P = require("../../cef-host/extension/pages.js");

const EXT = path.join(__dirname, "../../cef-host/extension");
const URL_ = "chrome-extension://naru/newtab.html#local-search";
const SHELL_PERMISSIONS = ["sidePanel", "storage", "tabs", "tabGroups", "sessions", "search", "bookmarks", "history", "webNavigation", "notifications", "alarms", "declarativeNetRequest"];
const flush = () => new Promise((resolve) => setImmediate(resolve));

function loadBackground(over = {}) {
  const calls = { created: [], updated: [], sent: [], ready: 0 };
  let onCommand;
  const listener = () => ({ addListener() {} });
  const chrome = {
    runtime: { sendMessage: async message => { calls.sent.push(JSON.parse(JSON.stringify(message))); if (over.sendFails) throw new Error("no receiver"); },
      getURL: (p) => `chrome-extension://naru/${p}`, onInstalled: listener(), onStartup: listener(), onMessage: listener() },
    commands: { onCommand: { addListener: (fn) => { onCommand = fn; } } },
    windows: {
      get: async (id) => over.windows?.[id] ?? { id, type: "normal", incognito: false },
      getLastFocused: async () => ({ id: 1 }),
    },
    tabs: {
      query: async ({ windowId }) => (over.tabs ?? []).filter((t) => t.windowId === windowId),
      create: async (props) => { calls.created.push(JSON.parse(JSON.stringify(props))); },
      update: async (id, props) => { calls.updated.push(JSON.parse(JSON.stringify([id, props]))); },
      onCreated: listener(), onUpdated: listener(),
    },
    webNavigation: { onCreatedNavigationTarget: listener() },
    sidePanel: { setPanelBehavior: async () => {} },
    storage: { local: { get: async () => ({}), set: async () => {} } },
    declarativeNetRequest: { getDynamicRules: async () => [] },
    tabGroups: {},
  };
  const naruApi = async (_m, p) => { if (p === "/v1/ready") calls.ready += 1; return { status: 200 }; };
  const noop = () => ({ install() {}, start() {}, onState() {}, run: async () => {} });
  const ctx = vm.createContext({
    chrome, naruApi, console, setTimeout, navigator: {},
    importScripts(...scripts) {
      for (const name of scripts) {
        if (["privacy-filter-worker.js", "auto-sync-worker.js", "context-activity-worker.js", "activity-draft.js"].includes(name)) {
          vm.runInContext(fs.readFileSync(path.join(EXT, name), "utf8"), ctx, { filename: name });
        }
      }
    },
    NaruPopupTabs: { createPopupTabs: noop }, NaruHistoryBridge: { createHistoryBridge: noop },
    NaruAttention: { createAttention: noop }, NaruImport: { createImporter: noop },
  });
  vm.runInContext(fs.readFileSync(path.join(EXT, "background.js"), "utf8"), ctx);
  return { fire: (command, tab) => onCommand(command, tab), calls };
}

test("manifest: the command exists, Alt+Shift+Y stays, and no permission is added", () => {
  const m = JSON.parse(fs.readFileSync(path.join(EXT, "manifest.json"), "utf8"));
  assert.deepEqual(m.commands._execute_action, { suggested_key: { default: "Alt+Shift+Y" } });
  assert.equal(m.commands["open-local-search"].suggested_key.windows, "Alt+Shift+F");
  assert.ok(m.commands["open-local-search"].description);
  assert.deepEqual(m.permissions, SHELL_PERMISSIONS);
});

test("background: a window without the search tab gets one, active, in that window; the ready call stays", async () => {
  const b = loadBackground({ tabs: [{ id: 5, windowId: 2, url: "chrome-extension://naru/newtab.html" }, { id: 6, windowId: 3, url: URL_ }] });
  b.fire("something-else", { windowId: 2 });
  b.fire("open-local-search", { windowId: 2 });
  await flush();
  assert.deepEqual(b.calls.created, [{ windowId: 2, url: URL_, active: true }]); // the ordinary new tab (5) and the other window (6) are left alone
  assert.deepEqual(b.calls.updated, []);
  assert.equal(b.calls.ready, 1);
});

test("background: the dedicated tab of the same window is focused and asked again", async () => {
  const b = loadBackground({ tabs: [{ id: 6, windowId: 3, url: URL_ }] });
  b.fire("open-local-search", { windowId: 3 });
  await flush();
  assert.deepEqual(b.calls.created, []);
  assert.deepEqual(b.calls.updated, [[6, { active: true }]]);
  assert.deepEqual(b.calls.sent, [{ type: "naru:local-search-open", tabId: 6 }]);
});

test("background: a loading search tab (no receiver yet) is fine; private or odd windows are refused", async () => {
  const b = loadBackground({ tabs: [{ id: 6, windowId: 3, pendingUrl: URL_ }], sendFails: true, windows: { 8: { id: 8, type: "normal", incognito: true }, 9: { id: 9, type: "popup", incognito: false } } });
  b.fire("open-local-search", { windowId: 3 });
  b.fire("open-local-search", { windowId: 8 });
  b.fire("open-local-search", { windowId: 9 });
  await flush();
  assert.deepEqual(b.calls.updated, [[6, { active: true }]]);
  assert.deepEqual(b.calls.created, []);
});

test("background: repeated events of one window are coalesced, other windows are not", async () => {
  const b = loadBackground();
  b.fire("open-local-search", { windowId: 2 });
  b.fire("open-local-search", { windowId: 2 });
  b.fire("open-local-search", { windowId: 4 });
  await flush();
  assert.deepEqual(b.calls.created.map((c) => c.windowId).sort(), [2, 4]);
  b.fire("open-local-search", { windowId: 2 }); // after the first run finished
  await flush();
  assert.equal(b.calls.created.length, 3);
});

function newtab(hash) {
  const doc = D.makeDoc(); const api = D.fakeApi(); const win = D.fakeWin(); const chrome = D.fakeChrome();
  win.location.hash = hash;
  let onMessage;
  chrome.runtime.id = "naru-id";
  chrome.tabs.getCurrent = async () => ({id: 9});
  chrome.runtime.onMessage = { addListener: (fn) => { onMessage = fn; } };
  P.PAGES.newtab({ doc, win, chrome, api });
  return { doc, win, chrome, root: doc.app, send: (m, s) => onMessage(m, s) };
}

test("new tab: the dedicated fragment opens the panel with focus in the field; a plain new tab stays closed", () => {
  const t = newtab("#local-search");
  assert.equal(D.one(t.root, "local-search-panel").hidden, false);
  assert.equal(t.doc.activeElement, D.one(t.root, "local-search-input"));
  const plain = newtab("");
  assert.equal(D.one(plain.root, "local-search-panel").hidden, true);
});

test("new tab: only the background's exact message reopens a closed panel", async () => {
  const t = newtab("#local-search");
  const panel = () => D.one(t.root, "local-search-panel");
  D.one(t.root, "local-search-input").fire("keydown", { key: "Escape" });
  assert.equal(panel().hidden, true);
  t.send({ type: "naru:local-search-open", tabId: 9 }, { id: "naru-id", tab: { id: 1 } }); // from a page: refused
  t.send({ type: "naru:local-search-open", tabId: 9 }, { id: "other" });                  // from another extension: refused
  t.send({ type: "naru:local-search-open", tabId: 9 }, undefined);                        // no sender: refused
  t.send({ type: "other" }, { id: "naru-id" });
  assert.equal(panel().hidden, true);
  t.send({ type: "naru:local-search-open", tabId: 10 }, { id: "naru-id" });
  await flush();
  assert.equal(panel().hidden, true);
  t.send({ type: "naru:local-search-open", tabId: 9 }, { id: "naru-id" });
  await flush();
  assert.equal(panel().hidden, false);
  assert.equal(t.doc.activeElement, D.one(t.root, "local-search-input"));
});

// ---- mini chat popup (open-mini-chat) ----

const MINI = "chrome-extension://naru/minichat.html";

// Objects made inside the worker's VM have another Object.prototype: copy them into this realm before deepStrictEqual.
const clone = (value) => (value === undefined ? value : JSON.parse(JSON.stringify(value)));

function loadMini(over = {}) {
  const calls = { native: [], created: [], windowUpdates: [], tabsCreated: [] };
  let onCommand; let onMessage;
  const onRemoved = [];
  const listener = () => ({ addListener() {} });
  const chrome = {
    runtime: { id: "naru-id", sendMessage: async () => {}, getURL: (p) => `chrome-extension://naru/${p}`,
      onInstalled: listener(), onStartup: listener(), onMessage: { addListener: (fn) => { onMessage = fn; } } },
    commands: { onCommand: { addListener: (fn) => { onCommand = fn; } } },
    windows: {
      get: async (id) => { if (over.windows && over.windows[id] === null) throw new Error("closed"); return over.windows?.[id] ?? { id, type: "normal", incognito: false }; },
      getLastFocused: async () => { if (over.noNormal) throw new Error("none"); return { id: 1, type: "normal", incognito: false }; },
      create: async (props) => { calls.created.push(clone(props)); return { id: 90, tabs: [{ id: 78 }] }; },
      update: async (id, props) => { calls.windowUpdates.push(clone([id, props])); },
    },
    tabs: {
      query: async () => [], get: async (id) => over.tabs?.get(id),
      create: async (props) => { calls.tabsCreated.push(clone(props)); return { id: 77 }; }, update: async () => {},
      onCreated: listener(), onUpdated: listener(), onRemoved: { addListener: (fn) => onRemoved.push(fn) },
    },
    webNavigation: { onCreatedNavigationTarget: listener() },
    sidePanel: { setPanelBehavior: async () => {} },
    storage: { local: { get: async () => ({}), set: async () => {} }, session: over.session },
    tabGroups: {},
  };
  const noop = () => ({ install() {}, start() {}, onState() {}, run: async () => {} });
  const naruApi = async (method, route, body) => {
    if (route === "/v1/ready") return { status: 200 };
    calls.native.push([method, route, clone(body)]);
    return over.miniPopupReply ?? { status: 200, json: { ok: true } };
  };
  const ctx = vm.createContext({
    chrome, naruApi, console, setTimeout, navigator: {},
    importScripts(...scripts) {
      for (const name of scripts) {
        if (["auto-sync-worker.js", "context-activity-worker.js", "activity-draft.js"].includes(name)) {
          vm.runInContext(fs.readFileSync(path.join(EXT, name), "utf8"), ctx, { filename: name });
        }
      }
    },
    NaruPopupTabs: { createPopupTabs: noop }, NaruHistoryBridge: { createHistoryBridge: noop },
    NaruAttention: { createAttention: noop }, NaruImport: { createImporter: noop }, NaruPrivacyFilter: { create: noop },
  });
  vm.runInContext(fs.readFileSync(path.join(EXT, "background.js"), "utf8"), ctx);
  const message = (m, sender) => new Promise((resolve) => { const kept = onMessage(m, sender, (reply) => resolve(clone(reply))); if (!kept) resolve("refused"); });
  return { fire: (tab) => onCommand("open-mini-chat", tab), closeTab: (id) => onRemoved.forEach((listener) => listener(id)), message, calls };
}

test("mini chat manifest: a keyless command with a Korean description, no new permission", () => {
  const m = JSON.parse(fs.readFileSync(path.join(EXT, "manifest.json"), "utf8"));
  assert.deepEqual(m.commands["open-mini-chat"], { description: "작은 대화 창 열기" });
  assert.equal(m.commands._execute_action.suggested_key.default, "Alt+Shift+Y");
  // The permission list is the one of the shell as it stands; the popup adds none (windows/tabs/runtime need no entry).
  assert.deepEqual(m.permissions, SHELL_PERMISSIONS);
});

test("mini chat: concurrent ordinary requests share one native popup open", async () => {
  let finishOpen;
  const miniPopupReply = new Promise((resolve) => { finishOpen = resolve; });
  const b = loadMini({ miniPopupReply });
  b.fire({ id: 5, windowId: 2 });
  b.fire({ id: 5, windowId: 2 });
  await flush();
  assert.deepEqual(b.calls.native, [["POST", "/v1/mini-popup-open", {}]]);
  const opened = b.message({ type: "naru:mini-chat-open" }, {
    id: "naru-id", url: "chrome-extension://naru/settings.html", tab: { windowId: 2 },
  });
  await flush();
  finishOpen({ status: 200, json: { ok: true } });
  assert.deepEqual(await opened, { ok: true });
  assert.deepEqual(b.calls.native, [["POST", "/v1/mini-popup-open", {}]]);
  assert.deepEqual(b.calls.created, []);
  assert.deepEqual(b.calls.windowUpdates, []);
});

test("mini chat: the worker reports a native host refusal as failure", async () => {
  const own = { id: "naru-id", url: "chrome-extension://naru/settings.html", tab: { windowId: 2 } };
  for (const miniPopupReply of [{ status: 200, json: { ok: false } }, { status: 403, json: { ok: true } }]) {
    const b = loadMini({ miniPopupReply });
    assert.deepEqual(await b.message({ type: "naru:mini-chat-open" }, own), { ok: false });
    assert.deepEqual(b.calls.native, [["POST", "/v1/mini-popup-open", {}]]);
    assert.deepEqual(b.calls.created, []);
    assert.deepEqual(b.calls.windowUpdates, []);
  }
});

test("mini chat: private origin, popup-only origin and no ordinary window open nothing", async () => {
  const b = loadMini({ windows: { 8: { id: 8, type: "normal", incognito: true }, 9: { id: 9, type: "popup", incognito: false } }, noNormal: true });
  b.fire({ id: 1, windowId: 3, incognito: true });
  b.fire({ id: 1, windowId: 8 });
  await flush();
  b.fire({ id: 1, windowId: 9 });
  await flush();
  assert.deepEqual(b.calls.created, []);
  assert.deepEqual(b.calls.windowUpdates, []);
});

test("mini chat messages: only this extension's own pages; 전체 대화 only from the popup page and in an ordinary window", async () => {
  const b = loadMini();
  const own = { id: "naru-id", url: "chrome-extension://naru/settings.html" };
  assert.equal(await b.message({ type: "naru:mini-chat-open" }, { id: "other", url: own.url }), "refused");
  assert.equal(await b.message({ type: "naru:mini-chat-open" }, { id: "naru-id", url: "https://example.com/" }), "refused");
  assert.equal(await b.message({ type: "naru:mini-chat-open" }, { ...own, tab: { incognito: true } }), "refused");
  assert.deepEqual(b.calls.native, []);
  assert.deepEqual(await b.message({ type: "naru:mini-chat-open" }, own), { ok: true });
  assert.deepEqual(b.calls.native, [["POST", "/v1/mini-popup-open", {}]]);
  assert.equal(await b.message({ type: "naru:mini-chat-open-full" }, own), "refused");          // not the popup page
  assert.equal(await b.message({ type: "naru:mini-chat-open-full" }, { id: "x", url: MINI }), "refused");
  assert.deepEqual(b.calls.tabsCreated, []);
  assert.deepEqual(await b.message({ type: "naru:mini-chat-open-full" }, { id: "naru-id", url: MINI + "#a", tab: { windowId: 40 } }), { ok: true });
  assert.deepEqual(b.calls.tabsCreated, [{ windowId: 1, url: "chrome-extension://naru/conversation.html", active: true }]); // never in the popup (40)
  const lone = loadMini({ noNormal: true });
  await lone.message({ type: "naru:mini-chat-open-full" }, { id: "naru-id", url: MINI });
  assert.deepEqual(lone.calls.created, [{ url: "chrome-extension://naru/conversation.html", type: "normal", focused: true, incognito: false }]);
  // With a nonce only the opaque nonce is in the address; a malformed one is refused; the tab id comes back.
  const popup = { id: "naru-id", url: MINI, tab: { windowId: 40 } };
  const nonce = "0123456789abcdef0123456789abcdef";
  assert.deepEqual(await b.message({ type: "naru:mini-chat-open-full", nonce }, popup), { ok: true, tabId: 77 });
  assert.equal(b.calls.tabsCreated.at(-1).url, "chrome-extension://naru/conversation.html#naru-draft=" + nonce);
  assert.equal(await b.message({ type: "naru:mini-chat-open-full", nonce: "short" }, popup), "refused");
  assert.equal(await b.message({ type: "naru:mini-chat-open-full", nonce: "x/../y".padEnd(30, "a") }, popup), "refused");
});

test("mini chat: private, popup and explicitly closed request windows cannot delegate or join an open request", async () => {
  let finishOpen;
  const miniPopupReply = new Promise((resolve) => { finishOpen = resolve; });
  const b = loadMini({
    miniPopupReply,
    windows: { 6: null, 8: { id: 8, type: "normal", incognito: true }, 9: { id: 9, type: "popup" } },
  });
  const blocked = [{ windowId: 6 }, { windowId: 8 }, { windowId: 9 }];
  for (const tab of blocked) b.fire(tab);
  await flush();
  assert.deepEqual(b.calls.native, []);

  b.fire(); // a command without a tab uses the last focused ordinary window
  await flush();
  assert.deepEqual(b.calls.native, [["POST", "/v1/mini-popup-open", {}]]);
  const replies = [];
  const message = { type: "naru:mini-chat-open" };
  const own = { id: "naru-id", url: "chrome-extension://naru/settings.html" };
  for (const tab of blocked) b.message(message, { ...own, tab }).then((reply) => replies.push(reply));
  await flush();
  assert.deepEqual(replies, [{ ok: false }, { ok: false }, { ok: false }]);
  finishOpen({ status: 200, json: { ok: true } });
  await flush();
  assert.deepEqual(b.calls.native, [["POST", "/v1/mini-popup-open", {}]]);
  assert.deepEqual(b.calls.created, []);
  assert.deepEqual(b.calls.windowUpdates, []);
});

const CONVERSATION = "chrome-extension://naru/conversation.html";

function draftHarness() {
  const data = new Map();
  const calls = [];
  let gate = null;
  let reject = () => false;
  const session = {
    get: async (key) => ({ [key]: clone(data.get(key)) }),
    async set(values) {
      if (gate) await gate;
      if (reject(values)) throw new Error("session quota");
      calls.push("set");
      for (const [key, value] of Object.entries(values)) data.set(key, clone(value));
    },
    async remove(key) { calls.push("remove"); data.delete(key); },
  };
  const tabs = new Map([
    [1, { id: 1, windowId: 1 }], [2, { id: 2, windowId: 1 }],
    [3, { id: 3, windowId: 3 }], [4, { id: 4, windowId: 4, incognito: true }],
  ]);
  const worker = loadMini({ tabs, session, windows: { 3: { type: "popup" }, 4: { type: "normal", incognito: true } } });
  const message = (id, body, sender = {}) => worker.message({ type: "naru:conversation-drafts", ...body },
    { id: "naru-id", url: CONVERSATION, tab: tabs.get(id), ...sender });
  function page(id, { reply, read, pageName = "conversation" } = {}) {
    const doc = D.makeDoc(); const win = D.fakeWin(); const chrome = D.fakeChrome({ tabId: id });
    const api = D.fakeApi(reply);
    win.crypto = require("node:crypto").webcrypto;
    chrome.storage = { session };
    const sender = { url: chrome.runtime.getURL(pageName + ".html") };
    chrome.runtime.sendMessage = (m) => m.type === "naru:conversation-drafts" ? (m.action === "load" && read ? read() : message(id, m, sender)) : null;
    P.PAGES[pageName]({ doc, win, chrome, api });
    const input = D.one(doc.app, pageName === "newtab" ? "start-input" : "prompt");
    const select = async (id, over = {}) => {
      const ai = D.sampleAi(over);
      api.push({ ...ai, workspace: { ...ai.workspace, active_id: id } });
      await flush();
    };
    const type = async (text) => { input.value = text; await input.fire("input"); };
    return { input, select, type, api, doc, chrome };
  }
  return {
    message, page, data, calls, rejectWrite: (fn) => { reject = fn; },
    stallWrite() { let resume; gate = new Promise((resolve) => { resume = resolve; }); return () => { gate = null; resume(); }; },
    close(id) { tabs.delete(id); worker.closeTab(id); },
  };
}

test("conversation draft storage uses the sender's ordinary tab and serializes updates before a reload", async () => {
  const h = draftHarness();
  const resume = h.stallWrite();
  const draft = { text: "  한 줄\n다음 줄 ", version: "1:1" };
  const saving = h.message(1, { action: "edit", owner: "c1", ...draft });
  const reading = h.message(1, { action: "load" });
  await flush();
  assert.equal(h.data.size, 0);
  resume();
  assert.deepEqual(await saving, { ok: true });
  assert.deepEqual(await reading, { ok: true, drafts: [["c1", draft]] });
  assert.deepEqual(await h.message(2, { action: "load", tabId: 1 }), { ok: true, drafts: [] });
  assert.deepEqual(await h.message(3, { action: "load" }), { ok: false });
  assert.equal(await h.message(4, { action: "load" }), "refused");
  assert.equal(await h.message(1, { action: "load" }, { url: MINI }), "refused");
  assert.equal(await h.message(1, { action: "load" }, { id: "another-extension" }), "refused");
  assert.equal(await h.message(1, { action: "load" }, { frameId: 1 }), "refused");
  await h.message(1, { action: "edit", owner: "c1", ...draft });
  assert.deepEqual(h.calls, ["set"], "writing unchanged text has no storage cost");
  h.close(1);
  await flush();
  assert.equal(h.data.size, 0);
});

test("reloading an ordinary conversation recovers exact per-conversation text, and clearing it stays cleared", async () => {
  const h = draftHarness();
  const original = h.page(1);
  await original.select("c1");
  await original.type("  첫째\n\n다음 줄\t ");
  await original.select("c2");
  await original.type("둘째 대화");
  const duplicate = h.page(2);
  await duplicate.select("c2");
  assert.equal(duplicate.input.value, "");
  const reload = h.page(1);
  await reload.select("c2");
  assert.equal(reload.input.value, "둘째 대화");
  await reload.type("");
  await reload.select("c1");
  assert.equal(reload.input.value, "  첫째\n\n다음 줄\t ");
  const returned = h.page(1);
  await returned.select("c2");
  assert.equal(returned.input.value, "");
  await returned.select("c1");
  assert.equal(returned.input.value, "  첫째\n\n다음 줄\t ");
});

test("new tab Ask stages the question for the same tab and the exact created conversation", async () => {
  const h = draftHarness();
  const ask = h.page(1, { pageName: "newtab", reply: (cmd) => cmd.type === "ai_new_conversation"
    ? { ok: true, conversation_id: "c2" } : { ok: true } });
  await ask.select("c1", { agent: { available: true, enabled: true, mode: "navigate" } });
  await D.one(ask.doc.app, "mode-ask").click();
  await ask.type("다른 탭에 보이면 안 되는 질문");
  await D.one(ask.doc.app, "start-form").fire("submit");
  assert.deepEqual(ask.chrome.log.updated, [[1, { url: CONVERSATION }]]);
  assert.deepEqual(ask.api.commands.filter((cmd) => cmd.type !== "ai_status"), [
    { type: "ai_new_conversation", project_id: null, return_conversation_id: true },
  ]);
  const copied = h.page(2);
  await copied.select("c2");
  assert.equal(copied.input.value, "");
  const sameTab = h.page(1);
  await sameTab.select("c1");
  assert.equal(sameTab.input.value, "", "a racing active selection cannot take this handoff");
  await sameTab.select("c2");
  assert.equal(sameTab.input.value, "다른 탭에 보이면 안 되는 질문");
  assert.deepEqual(sameTab.api.commands.filter((cmd) => cmd.type === "ai_send"), []);
  await sameTab.type("");
  const reload = h.page(1);
  await reload.select("c2");
  assert.equal(reload.input.value, "");
});

test("a delayed restore does not replace text edited before it arrived, including a cleared edit", async () => {
  const h = draftHarness();
  let restore;
  const p = h.page(1, { read: () => new Promise((resolve) => { restore = resolve; }) });
  await p.select("c1");
  await p.type("지우기로 한 글");
  await p.type("");
  await p.select("c2");
  await p.type("방금 쓴 글");
  restore({ ok: true, drafts: [["c1", "오래된 첫째"], ["c2", "오래된 둘째"], ["c3", "보관된 글"]].map(([id, text]) => [id, { text, version: "1:1" }]) });
  await flush();
  assert.equal(p.input.value, "방금 쓴 글");
  await p.select("c1");
  assert.equal(p.input.value, "");
  await p.select("c3");
  assert.equal(p.input.value, "보관된 글");
});

test("a submitted version is not offered again across navigation, and a failure restores only its own saved version", async () => {
  const h = draftHarness();
  let finish;
  const sending = h.page(1, { reply: (command) => command.type === "ai_send" ? new Promise((resolve) => { finish = resolve; }) : { ok: true } });
  await sending.select("c1");
  await sending.type("보낸 글");
  await sending.input.fire("keydown", { key: "Enter" });
  await flush();
  const whilePending = h.page(1);
  await whilePending.select("c1");
  assert.equal(whilePending.input.value, "");
  await whilePending.type("보낸 글"); // the same text is still a newer edit
  finish({ ok: true });
  await flush();
  const after = h.page(1);
  await after.select("c1");
  assert.equal(after.input.value, "보낸 글");

  const failed = h.page(2, { reply: (command) => command.type === "ai_send" ? { ok: false, error: "실패" } : { ok: true } });
  await failed.select("c2");
  await failed.type("전송 실패한 글");
  await failed.input.fire("keydown", { key: "Enter" });
  await flush();
  const retry = h.page(2);
  await retry.select("c2");
  assert.equal(retry.input.value, "전송 실패한 글");
});

test("stored ordinary text stays separate from a waiting question across reload", async () => {
  const h = draftHarness();
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: "guard" } });
  ai.workspace.conversations[0].runtime = "v1";
  const waiting = {
    ...ai, session: { id: "c1", status: "suspended", suspension: {
      id: "ask", kind: "ask-user-question", questions: [{ question: "어느 쪽?", header: "선택", options: [] }],
    } },
  };
  const page = h.page(1);
  await page.select("c1", ai);
  await page.type("일반 초안\n둘째 줄");
  await page.select("c1", waiting);
  assert.equal(page.input.value, "");
  await page.type("질문의 임시 답");
  const reload = h.page(1);
  await reload.select("c1", waiting);
  assert.equal(reload.input.value, "");
  await reload.select("c1", ai);
  assert.equal(reload.input.value, "일반 초안\n둘째 줄");
});

test("newer text saved during the first send follows the confirmed conversation id", async () => {
  const h = draftHarness();
  let finish;
  const p = h.page(1, { reply: (command) => command.type === "ai_send" ? new Promise((resolve) => { finish = resolve; }) : { ok: true } });
  await p.select(null);
  await p.type("첫 메시지");
  await p.input.fire("keydown", { key: "Enter" });
  await flush();
  await p.type("처음 보낸 뒤 이어 쓴 글");
  await p.select("c1");
  finish({ ok: true, conversation_id: "c1" });
  await flush();
  const reload = h.page(1);
  await reload.select("c1");
  assert.equal(reload.input.value, "처음 보낸 뒤 이어 쓴 글");
  await reload.select(null);
  assert.equal(reload.input.value, "");
});

test("session drafts use the prompt codepoint limit and reject an old copy after a storage failure", async () => {
  const h = draftHarness();
  const page = h.page(1);
  await page.select("c1");
  const long = "🙂".repeat(128001);
  await page.type(long);
  await flush();
  assert.equal((await h.message(1, { action: "load" })).drafts[0][1].text, long);
  await page.select("c2");
  await page.type("다른 대화 초안");
  await page.select("c1");
  h.rejectWrite((values) => Object.values(values).some((entries) => entries.some(([, value]) => value.text === "최신 본문")));
  await page.type("최신 본문");
  await flush();
  assert.equal(page.input.value, "최신 본문");
  assert.equal(D.one(page.doc.app, "draft-storage-note").hidden, false);
  await page.select("c2");
  assert.equal(D.one(page.doc.app, "draft-storage-note").hidden, true);
  assert.equal(page.input.value, "다른 대화 초안");
  await page.select("c1");
  assert.equal(D.one(page.doc.app, "draft-storage-note").hidden, false);
  const reload = h.page(1);
  await reload.select("c1");
  assert.equal(reload.input.value, "");
  await page.type("다음 편집본");
  await flush();
  assert.equal(D.one(page.doc.app, "draft-storage-note").hidden, true);
});
const memoryStorage = () => { const store = new Map(); return { store, getItem: (k) => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) }; };

test("mini chat page: same transcript and composer, no tab switch; the draft goes once to the one tab that got the nonce, never through storage; the popup closes only on an accepted, unchanged hand-over", async () => {
  for (const scenario of ["accepted", "refused", "edited", "second-claim", "wrong-tab", "not-opened", "plain", "typed-while-opening"]) {
    const doc = D.makeDoc(); const api = D.fakeApi(); const win = D.fakeWin(); const chrome = D.fakeChrome();
    const storage = memoryStorage(); let closed = 0; let listener;
    win.localStorage = storage;
    win.crypto = require("node:crypto").webcrypto;
    win.close = () => { closed += 1; };
    chrome.runtime.id = "naru-id";
    chrome.runtime.getURL = (p) => `chrome-extension://naru/${p}`;
    chrome.runtime.onMessage = { addListener: (fn) => { listener = fn; } };
    chrome.runtime.sendMessage = async (m) => {
      chrome.log.messages.push(m);
      if (m.type !== "naru:mini-chat-open-full") return undefined;
      if (scenario === "not-opened") return { ok: false };
      if (scenario === "typed-while-opening") D.one(doc.app, "prompt").value = "방금 쓴 글";
      return m.nonce ? { ok: true, tabId: 5 } : { ok: true };
    };
    P.PAGES.minichat({ doc, win, chrome, api });
    api.push(D.sampleAi());
    await flush();
    assert.equal(D.byRole(doc.app, "mini-chat").length, 1);
    assert.equal(D.byRole(doc.app, "panel-switch").length, 0);
    const input = D.one(doc.app, "prompt");
    input.value = ["plain", "typed-while-opening"].includes(scenario) ? "  " : "작성 중인 글";
    await input.fire("input");
    await D.one(doc.app, "open-full").click();
    await flush();
    const opens = chrome.log.messages.filter((m) => m.type === "naru:mini-chat-open-full");
    assert.equal(opens.length, 1);
    assert.equal(storage.store.size, 0); // nothing on disk
    assert.ok(!JSON.stringify(opens).includes("작성 중인 글")); // and the text is not in the message to the worker (so not in an address)
    assert.deepEqual(api.commands.filter((c) => /send|ask|submit/i.test(JSON.stringify(c))), []); // nothing is sent
    assert.equal(chrome.log.created.length, 0);
    if (scenario === "typed-while-opening") { assert.equal(closed, 0); assert.equal(input.value, "방금 쓴 글"); continue; }
    if (scenario === "plain") { assert.equal(opens[0].nonce, undefined); assert.equal(closed, 1); continue; }
    assert.match(opens[0].nonce, /^[0-9a-f]{32}$/);
    assert.equal(closed, 0); // never closed before the acknowledgement
    const nonce = opens[0].nonce;
    const send = (message, tabId = 5) => {
      let reply; // the popup answers synchronously once the tab id is known
      const kept = listener(message, { id: "naru-id", url: CONVERSATION + "#naru-draft=" + nonce, tab: { id: tabId } }, (r) => { reply = clone(r); });
      return { kept, reply };
    };
    const claimMsg = { type: "naru:mini-draft-claim", nonce };
    const ack = (accepted) => ({ type: "naru:mini-draft-ack", nonce, accepted });
    if (scenario === "not-opened") { assert.deepEqual(send(claimMsg), { kept: false, reply: undefined }); assert.equal(closed, 0); continue; } // nothing pending any more
    assert.deepEqual(send({ type: "naru:mini-draft-claim", nonce: "0".repeat(32) }), { kept: false, reply: undefined }); // a wrong nonce gets nothing
    if (scenario === "wrong-tab") { assert.deepEqual(send(claimMsg, 6).reply, { ok: false }); assert.equal(closed, 0); continue; }
    assert.deepEqual(send(claimMsg).reply, { ok: true, text: "작성 중인 글", id: "c1" });
    if (scenario === "second-claim") { assert.deepEqual(send(claimMsg).reply, { ok: false }); send(ack(true)); assert.equal(closed, 0); continue; }
    if (scenario === "edited") { input.value = "그 사이에 쓴 다른 글"; await input.fire("input"); }
    send(ack(scenario === "accepted" || scenario === "edited"));
    assert.equal(closed, scenario === "accepted" ? 1 : 0);
    assert.equal(input.value, scenario === "edited" ? "그 사이에 쓴 다른 글" : "작성 중인 글"); // the popup's text is never removed
  }
});

test("conversation page: a nonce fragment takes the draft into an empty field in the same conversation only", async () => {
  const nonce = "abcdef0123456789abcdef0123456789";
  for (const scenario of ["empty", "busy", "unassigned", "other conversation", "switched during claim"]) {
    const doc = D.makeDoc(); const api = D.fakeApi(); const win = D.fakeWin(); const chrome = D.fakeChrome();
    const storage = memoryStorage();
    storage.setItem(P.DRAFT_KEY, "새 탭에서 쓴 초안");
    win.localStorage = storage;
    win.location.hash = "#naru-draft=" + nonce;
    const replaced = [];
    win.location.pathname = "/conversation.html"; win.location.search = "";
    win.history = { replaceState: (...a) => { replaced.push(a[2]); win.location.hash = ""; } };
    const ai = D.sampleAi();
    const draft = "미니에서 온 글";
    if (scenario === "unassigned") ai.workspace.active_id = null;
    const claim = { ok: true, text: draft, id: scenario === "other conversation" ? "c2" : ai.workspace.active_id };
    let finishClaim;
    chrome.runtime.sendMessage = async (m) => {
      chrome.log.messages.push(clone(m));
      if (m.type !== "naru:mini-draft-claim") return { ok: true };
      if (scenario === "switched during claim") return new Promise((resolve) => { finishClaim = resolve; });
      return claim;
    };
    P.PAGES.conversation({ doc, win, chrome, api });
    const fieldBusy = scenario === "busy";
    if (fieldBusy) D.one(doc.app, "prompt").value = "이미 있던 초안";
    assert.deepEqual(chrome.log.messages.filter((m) => m.type === "naru:mini-draft-claim"), []);
    api.push(ai);
    if (finishClaim) {
      api.push(D.sampleAi({ workspace: { ...ai.workspace, active_id: "c2" } }));
      api.push(ai); // even returning to the original view cancels an in-flight handoff
      finishClaim(claim);
    }
    await flush(); await flush();
    const accepted = scenario === "empty" || scenario === "unassigned";
    const types = chrome.log.messages.map((m) => m.type).filter((t) => t.startsWith("naru:mini-draft"));
    assert.deepEqual(types, ["naru:mini-draft-claim", "naru:mini-draft-ack"]);
    assert.equal(chrome.log.messages.find((m) => m.type === "naru:mini-draft-ack").accepted, accepted, scenario);
    assert.equal(D.one(doc.app, "prompt").value, fieldBusy ? "이미 있던 초안" : accepted ? draft : "", scenario);
    assert.equal(storage.getItem(P.DRAFT_KEY), null);
    assert.deepEqual(replaced, ["/conversation.html"]); // the token is gone after the answer
    assert.deepEqual(api.commands.filter((c) => /send|ask|submit/i.test(JSON.stringify(c))), []);
  }
  const plain = D.makeDoc(); const win = D.fakeWin(); const chrome = D.fakeChrome();
  win.localStorage = memoryStorage();
  P.PAGES.conversation({ doc: plain, win, chrome, api: D.fakeApi() }); // no fragment: nothing is asked
  await flush();
  assert.deepEqual(chrome.log.messages.filter((m) => String(m.type).startsWith("naru:mini-draft")), []);
});

test("settings: mini popup gates its shortcut rows and shares the host binding with appearance", async (t) => {
  const { ROWS } = require("../../cef-host/extension/settings-catalog.js");
  const command = "open_mini_popup";
  let enabled = false;
  let chord = { ctrl: true, alt: false, shift: true, code: "KeyK" };
  const controls = [];
  const shortcutCalls = [];
  const api = Object.assign(async (method, route, body) => {
    assert.equal(route, "/v1/shortcuts");
    shortcutCalls.push([method, body]);
    if (method === "POST" && body.action === "reset_one" && body.command === command) chord = null;
    const shortcuts = ROWS.filter((row) => row.sectionId === "keyboard-shortcuts" && row.shortcutCommand)
      .map(({ shortcutCommand }) => ({
        command: shortcutCommand, chord: shortcutCommand === command ? chord : null, default_chord: null,
      }));
    return { status: 200, json: { ok: true, shortcuts } };
  }, D.fakeApi());
  api.settingsControls = async (body) => {
    if (body.op === "get_all") {
      return { ok: true, third_party_cookies: { supported: true, value: "allow" } };
    }
    controls.push(body);
    if (body.op === "set_mini_popup_enabled") enabled = body.value;
    return { ok: true, mini_popup_enabled: enabled };
  };

  const mini = D.mountSettings({ hash: "#mini-popup", api });
  t.after(() => mini.page.dispose());
  const miniRow = (id) => mini.doc.getElementById(`settings-row-${id}`);
  await flush();
  assert.deepEqual(controls, [{ op: "get_mini_popup" }]);
  const toggle = D.all(miniRow("mini-popup-enabled"), (node) => node.getAttribute("role") === "switch")[0];
  assert.equal(toggle.getAttribute("aria-checked"), "false");
  assert.equal(miniRow("mini-popup-shortcut"), null);
  assert.equal(miniRow("reset-mini-popup-shortcut"), null);
  assert.deepEqual(shortcutCalls, []);

  await toggle.click();
  await flush();
  assert.deepEqual(controls, [{ op: "get_mini_popup" }, { op: "set_mini_popup_enabled", value: true }]);
  assert.equal(toggle.getAttribute("aria-checked"), "true");
  const shortcutRow = miniRow("mini-popup-shortcut");
  const edit = D.one(shortcutRow, "shortcut-edit");
  assert.equal(shortcutRow.getAttribute("data-command"), command);
  assert.equal(D.text(edit), "Ctrl + Shift + K");
  assert.deepEqual(shortcutCalls, [["GET", undefined]]);

  const appearance = D.mountSettings({ hash: "#appearance/keyboard-shortcuts", api });
  t.after(() => appearance.page.dispose());
  await flush();
  const appearanceRow = D.byRole(appearance.root, "shortcut-row").find((row) => row.getAttribute("data-command") === command);
  assert.equal(D.text(D.one(appearanceRow, "shortcut-edit")), D.text(edit));

  await D.one(miniRow("reset-mini-popup-shortcut"), "shortcut-reset").click();
  assert.deepEqual(shortcutCalls.at(-1), ["POST", { action: "reset_one", command }]);
  assert.equal(D.text(edit), "지정 안 됨");

  await toggle.click();
  assert.deepEqual(controls.at(-1), { op: "set_mini_popup_enabled", value: false });
  assert.equal(toggle.getAttribute("aria-checked"), "false");
  assert.equal(miniRow("mini-popup-shortcut"), null);
  assert.equal(miniRow("reset-mini-popup-shortcut"), null);
});

test("settings: appearance navigates to the extension shortcut controls in place", async (t) => {
  const { doc, win, chrome, page } = D.mountSettings({ hash: "#appearance/keyboard-shortcuts" });
  t.after(() => page.dispose());
  await flush();
  const row = doc.getElementById("settings-row-extension-shortcuts");
  assert.equal(D.text(doc.getElementById("settings-row-extension-shortcuts-label")), "확장 실행 단축키");
  const button = D.all(row, (node) => node.tagName === "BUTTON")[0];
  await button.fire("click", { isTrusted: true });
  assert.equal(win.location.hash, "#extensions");
  D.one(doc.app, "extensions-panel");
  assert.deepEqual(chrome.log.created, []);
});
