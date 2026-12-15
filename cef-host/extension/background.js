importScripts("naru-api.js", "import.js", "popup-tabs.js", "history-bridge.js", "attention.js", "privacy-filter-worker.js", "recent-tab.js", "tab-audible-sync.js");
importScripts("cloud-sync.js", "saved-tab-groups.js", "group-sync.js", "bookmark-follow-store.js", "group-follow-store.js", "sync-merkle.js", "sync-changes.js", "auto-sync-worker.js");
importScripts("context-activity-worker.js", "activity-draft.js");
NaruPrivacyFilter.create(chrome).install();

// Tab requests that CEF opened as windows go back next to their opener.
// Registered synchronously so a wake-up by the event still finds the listener.
NaruPopupTabs.createPopupTabs({ chrome, api: naruApi }).install();

// Searches of the browsing history a run waits for (docs/CEF_R12_TOOLS.md 3): answered from every state the
// attention below gets, so the 30 s alarm wake-up covers a run nobody watches.
const historyBridge = NaruHistoryBridge.createHistoryBridge({ chrome, api: naruApi });

// Badge and notifications for pending approvals / finished runs (listeners now, polling after /v1/ready).
const attention = NaruAttention.createAttention({ chrome, api: naruApi, tap: historyBridge.onState });
attention.install();

// Tabs the agent opens (docs/CEF_R3_REPL.md 5) start at a marker address the host gives them
// (cef-host/src/rt_engine.rs). Such a tab goes into the tab group of the agent, and the host is
// told how that went. Registered synchronously: the new tab itself wakes the service worker.
const AGENT_TAB_MARKER = "about:blank#naru-agent-";
const AGENT_GROUP_TITLE = "에이전트 탭";
const agentTabsGrouped = new Set();

async function groupAgentTab(tab, marker) {
  if (agentTabsGrouped.has(marker)) return;
  agentTabsGrouped.add(marker);
  const report = { marker, ok: true };
  try {
    const [group] = await chrome.tabGroups.query({ title: AGENT_GROUP_TITLE, windowId: tab.windowId });
    if (group) {
      await chrome.tabs.group({ tabIds: [tab.id], groupId: group.id });
    } else {
      const groupId = await chrome.tabs.group({ tabIds: [tab.id] });
      await chrome.tabGroups.update(groupId, { title: AGENT_GROUP_TITLE, color: "blue" });
    }
  } catch (error) {
    report.ok = false;
    report.error = String(error && error.message ? error.message : error);
  }
  naruApi("POST", "/v1/agent-tab-group", report).catch((error) => console.warn("naru agent tab group failed", error));
}

chrome.tabs.onCreated.addListener((tab) => {
  const url = tab.pendingUrl || tab.url || "";
  if (url.startsWith(AGENT_TAB_MARKER)) groupAgentTab(tab, url);
});
chrome.tabs.onUpdated.addListener((_tabId, change, tab) => {
  if (typeof change.url === "string" && change.url.startsWith(AGENT_TAB_MARKER)) groupAgentTab(tab, change.url);
});
// A tab opened from a tab of that group joins it, once popup-tabs.js has put it next to its opener.
chrome.webNavigation.onCreatedNavigationTarget.addListener((details) => {
  setTimeout(async () => {
    try {
      const source = await chrome.tabs.get(details.sourceTabId);
      if (source.groupId == null || source.groupId < 0) return;
      const group = await chrome.tabGroups.get(source.groupId);
      const tab = await chrome.tabs.get(details.tabId);
      if (tab.id != null && group.title === AGENT_GROUP_TITLE && tab.windowId === source.windowId && tab.groupId !== source.groupId) {
        await chrome.tabs.group({ tabIds: [tab.id], groupId: source.groupId });
      }
    } catch { /* the opener or the new tab is gone */ }
  }, 1500);
});

// Runs every time the service worker starts (install, browser start, wake-up).
// The host opens the first window only after the first call from this extension.
const readyDone = naruApi("POST", "/v1/ready", {}).catch((error) => console.warn("naru ready failed", error));

NaruAutoSync.install({chrome, api:naruApi, locks:navigator.locks, ready:readyDone});
NaruContextActivity.install({ chrome, api: naruApi, ready: readyDone });
readyDone.then(() => attention.start()).catch((error) => console.warn("naru attention failed", error));
readyDone
  .then(() => {
    if (typeof globalThis.NaruTabAudibleSync?.createTabAudibleSync === "function") {
      globalThis.NaruTabAudibleSync.createTabAudibleSync({ chrome, api: naruApi }).install();
    }
  })
  .catch((error) => console.warn("naru audible sync init failed", error));

