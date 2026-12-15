// "Previous tab" selection shared by the sidebar button (sidebar-tabs.js) and the service worker's
// "switch-to-previous-tab" command (background.js). Pure: no DOM and no browser calls, so it loads both as a
// classic script/importScripts and as a CommonJS module.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  // Most recently used other tab: highest Chromium lastAccessed among ordinary, non-active tabs of one window.
  // Ties resolve by lower index, then lower id. Without any native lastAccessed nothing is invented.
  function pickRecent(list, currentTabId, skip) {
    const others = (Array.isArray(list) ? list : []).filter((tab) => Number.isInteger(tab?.id) && tab.id >= 0
      && tab.active !== true && tab.id !== currentTabId && tab.incognito !== true && !(skip && skip.has(tab.id)));
    if (!others.length) return { tab: null, reason: "none" };
    const dated = others.filter((tab) => typeof tab.lastAccessed === "number" && Number.isFinite(tab.lastAccessed) && tab.lastAccessed > 0);
    if (!dated.length) return { tab: null, reason: "unavailable" };
    dated.sort((a, b) => b.lastAccessed - a.lastAccessed || (a.index ?? 0) - (b.index ?? 0) || a.id - b.id);
    return { tab: dated[0], reason: "" };
  }
  // Only an ordinary, non-private browser window takes part.
  const isNormalWindow = (win) => win?.type === "normal" && win.incognito !== true;

  const api = { pickRecent, isNormalWindow };
  r.NaruRecentTab = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
