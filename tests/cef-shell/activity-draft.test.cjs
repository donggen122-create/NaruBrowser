"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const activity = require("../../cef-host/extension/activity-draft.js");
const pages = require("../../cef-host/extension/pages.js");
const { fakeApi, fakeChrome, fakeWin, makeDoc, one, sampleAi } = require("./fake-dom.cjs");

const origin = "chrome-extension://naru/";
const refresh = () => new Promise((resolve) => setImmediate(resolve));

function fixture() {
  const sourceTab = { id: 7, windowId: 1, incognito: false, url: origin + "context-activity.html" };
  const tabs = new Map([[sourceTab.id, sourceTab]]);
  const dialogs = [];
  const requests = [];
  const stores = [];
  const drafts = new Map();
  const dispatch = (context, message, sender) => {
    requests.push({ sender, message });
    return new Promise((resolve) => {
      let waiting = false;
      for (const dialog of dialogs) {
        if (dialog === context) continue;
        for (const listener of [...dialog.listeners]) {
          if (listener(message, sender, resolve) === true) waiting = true;
        }
      }
      if (!waiting) resolve(undefined);
    });
  };
  const context = (tab, overrides) => {
    const dialog = { listeners: new Set() };
    dialogs.push(dialog);
    return {
      id: "naru", getURL: (path) => origin + path,
      onMessage: {
        addListener: (listener) => dialog.listeners.add(listener),
        removeListener: (listener) => dialog.listeners.delete(listener),
      },
      sendMessage(message) {
        const sender = tab ? { id: "naru", frameId: 0, documentId: `doc-${tab.id}`, url: tab.url, tab, ...overrides }
          : { id: "naru", url: origin + "background.js" };
        return dispatch(dialog, message, sender);
      },
    };
  };
  const source = { runtime: context(sourceTab) };
  const removedListeners = [];
  const worker = {
    runtime: context(),
    tabs: {
      get: async (id) => tabs.get(id),
      create: async (props) => {
        const tab = { id: tabs.size + 8, incognito: false, ...props };
        tabs.set(tab.id, tab);
        return tab;
      },
      onRemoved: { addListener: (listener) => removedListeners.push(listener) },
    },
    windows: { get: async (id) => ({ id, incognito: false, type: id === 1 ? "normal" : "popup" }) },
  };
  const store = async ({ action, owner, version, text }, tab) => {
    stores.push({ action, owner, version, text, tab });
    const key = `${tab}:${owner}`;
    if (action === "stage" && !drafts.has(key)) drafts.set(key, { text, version });
    else if (action === "forget" && drafts.get(key)?.version === version) drafts.delete(key);
    else return { ok: false };
    return { ok: true };
  };
  activity.install(worker, store);
  return {
    source, sourceTab, tabs, drafts, requests, stores, context,
    destination: () => [...tabs.values()].at(-1),
    close(tab) {
      tabs.delete(tab.id);
      for (const listener of removedListeners) listener(tab.id);
    },
  };
}

function destinationWindow(tab) {
  const win = fakeWin();
  win.location = new URL(tab.url);
  win.crypto = globalThis.crypto;
  win.history = { replaceState: (_data, _title, path) => { win.location = new URL(path, origin); tab.url = win.location.href; } };
  return win;
}