// 0.8 import: only after /v1/ready; does nothing unless the host hands out a staged job.
readyDone
  .then(() => NaruImport.createImporter({ chrome, api: naruApi }).run())
  .catch((error) => console.warn("naru import failed", error));

// Shortcut "open-local-search": opens the local search of the new tab (local-search.js) in the window of the
// command. Registered synchronously, so the key press that wakes the service worker is not lost.
const LOCAL_SEARCH_COMMAND = "open-local-search";
const LOCAL_SEARCH_PAGE = "newtab.html#local-search";
const LOCAL_SEARCH_MESSAGE = "naru:local-search-open";
const localSearchRuns = new Map(); // windowId -> running promise: repeated presses share it

async function runLocalSearch(windowId) {
  const win = await chrome.windows.get(windowId);
  if (!win || win.incognito || win.type !== "normal") return;
  const url = chrome.runtime.getURL(LOCAL_SEARCH_PAGE);
  const own = (await chrome.tabs.query({ windowId })).find((tab) => !tab.incognito && (tab.pendingUrl || tab.url) === url);
  if (!own) {
    await chrome.tabs.create({ windowId, url, active: true });
    return; // the fragment opens the panel when the page has loaded
  }
  if (own.id != null) {
    await chrome.tabs.update(own.id, { active: true });
    // A page that is still loading opens the panel by itself; one that closed it is asked again.
    await chrome.runtime.sendMessage({ type: LOCAL_SEARCH_MESSAGE, tabId: own.id }).catch(() => {});
  }
}

async function searchFromCommand(tab) {
  if (tab?.incognito) return;
  const windowId = Number.isInteger(tab?.windowId) ? tab.windowId
    : (await chrome.windows.getLastFocused({ windowTypes: ["normal"] })).id;
  if (!Number.isInteger(windowId) || windowId < 0) return;
  if (localSearchRuns.has(windowId)) return localSearchRuns.get(windowId);
  const run = runLocalSearch(windowId).finally(() => localSearchRuns.delete(windowId));
  localSearchRuns.set(windowId, run);
  return run;
}

// Shortcut "switch-to-previous-tab": the same pick as the sidebar's "직전 탭으로 전환" (recent-tab.js), made inside the
// window the key press came from. No default key (the user assigns one in chrome://extensions/shortcuts); nothing is
// recorded, and no other window is activated: only tabs.update on a tab of that same window.
const PREVIOUS_TAB_COMMAND = "switch-to-previous-tab";

async function switchToPreviousTab(origin) {
  if (!Number.isInteger(origin?.id) || !Number.isInteger(origin.windowId) || origin.incognito === true) return;
  const windowId = origin.windowId;
  const win = await chrome.windows.get(windowId);
  if (!NaruRecentTab.isNormalWindow(win)) return;
  const fresh = (await chrome.tabs.query({ windowId })).filter((tab) => tab.windowId === windowId);
  if (!fresh.some((tab) => tab.id === origin.id && tab.active === true && tab.incognito !== true)) return; // the user moved or switched tabs
  const pick = NaruRecentTab.pickRecent(fresh, origin.id);
  if (pick.tab) await chrome.tabs.update(pick.tab.id, { active: true });
}

// The command and extension buttons share the native popup with the CEF and Windows shortcuts.
const MINI_CHAT_COMMAND = "open-mini-chat";
const MINI_CHAT_PAGE = "minichat.html";
const MINI_CHAT_OPEN_MESSAGE = "naru:mini-chat-open";
const MINI_CHAT_FULL_MESSAGE = "naru:mini-chat-open-full";
let miniChatRun = null; // running promise: repeated calls share it

const isNormalOpenWindow = (win) => !!win && win.type === "normal" && win.incognito !== true;

// The requester is checked first, before any shared run or existing popup is used. A requester that names its
// window (a tab) must be in an ordinary, non-private window that is still open: a closed one never falls back to
// another window. Only a requester without a window (a command without a tab) uses the last focused ordinary window.
async function miniChatRequester(origin) {
  if (origin?.incognito === true) return false;
  if (origin?.windowId !== undefined && origin?.windowId !== null) {
    if (!Number.isInteger(origin.windowId)) return false;
    return isNormalOpenWindow(await chrome.windows.get(origin.windowId).catch(() => null));
  }
  return isNormalOpenWindow(await chrome.windows.getLastFocused({ windowTypes: ["normal"] }).catch(() => null));
}

