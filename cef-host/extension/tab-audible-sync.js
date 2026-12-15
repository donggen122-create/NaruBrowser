// Syncs real-time Chromium tab audio playback (`audible`) from chrome.tabs into
// naru-cef's FrameTab.audible snapshots via POST /v1/audible-sync.
// Strictly excludes incognito/private tabs and non-http(s) URLs, and suppresses duplicate posts.
(function (root) {
  "use strict";

  const MAX_AUDIBLE_URLS = 64;
  const MAX_URL_BYTES = 2048;

  /**
   * Collects deduplicated sorted `http(s)` URLs for currently audible non-incognito tabs.
   * @param {(Pick<chrome.tabs.Tab, "incognito" | "url"> & { audible?: boolean })[]} tabs
   * @returns {string[]}
   */
  function collectAudibleUrls(tabs) {
    if (!Array.isArray(tabs)) return [];
    /** @type {Set<string>} */
    const seen = new Set();
    for (const tab of tabs) {
      if (!tab || tab.incognito === true || tab.audible !== true) continue;
      const rawUrl = typeof tab.url === "string" ? tab.url.trim() : "";
      if (!rawUrl || rawUrl.length > MAX_URL_BYTES) continue;
      if (!/^https?:\/\//i.test(rawUrl)) continue;
      seen.add(rawUrl);
      if (seen.size >= MAX_AUDIBLE_URLS) break;
    }
    return Array.from(seen).sort();
  }

  /**
   * Creates the debounced tab audio sync controller.
   * @param {{
   *   chrome: any,
   *   api: (method: string, path: string, body?: any) => Promise<any>,
   *   debounceMs?: number,
   *   setTimeout?: typeof setTimeout,
   *   clearTimeout?: typeof clearTimeout,
   *   log?: (...args: any[]) => void,
   * }} opts
   */
  function createTabAudibleSync(opts) {
    const chrome = opts?.chrome;
    const api = opts?.api;
    const debounceMs = Number.isFinite(opts?.debounceMs) ? Math.max(0, Number(opts.debounceMs)) : 120;
    const setT = opts?.setTimeout || globalThis.setTimeout;
    const clearT = opts?.clearTimeout || globalThis.clearTimeout;
    const log = opts?.log || ((...args) => console.warn(...args));

    /** @type {any} */
    let timer = null;
    let lastSignature = "";
    /** @type {Set<number>} */
    const trackedAudibleTabIds = new Set();
    let installed = false;

    async function flush() {
      timer = null;
      if (!chrome?.tabs?.query || typeof api !== "function") {
        return { sent: false, urls: [] };
      }
      let tabs = [];
      try {
        tabs = await chrome.tabs.query({ audible: true });
      } catch (err) {
        log("naru audible query failed", err);
        return { sent: false, urls: [] };
      }
      trackedAudibleTabIds.clear();
      if (Array.isArray(tabs)) {
        for (const t of tabs) {
          if (t && Number.isInteger(t.id) && t.incognito !== true && t.audible === true) {
            trackedAudibleTabIds.add(t.id);
          }
        }
      }
      const urls = collectAudibleUrls(tabs);
      const sig = urls.join("\n");
      if (sig === lastSignature) {
        return { sent: false, urls };
      }
      lastSignature = sig;
      try {
        await api("POST", "/v1/audible-sync", { urls });
        return { sent: true, urls };
      } catch (err) {
        lastSignature = "";
        log("naru audible sync failed", err);
        return { sent: false, urls };
      }
    }

    function schedule() {
      if (timer !== null && typeof clearT === "function") {
        clearT(timer);
        timer = null;
      }
      if (debounceMs === 0 || typeof setT !== "function") {
        return flush();
      }
      return new Promise((resolve) => {
        timer = setT(() => {
          void flush().then(resolve);
        }, debounceMs);
      });
    }

    function install() {
      if (installed || !chrome?.tabs) return;
      installed = true;
      chrome.tabs.onUpdated?.addListener?.((tabId, change, tab) => {
        if (!change || typeof change.audible !== "boolean") return;
        if (tab && tab.incognito === true) return;
        if (change.audible === true && Number.isInteger(tabId)) {
          trackedAudibleTabIds.add(tabId);
        }
        void schedule();
      });
      chrome.tabs.onRemoved?.addListener?.((tabId) => {
        if (trackedAudibleTabIds.has(tabId)) {
          trackedAudibleTabIds.delete(tabId);
          void schedule();
        }
      });
      void flush();
    }

    return {
      collectAudibleUrls,
      flush,
      schedule,
      install,
    };
  }

  const exported = Object.freeze({ collectAudibleUrls, createTabAudibleSync });
  (/** @type {any} */ (root)).NaruTabAudibleSync = exported;
  if (typeof module === "object" && module && module.exports) {
    module.exports = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
