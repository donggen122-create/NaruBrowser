"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const D = require("./fake-dom.cjs");
const { ROWS } = require("../../cef-host/extension/settings-catalog.js");
const R = require("../../cef-host/extension/recent-tab.js");
const S = require("../../cef-host/extension/sidebar-tabs.js");

const EXT = path.join(__dirname, "../../cef-host/extension");
const flush = () => new Promise((resolve) => setImmediate(resolve));

function loadBackground(over = {}) {
  const calls = { updated: [], created: [], windowUpdates: [], stored: 0 };
  let onCommand;
  const listener = () => ({ addListener() {} });
  const chrome = {
    runtime: { sendMessage: async () => {}, getURL: (p) => p, onInstalled: listener(), onStartup: listener(), onMessage: listener() },
    commands: { onCommand: { addListener: (fn) => { onCommand = fn; } } },
    windows: {
      get: async (id) => over.windows?.[id] ?? { id, type: "normal", incognito: false },
      getLastFocused: async () => ({ id: 1 }),
      update: async (...a) => { calls.windowUpdates.push(a); },
    },
    tabs: {
      query: async ({ windowId }) => (over.tabs ?? []).filter((t) => t.windowId === windowId).map((t) => ({ ...t })),
      create: async (p) => { calls.created.push(p); },
      update: async (id, p) => { calls.updated.push(JSON.parse(JSON.stringify([id, p]))); },
      onCreated: listener(), onUpdated: listener(),
    },
    webNavigation: { onCreatedNavigationTarget: listener() },
    sidePanel: { setPanelBehavior: async () => {} },
    storage: { local: { get: async () => ({}), set: async () => { calls.stored += 1; } } },
    tabGroups: {},
  };
  const noop = () => ({ install() {}, start() {}, onState() {}, run: async () => {} });
  const ctx = vm.createContext({
    chrome, naruApi: async () => ({ status: 200 }), console, setTimeout, navigator: {},
    importScripts(...names) {
      for (const name of names) {
        if (["recent-tab.js", "auto-sync-worker.js", "context-activity-worker.js", "activity-draft.js"].includes(name)) {
          vm.runInContext(fs.readFileSync(path.join(EXT, name), "utf8"), ctx, { filename: name });
        }
      }
    },
    NaruPopupTabs: { createPopupTabs: noop }, NaruHistoryBridge: { createHistoryBridge: noop },
    NaruAttention: { createAttention: noop }, NaruImport: { createImporter: noop },
    NaruPrivacyFilter: { create: noop },
  });
  vm.runInContext(fs.readFileSync(path.join(EXT, "background.js"), "utf8"), ctx);
  return { fire: (command, tab) => onCommand(command, tab), calls };
}

const TABS = [
  { id: 1, windowId: 2, index: 0, active: true, lastAccessed: 900 },
  { id: 2, windowId: 2, index: 1, lastAccessed: 100 },
  { id: 3, windowId: 2, index: 2, lastAccessed: 300 },
  { id: 9, windowId: 5, index: 0, lastAccessed: 999 },
];

test("manifest: switch-to-previous-tab has a Korean description and no default key; other commands stay", () => {
  const m = JSON.parse(fs.readFileSync(path.join(EXT, "manifest.json"), "utf8"));
  assert.deepEqual(m.commands["switch-to-previous-tab"], { description: "직전 탭으로 전환" });
  assert.deepEqual(m.commands._execute_action, { suggested_key: { default: "Alt+Shift+Y" } });
  assert.equal(m.commands["open-local-search"].suggested_key.windows, "Alt+Shift+F");
});

test("previous-tab: the sidebar and the worker share one pickRecent", () => {
  assert.equal(S.pickRecent, R.pickRecent);
  assert.equal(R.isNormalWindow({ type: "normal" }), true);
  assert.equal(R.isNormalWindow({ type: "normal", incognito: true }), false);
  assert.equal(R.isNormalWindow({ type: "popup" }), false);
  assert.equal(R.isNormalWindow(undefined), false);
});

test("previous-tab command: the real listener activates the newest other tab of the originating window only", async () => {
  const b = loadBackground({ tabs: TABS });
  b.fire("switch-to-previous-tab", { id: 1, windowId: 2 });
  await flush();
  assert.deepEqual(b.calls.updated, [[3, { active: true }]]); // not tab 9 of window 5
  assert.deepEqual(b.calls.windowUpdates, []);
  assert.equal(b.calls.stored, 0);
});