async function miniChatFromCommand(origin) {
  if (!(await miniChatRequester(origin))) return false;
  if (!miniChatRun) {
    miniChatRun = naruApi("POST", "/v1/mini-popup-open", {})
      .then((reply) => reply.status === 200 && reply.json?.ok === true)
      .finally(() => { miniChatRun = null; });
  }
  return miniChatRun;
}

// The conversation page of an ordinary window: the popup's way to "전체 대화". Never creates a tab in the popup itself.
// With a nonce (opaque, made by the popup) the page address carries only that nonce as its fragment; the text itself
// never leaves the popup except through the page's own claim message (pages.js). Returns the id of the opened tab.
const MINI_DRAFT_NONCE = /^[A-Za-z0-9_-]{22,64}$/;

async function openFullFromMiniChat(nonce) {
  const page = "conversation.html" + (nonce ? `#naru-draft=${nonce}` : "");
  const url = chrome.runtime.getURL(page);
  const win = await chrome.windows.getLastFocused({ windowTypes: ["normal"] }).catch(() => null);
  let tabId;
  try {
    if (win && isNormalOpenWindow(win) && win.id != null) {
      const tab = await chrome.tabs.create({ windowId: win.id, url, active: true });
      tabId = tab?.id;
      await chrome.windows.update(win.id, { focused: true });
    } else {
      const created = await chrome.windows.create({ url, type: "normal", focused: true, incognito: false });
      tabId = created?.tabs?.[0]?.id;
    }
  } catch (chromeErr) {
    const reply = await naruApi("POST", "/v1/frame", { action: "open_naru_page", page }).catch(() => null);
    if (reply && (reply.status === 200 || reply.json?.ok === true)) {
      return { ok: true };
    }
    throw chromeErr;
  }
  if (!nonce) return { ok: true };
  return Number.isInteger(tabId) ? { ok: true, tabId } : { ok: false };
}

