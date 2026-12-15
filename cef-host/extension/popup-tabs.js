// Puts popups that asked for a tab back next to their opener.
//
// CEF opens every popup of a page as a new window, also for `target=_blank`
// links, `window.open(url)` without window features and Ctrl+click, which
// Chrome opens as tabs. The host remembers how each popup was requested
// (cef-host/src/popups.rs); this module asks it when a new tab appears through
// webNavigation.onCreatedNavigationTarget and moves a tab request into the
// opener's window right after the opener. chrome.tabs.move keeps the page and
// its window.opener. Real popups (window features) and new-window requests
// (Shift+click) stay windows.
// A tab request of a tab the agent is working in comes as "agent_tab": it is
// moved the same way, and the tab the user had in front stays in front and no
// window is brought forward (docs/CEF_R3_REPL.md 5).
// Works as a classic script (importScripts) and as a CommonJS module (tests).
(function (root) {
  "use strict";

  const TAB_INTENTS = new Set(["foreground_tab", "background_tab", "agent_tab"]);

  function createPopupTabs({ chrome, api, log = (...args) => console.warn(...args) }) {
    async function intentOf(url) {
      try {
        const reply = await api("POST", "/v1/popup-intent", { url });
        const value = reply && reply.json && reply.json.disposition;
        return typeof value === "string" ? value : "unknown";
      } catch {
        return "unknown";
      }
    }

    // Returns what was done, for tests and the console.
    async function onTarget(details) {
      const { sourceTabId, tabId, url } = details || {};
      if (!Number.isInteger(sourceTabId) || !Number.isInteger(tabId) || typeof url !== "string") {
        return { moved: false, reason: "details" };
      }
      const intent = await intentOf(url);
      if (!TAB_INTENTS.has(intent)) return { moved: false, reason: "intent", intent };
      const [source, tab] = await Promise.all([chrome.tabs.get(sourceTabId), chrome.tabs.get(tabId)]);
      if (!source || !tab || source.windowId === tab.windowId) return { moved: false, reason: "same-window", intent };
      if (source.incognito !== tab.incognito) return { moved: false, reason: "profile", intent };
      const [sourceWindow, newWindow] = await Promise.all([
        chrome.windows.get(source.windowId, { populate: true }),
        chrome.windows.get(tab.windowId, { populate: true }),
      ]);
      // Only the window CEF made for this one popup; never take a tab out of
      // a window the user arranged.
      if (sourceWindow.type !== "normal" || newWindow.type !== "normal" || (newWindow.tabs || []).length !== 1) {
        return { moved: false, reason: "window", intent };
      }
      // What the user had in front in the opener's window, before the move.
      const front = (sourceWindow.tabs || []).find((item) => item.active);
      await chrome.tabs.move(tabId, { windowId: source.windowId, index: source.index + 1 });
      if (intent === "agent_tab") {
        if (front && Number.isInteger(front.id)) await chrome.tabs.update(front.id, { active: true });
      } else if (intent === "foreground_tab") {
        await chrome.tabs.update(tabId, { active: true });
        await chrome.windows.update(source.windowId, { focused: true });
      } else {
        await chrome.tabs.update(sourceTabId, { active: true });
      }
      return { moved: true, intent };
    }

    function install() {
      chrome.webNavigation.onCreatedNavigationTarget.addListener((details) => {
        onTarget(details).catch((error) => log("naru popup tab failed", error));
      });
    }

    return { onTarget, install };
  }

  const NaruPopupTabs = { createPopupTabs };
  (/** @type {any} */ (root)).NaruPopupTabs = NaruPopupTabs;
  if (typeof module === "object" && module.exports) module.exports = NaruPopupTabs;
})(typeof globalThis !== "undefined" ? globalThis : this);