test("previous-tab command: private/odd windows, private or missing origin, and absent timestamps do nothing", async () => {
  const b = loadBackground({
    tabs: [...TABS, { id: 20, windowId: 8, index: 0, active: true, lastAccessed: 1 }, { id: 21, windowId: 8, index: 1, lastAccessed: 2 },
      { id: 30, windowId: 9, index: 0, active: true }, { id: 31, windowId: 9, index: 1 }],
    windows: { 8: { id: 8, type: "normal", incognito: true }, 7: { id: 7, type: "popup" } },
  });
  b.fire("switch-to-previous-tab", { id: 20, windowId: 8 });
  b.fire("switch-to-previous-tab", { id: 1, windowId: 2, incognito: true });
  b.fire("switch-to-previous-tab", { id: 1, windowId: 7 });
  b.fire("switch-to-previous-tab", { id: 99, windowId: 2 });
  b.fire("switch-to-previous-tab", { id: 2, windowId: 2 }); // origin no longer active
  b.fire("switch-to-previous-tab", undefined);
  b.fire("switch-to-previous-tab", { id: 30, windowId: 9 });
  await flush();
  assert.deepEqual(b.calls.updated, []);
  assert.deepEqual(b.calls.windowUpdates, []);
});

test("previous-tab settings: records and restores the window shortcut and preserves it on conflict", async (t) => {
  const command = "switch_previous_tab";
  const savedChord = { ctrl: true, alt: false, shift: true, code: "KeyK" };
  const closeChord = { ctrl: true, alt: false, shift: false, code: "KeyW" };
  const conflictMessage = "단축키가 이미 지정되어 있습니다.";
  const shortcuts = ROWS.filter(({ shortcutCommand, sectionId }) => shortcutCommand && sectionId === "keyboard-shortcuts")
    .map(({ shortcutCommand }) => ({
      command: shortcutCommand,
      chord: shortcutCommand === "close_tab" ? closeChord : null,
      default_chord: shortcutCommand === "close_tab" ? closeChord : null,
    }));
  const previousTab = shortcuts.find((item) => item.command === command);
  const calls = [];
  const api = Object.assign(async (method, endpoint, body) => {
    if (endpoint !== "/v1/shortcuts") return { status: 404, json: { ok: false } };
    calls.push({ method, body });
    if (method === "POST") {
      switch (body.action) {
        case "recording":
          return { status: 200, json: { ok: true, recording: body.active } };
        case "set":
          assert.equal(body.command, command);
          if (body.chord.code === closeChord.code) return { status: 409, json: { ok: false, error: conflictMessage } };
          previousTab.chord = body.chord;
          break;
        case "reset_all":
          for (const item of shortcuts) item.chord = item.default_chord;
          break;
        default:
          assert.fail(`Unexpected shortcut action: ${body.action}`);
      }
    }
    return { status: 200, json: { ok: true, shortcuts: structuredClone(shortcuts) } };
  }, D.fakeApi());
  const { doc, root, page } = D.mountSettings({ hash: "#appearance/keyboard-shortcuts", api });
  t.after(() => page.dispose());
  await flush();

  const row = doc.getElementById("settings-row-shortcut-switch-previous-tab");
  assert.ok(row);
  assert.equal(row.getAttribute("data-command"), command);
  assert.equal(D.text(doc.getElementById("settings-row-shortcut-switch-previous-tab-label")), "직전 탭");
  const edit = D.one(row, "shortcut-edit");
  assert.deepEqual(calls, [{ method: "GET", body: undefined }]);
  assert.equal(edit.disabled, false);
  assert.equal(D.text(edit), "지정 안 됨");

  async function record(chord, key) {
    await edit.click();
    assert.equal(edit.getAttribute("aria-pressed"), "true");
    const event = await edit.fire("keydown", {
      key, code: chord.code, ctrlKey: chord.ctrl, shiftKey: chord.shift, altKey: chord.alt,
      stopPropagation() {},
    });
    assert.equal(event.prevented, true);
    assert.equal(edit.getAttribute("aria-pressed"), "false");
    assert.deepEqual(calls.slice(-3), [
      { method: "POST", body: { action: "recording", active: true } },
      { method: "POST", body: { action: "set", command, chord } },
      { method: "POST", body: { action: "recording", active: false } },
    ]);
  }

  await record(savedChord, "K");
  assert.deepEqual(previousTab.chord, savedChord);
  assert.equal(D.text(edit), "Ctrl + Shift + K");

  await record(closeChord, "w");
  assert.ok(D.text(row).includes(conflictMessage));
  assert.deepEqual(previousTab.chord, savedChord);
  assert.equal(D.text(edit), "Ctrl + Shift + K");

  await D.one(root, "shortcuts-reset-all").click();
  assert.deepEqual(calls.at(-1), { method: "POST", body: { action: "reset_all" } });
  assert.equal(previousTab.chord, null);
  assert.equal(D.text(edit), "지정 안 됨");
});