// Messages count only from a page of this extension (never a content script or another extension) outside private windows.
function ownPageSender(sender, exactPage) {
  const base = chrome.runtime.getURL("");
  if (!sender || sender.id !== chrome.runtime.id || typeof sender.url !== "string" || !sender.url.startsWith(base)) return false;
  if (sender.tab?.incognito === true) return false;
  if (exactPage) return sender.url.split(/[?#]/)[0] === chrome.runtime.getURL(exactPage);
  return true;
}

// Unsent text belongs to the browser tab, for the lifetime of this browser session.
const CONVERSATION_DRAFTS = "naru:conversation-drafts";
const draftOperations = new Map();
const draftStorageKey = (tabId) => CONVERSATION_DRAFTS + ":" + tabId;
const draftOwner = (value) => value === null || (typeof value === "string" && value.length > 0 && value.length <= 128);
const draftText = (value) => typeof value === "string" &&
  (value.length <= 256000 || (value.length <= 512000 && Array.from(value).length <= 256000));
const draftVersion = (value) => typeof value === "string" && /^[a-z0-9:-]{1,80}$/.test(value);

function orderDraftOperation(tabId, action) {
  const operation = (draftOperations.get(tabId) || Promise.resolve()).then(action, action);
  draftOperations.set(tabId, operation);
  const forget = () => { if (draftOperations.get(tabId) === operation) draftOperations.delete(tabId); };
  operation.then(forget, forget);
  return operation;
}

function conversationDrafts(message, tabId) {
  return orderDraftOperation(tabId, async () => {
    const area = chrome.storage.session;
    if (!area) return { ok: false };
    const tab = await chrome.tabs.get(tabId);
    if (!tab || tab.incognito || !isNormalOpenWindow(await chrome.windows.get(tab.windowId))) return { ok: false };
    const key = draftStorageKey(tabId);
    let entries;
    try { entries = (await area.get(key))[key]; }
    catch { return { ok: false, storageFailed: true }; }
    const drafts = new Map(Array.isArray(entries) ? entries : []);
    const { action, owner, text, version, token, destination } = message;
    if (action === "load") {
      return { ok: true, drafts: [...drafts].filter(([id, value]) => draftOwner(id) && value?.text && draftText(value.text) && draftVersion(value.version)) };
    }
    if (!draftOwner(owner)) return { ok: false };
    const current = drafts.get(owner);
    if (action === "edit" && draftText(text) && (!text || draftVersion(version))) {
      if ((text && current?.version === version) || (!text && !current)) return { ok: true };
      if (text) drafts.set(owner, { text, version });
      else drafts.delete(owner);
    } else if (action === "stage" && owner !== null && draftText(text) && text && draftVersion(version)) {
      if (drafts.has(owner)) return { ok: false };
      drafts.set(owner, { text, version });
    } else if (action === "begin" && draftVersion(version) && MINI_DRAFT_NONCE.test(token || "")) {
      if (!current?.text || current.version !== version) return { ok: false };
      drafts.set(owner, { pending: token, version });
    } else if ((action === "accepted" || action === "failed") && current?.pending === token && typeof token === "string") {
      if (action === "failed" && draftText(text) && text) drafts.set(owner, { text, version: current.version });
      else drafts.delete(owner);
    } else if (action === "forget" && draftVersion(version) && current?.version === version) {
      drafts.delete(owner);
    } else if (action === "move" && typeof destination === "string" && draftOwner(destination) && owner !== destination && draftVersion(version)) {
      if (!current?.text || current.version !== version || drafts.has(destination)) return { ok: false };
      drafts.delete(owner);
      drafts.set(destination, current);
    } else return { ok: false };
    const save = () => drafts.size ? area.set({ [key]: [...drafts] }) : area.remove(key);
    try { await save(); }
    catch {
      // A rejected edit must not leave an older version ready to reappear after navigation.
      if (action === "edit" && current) {
        drafts.delete(owner);
        try { await save(); } catch { /* the session storage is unavailable */ }
      }
      return { ok: false, storageFailed: true };
    }
    return { ok: true };
  });
}

chrome.tabs.onRemoved?.addListener((tabId) => {
  orderDraftOperation(tabId, () => chrome.storage.session?.remove(draftStorageKey(tabId))).catch(() => {});
});

NaruActivityDraft.install(chrome, conversationDrafts);

chrome.commands.onCommand.addListener((command, tab) => {
  if (command === LOCAL_SEARCH_COMMAND) searchFromCommand(tab).catch((error) => console.warn("naru local search failed", error));
  else if (command === PREVIOUS_TAB_COMMAND) switchToPreviousTab(tab).catch((error) => console.warn("naru previous tab failed", error));
  else if (command === MINI_CHAT_COMMAND) miniChatFromCommand(tab).catch((error) => console.warn("naru mini chat failed", error));
});

// Clicking the toolbar button opens the side panel.
chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch((error) => {
  console.warn("setPanelBehavior failed", error);
});

async function recordStart(reason) {
  const record = await chrome.storage.local.get("starts");
  const starts = /** @type {any[]} */ (Array.isArray(record.starts) ? record.starts : []);
  let ping;
  try {
    ping = await naruApi("GET", "/v1/ping");
  } catch (error) {
    ping = { status: 0, text: String(error) };
  }
  starts.push({ reason, at: Date.now(), pingStatus: ping.status });
  await chrome.storage.local.set({ starts: starts.slice(-20), lastPing: ping });
}

chrome.runtime.onInstalled.addListener((details) => recordStart(`installed:${details.reason}`));
chrome.runtime.onStartup.addListener(() => recordStart("startup"));

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (message?.type === CONVERSATION_DRAFTS) {
    const tabId = sender?.tab?.id;
    const page = message.action === "stage" ? "newtab.html" : "conversation.html";
    if (!ownPageSender(sender, page) || !Number.isInteger(tabId) || tabId < 0 || (sender.frameId ?? 0) !== 0) return false;
    conversationDrafts(message, tabId).then(sendResponse, () => sendResponse({ ok: false }));
    return true;
  }
  if (message?.type === "naru:ping") {
    naruApi("GET", "/v1/ping").then(sendResponse, (error) => sendResponse({ status: 0, text: String(error) }));
    return true;
  }
  if (message?.type === MINI_CHAT_OPEN_MESSAGE) {
    if (!ownPageSender(sender)) return false;
    miniChatFromCommand(sender.tab).then((ok) => sendResponse({ ok }), () => sendResponse({ ok: false }));
    return true;
  }
  if (message?.type === MINI_CHAT_FULL_MESSAGE) {
    if (!ownPageSender(sender, MINI_CHAT_PAGE)) return false;
    const nonce = message.nonce;
    if (nonce !== undefined && !(typeof nonce === "string" && MINI_DRAFT_NONCE.test(nonce))) return false;
    openFullFromMiniChat(nonce).then(sendResponse, () => sendResponse({ ok: false }));
    return true;
  }
  return false;
});