test("full conversation stages a private, Unicode-safe editable draft into its new owner", async () => {
  const f = fixture();
  const prompt = "🐰".repeat(7996) + "\r\n끝";
  const transferred = activity.open(f.source, prompt);
  await refresh();
  const tab = f.destination();
  const win = destinationWindow(tab);
  const doc = makeDoc();
  const chrome = fakeChrome({ tabId: tab.id });
  const recipient = f.context(tab);
  const existing = { text: "기존 초안", version: "existing:1" };
  const ownStoreMessages = [];
  chrome.storage = { session: {} };
  chrome.runtime = {
    ...recipient,
    async sendMessage(message) {
      if (message.type !== "naru:conversation-drafts") return recipient.sendMessage(message);
      ownStoreMessages.push(message);
      if (message.action === "load") return { ok: true, drafts: [["c1", existing]] };
      return { ok: true };
    },
  };
  const start = sampleAi();
  const next = { ...start, workspace: { ...start.workspace, active_id: "fresh", project_id: null,
    conversations: [...start.workspace.conversations, { id: "fresh", title: "새 대화" }] }, messages: [] };
  const api = fakeApi((command) => {
    if (command.type === "ai_new_conversation") {
      queueMicrotask(() => api.push(next));
      return { ok: true, conversation_id: "fresh" };
    }
    return { ok: true };
  });

  pages.PAGES.conversation({ doc, win, chrome, api });
  api.push(start);
  assert.equal(one(doc.app, "composer").inert, true);
  assert.equal(await transferred, true);
  await refresh();
  const input = one(doc.app, "prompt");
  const normalized = prompt.replace("\r\n", "\n");
  assert.ok(input.value === normalized, "initial draft keeps every code point");
  assert.equal(doc.activeElement, input);
  assert.equal(one(doc.app, "composer").inert, false);
  assert.equal(win.location.hash, "");
  assert.deepEqual(api.commands, [{ type: "ai_status" }, { type: "ai_new_conversation", project_id: null, return_conversation_id: true }]);
  assert.deepEqual(ownStoreMessages.map(({ action }) => action), ["load"]);
  assert.ok(f.drafts.get(`${tab.id}:fresh`).text === normalized, "stored draft keeps every code point");
  assert.ok(f.requests.every(({ message }) => !("text" in message)));
  assert.doesNotMatch(tab.url, /끝|%F0/);
  api.push({ ...start, workspace: { ...start.workspace, conversations: next.workspace.conversations } });
  assert.equal(input.value, existing.text);
  api.push(next);
  assert.ok(input.value === normalized, "switching back restores every code point");
  input.value = "수정한 초안";
  await input.fire("input");
  assert.equal(ownStoreMessages.at(-1).text, "수정한 초안");
  assert.equal(api.commands.length, 2);
  await one(doc.app, "composer").fire("submit");
  await refresh();
  const sent = api.commands.at(-1);
  assert.equal(sent.type, "ai_send");
  assert.equal(sent.prompt, "수정한 초안");
  assert.equal(sent.expected_active_id, "fresh");
});

test("cannot claim in another tab, frame, or document and rolls back an unaccepted stage before retry", async () => {
  const f = fixture();
  const transferred = activity.open(f.source, "방문 요약");
  await refresh();
  const tab = f.destination();
  const win = destinationWindow(tab);
  const nonce = activity.request(win);
  const prepare = { type: "naru:activity-draft-prepare", nonce };
  const wrongTab = { ...tab, id: 50 };
  f.tabs.set(wrongTab.id, wrongTab);
  assert.deepEqual(await f.context(wrongTab).sendMessage(prepare), { ok: false });
  assert.equal(await f.context(tab, { frameId: 1 }).sendMessage(prepare), undefined);

  const recipient = { runtime: f.context(tab) };
  const received = await activity.receive(recipient, win, nonce, async () => "fresh", async () => false);
  assert.equal(received, false);
  assert.equal(await transferred, false);
  await refresh();
  assert.deepEqual(f.stores.map(({ action }) => action), ["stage", "forget"]);
  assert.equal(f.drafts.size, 0);

  const retry = activity.open(f.source, "방문 요약");
  await refresh();
  const second = f.destination();
  const secondWin = destinationWindow(second);
  const secondNonce = activity.request(secondWin);
  const secondRuntime = f.context(second);
  const replaced = f.context(second, { documentId: "different-document" });
  assert.equal(await activity.receive({ runtime: secondRuntime }, secondWin, secondNonce, async () => {
    assert.deepEqual(await replaced.sendMessage({ type: "naru:activity-draft-stage", nonce: secondNonce, owner: "wrong" }), { ok: false });
    return "second";
  }, (owner, draft) => owner === "second" && draft.text === "방문 요약"), true);
  assert.equal(await retry, true);
  assert.equal(f.drafts.size, 1);
});

test("empty, oversized, private, popup or closed sources transfer no text", async () => {
  const f = fixture();
  assert.equal(await activity.open(f.source, " \n "), false);
  assert.equal(await activity.open(f.source, "🐰".repeat(8001)), false);
  assert.equal(f.requests.length, 0);

  f.sourceTab.incognito = true;
  assert.equal(await activity.open(f.source, "요약"), false);
  f.sourceTab.incognito = false;
  f.sourceTab.windowId = 2;
  assert.equal(await activity.open(f.source, "요약"), false);
  assert.equal(f.tabs.size, 1);

  f.sourceTab.windowId = 1;
  const transfer = activity.open(f.source, "요약");
  await refresh();
  const tab = f.destination();
  const win = destinationWindow(tab);
  f.close(f.sourceTab);
  assert.equal(await transfer, false);
  assert.equal(await activity.receive({ runtime: f.context(tab) }, win, activity.request(win), () => assert.fail("closed source")), false);
  assert.deepEqual(f.stores, []);
});
