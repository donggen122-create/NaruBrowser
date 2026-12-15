// Address suggestions of the main new-tab input: bookmarks and browsing history of this profile, as the user types.
// Strictly local: the typed text goes only to chrome.bookmarks.search / chrome.history.search, never to the web, a
// search engine, the AI or the server, and is never stored. Only plain search words (or a bare host name) are looked up:
// empty text, URLs, paths, anything with a query/fragment/credential shape or a long opaque token is not. Search mode
// only, never in a private tab. Exports mount(); see pages.js newtab() for the integration.
(function (root) {
  "use strict";

  const PREF_KEY = "naru.newtab.suggestions"; // false = the visitor turned the suggestions off; anything else = on
  const DELAY = 150;                           // ms between the last edit and the lookup
  const MAX_QUERY = 80;
  const MAX_RESULTS = 6;
  const MAX_BOOKMARKS = 4;
  const HISTORY_FETCH = 24;                    // asked for extra: non-web and credential entries are dropped afterwards
  const MAX_URL = 2048;
  const SOURCE_LABEL = { bookmarks: "북마크", history: "방문 기록" };

  const SELECTORS = {
    input: '[data-role="start-input"]', list: '[data-role="start-suggest-list"]', option: '[data-role="start-suggest-option"]',
    status: '[data-role="start-suggest-status"]', toggle: '[data-role="start-suggest-toggle"]',
  };

  // The text that may be looked up, or "". Strict on purpose: a path, a URL, a query string, a user@host, a percent
  // escape, a control character or a long opaque token (a possible secret) is not looked up at all.
  function eligibleQuery(raw) {
    const text = typeof raw === "string" ? raw.trim() : "";
    if (!text || text.length > MAX_QUERY) return "";
    if (/[\\/?#@=&:%]|[\u0000-\u001f\u007f]/.test(text)) return "";
    if (/[A-Za-z0-9_-]{20,}/.test(text)) return "";
    return text;
  }

  // The normalized address of a result that may be offered, or "": http(s) with a host and without credentials.
  function eligibleUrl(raw) {
    if (typeof raw !== "string" || !raw || raw.length > MAX_URL) return "";
    try {
      const url = new URL(raw);
      if ((url.protocol !== "http:" && url.protocol !== "https:") || !url.hostname || url.username || url.password) return "";
      return url.href;
    } catch { return ""; }
  }
  // What is shown of an address: host and path only. The query and the fragment can carry secrets and are not drawn.
  function displayUrl(href) {
    try {
      const url = new URL(href);
      const path = url.pathname === "/" ? "" : url.pathname;
      return (url.host + path).slice(0, 90);
    } catch { return ""; }
  }
  const readable = (value, max) => String(value || "").replace(/[\u0000-\u001f\u007f\s]+/g, " ").trim().slice(0, max);
  const foldTitle = (value) => value.normalize("NFKD").toLowerCase().replace(/\p{M}/gu, "");

  function entry(source, id, title, href) {
    return { source, id: String(id || href), url: href, title: readable(title, 90) || (() => { try { return new URL(href).host; } catch { return href; } })() };
  }
  async function readBookmarks(chrome, text) {
    if (typeof chrome?.bookmarks?.search !== "function") return [];
    const nodes = await chrome.bookmarks.search(text);
    const out = [];
    for (const node of Array.isArray(nodes) ? nodes : []) {
      const href = node ? eligibleUrl(node.url) : "";
      if (href) out.push(entry("bookmarks", node.id, node.title, href));
    }
    return out;
  }
  async function readHistory(chrome, text) {
    if (typeof chrome?.history?.search !== "function") return [];
    const items = await chrome.history.search({ text, maxResults: HISTORY_FETCH, startTime: 0 });
    const out = [];
    for (const item of Array.isArray(items) ? items : []) {
      const href = item ? eligibleUrl(item.url) : "";
      if (href) out.push(entry("history", item.id || href, item.title, href));
    }
    return out;
  }
  // Bookmarks first (at most four), then history, one row per address, six at most.
  function merge(bookmarks, history) {
    const seen = new Set();
    const bookmarkedPages = new Set();
    const out = [];
    const take = (items, cap) => {
      let taken = 0;
      for (const item of items) {
        if (out.length >= MAX_RESULTS || taken >= cap) break;
        const href = item.url; // eligibleUrl has already normalized the scheme, host and default port.
        if (seen.has(href) || (item.source === "history" && bookmarkedPages.has(href))) continue;
        seen.add(href);
        // A bookmark with an anchor also covers the plain history entry for that same page.
        if (item.source === "bookmarks") bookmarkedPages.add(href.split("#", 1)[0]);
        out.push(item);
        taken += 1;
      }
    };
    take(bookmarks, MAX_BOOKMARKS);
    take(history, MAX_RESULTS);
    return out;
  }

  // options: { doc, win, chrome, input, form?, getMode(), navigate(url, beside, canNavigate), notify?(text) }.
  // Returns { el, status, toggle, setMode(), dismiss(), destroy(), selectors }: `el` (the listbox) goes under the
  // input, `status` (a live region) and `toggle` (the on/off button) anywhere near it.
  /** @param {any} [options] */
  function mount({ doc, win, chrome, input, form, getMode, navigate, notify, switchLabel } = {}) {
    const supported = !!(doc && win && input && chrome && typeof getMode === "function" && typeof navigate === "function" &&
      (typeof chrome.bookmarks?.search === "function" || typeof chrome.history?.search === "function"));
    const make = (tag, attrs = {}, text) => {
      const node = doc.createElement(tag);
      for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
      if (text !== undefined) node.textContent = text;
      return node;
    };
    const list = make("div", { id: "start-suggest-list", class: "start-suggest", role: "listbox", "aria-label": "주소 제안: 북마크와 방문 기록", "data-role": "start-suggest-list" });
    list.hidden = true;
    const status = make("p", { class: "ui-sr-only", role: "status", "aria-live": "polite", "data-role": "start-suggest-status" });
    const toggle = make("button", { type: "button", class: "start-suggest-toggle", title: "새 탭 입력창의 북마크·방문 기록 제안을 켜거나 끕니다.", "data-role": "start-suggest-toggle" }, "주소 제안 끄기");
    toggle.hidden = true;
    if (supported) {
      input.setAttribute("role", "combobox");
      input.setAttribute("aria-autocomplete", "list");
      input.setAttribute("aria-haspopup", "listbox");
      input.setAttribute("aria-controls", list.getAttribute("id"));
      input.setAttribute("aria-expanded", "false");
    }

    let alive = true;
    let ready = false;        // the preference and the tab kind are known; nothing is looked up before
    let enabled = true;       // the visitor's preference
    let blocked = false;      // a private tab (or one that cannot be told): no suggestions at all
    let prefSeen = false;     // a change event arrived: it is newer than the first read
    let pageHidden = false;
    let composing = false;
    let dismissed = false;    // Escape: nothing comes back until the text changes
    let navigating = null;
    let seq = 0;
    let timer = null;
    let historyTimer = null;
    let query = null;
    let rows = [];
    let current = -1;

    const mode = () => { try { return getMode(); } catch { return ""; } };
    const active = () => alive && supported && ready && enabled && !blocked && !pageHidden && mode() === "search" && !composing && doc.visibilityState !== "hidden";
    const say = (text) => { status.textContent = text; };
    function clearHistoryTimer() {
      if (historyTimer === null) return;
      win.clearTimeout(historyTimer);
      historyTimer = null;
    }
    function cancel() {
      seq += 1;
      query = null;
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      clearHistoryTimer();
    }
    function hide() {
      while (list.children.length) list.removeChild(list.children[0]);
      rows = []; current = -1;
      list.hidden = true;
      input.removeAttribute("aria-activedescendant");
      if (supported) input.setAttribute("aria-expanded", "false");
    }
    function stop() { cancel(); hide(); say(""); }
    function paintToggle() {
      toggle.hidden = !(supported && ready && !blocked && mode() === "search");
      if (switchLabel) {
        toggle.className = enabled ? "ui-switch is-on" : "ui-switch";
        toggle.setAttribute("aria-label", switchLabel);
        toggle.setAttribute("aria-pressed", String(enabled));
        toggle.textContent = "";
      } else toggle.textContent = enabled ? "주소 제안 끄기" : "주소 제안 켜기";
    }

    function select(index) {
      if (!rows.length) return;
      current = index < 0 || index >= rows.length ? -1 : index;
      rows.forEach((row, i) => {
        row.node.setAttribute("aria-selected", String(i === current));
        row.node.setAttribute("class", `start-suggest-option${i === current ? " is-active" : ""}`);
      });
      if (current < 0) { input.removeAttribute("aria-activedescendant"); return; }
      input.setAttribute("aria-activedescendant", rows[current].node.getAttribute("id"));
      if (typeof rows[current].node.scrollIntoView === "function") rows[current].node.scrollIntoView({ block: "nearest" });
    }

    async function choose(item, inNewTab = false) {
      const url = item ? eligibleUrl(item.url) : "";
      if (!url || navigating || !alive) return;
      const choice = { item, removed: false };
      navigating = choice;
      try {
        const target = await navigate(url, inNewTab, () => !choice.removed && alive && !pageHidden);
        if (!target || choice.removed || !alive) return;
        if (target.kind !== "url") throw new Error();
        stop(); // no pending refresh can draw over the page that is opening
      } catch {
        if (!choice.removed && alive && typeof notify === "function") notify("제안한 주소를 열지 못했습니다. 다시 시도해 주세요.");
      } finally {
        navigating = null;
      }
    }

    function render(items, selected) {
      hide();
      if (!items.length) { say(""); return; }
      items.forEach((item, index) => {
        const node = make("div", { id: `start-suggest-option-${index}`, class: "start-suggest-option", role: "option", "aria-selected": "false", "data-source": item.source, "data-role": "start-suggest-option" });
        node.appendChild(make("span", { class: "start-suggest-title", dir: "auto" }, item.title));
        node.appendChild(make("span", { class: "start-suggest-url", dir: "ltr" }, displayUrl(item.url)));
        node.appendChild(make("span", { class: "start-suggest-source" }, SOURCE_LABEL[item.source] || ""));
        // Keep the focus (and the caret) in the input while the pointer picks a row.
        node.addEventListener("mousedown", (event) => { if (event && typeof event.preventDefault === "function") event.preventDefault(); });
        node.addEventListener("click", () => {
          if (rows[index]?.node !== node) return;
          select(index);
          return choose(item);
        });
        list.appendChild(node);
        rows.push({ node, item });
      });
      list.hidden = false;
      input.setAttribute("aria-expanded", "true");
      if (selected) select(items.findIndex((item) => item.source === selected.source && item.id === selected.id && item.url === selected.url));
      say(`주소 제안 ${items.length}개. 위아래 화살표로 고르고 Enter로 엽니다. Esc로 닫습니다.`);
    }

    const isCurrent = (search) => search && query === search && active() && !dismissed && eligibleQuery(input.value) === search.text;
    const canRefreshHistory = (search) => isCurrent(search) && doc.activeElement === input;
    function showResults(search) {
      if (!search.bookmarks || !search.history) return; // the initial lookup is still pending
      const items = merge(search.bookmarks, search.history);
      if (items.length === rows.length && items.every((item, i) => {
        const previous = rows[i].item;
        return item.source === previous.source && item.id === previous.id && item.url === previous.url && item.title === previous.title;
      })) return;
      render(items, rows[current]?.item);
    }
    async function refreshBookmarks(search) {
      const request = {};
      search.bookmarkRequest = request;
      // Coalesce changes delivered together and discard responses overtaken by a newer event.
      await Promise.resolve();
      if (!isCurrent(search) || search.bookmarkRequest !== request) return;
      const bookmarks = await readBookmarks(chrome, search.text).catch(() => []);
      if (!isCurrent(search) || search.bookmarkRequest !== request) return;
      search.bookmarkRequest = null;
      search.bookmarks = bookmarks;
      showResults(search);
    }
    function scheduleHistoryRefresh(search) {
      if (!search.historyPending || search.historyRequest || historyTimer !== null || doc.activeElement !== input) return;
      // A burst of changes queues one lookup. Changes during that lookup can queue one more.
      historyTimer = win.setTimeout(() => {
        historyTimer = null;
        if (canRefreshHistory(search)) refreshHistory(search);
      }, DELAY);
    }
    async function refreshHistory(search) {
      const request = { allRemoved: false, removed: new Set() };
      search.historyRequest = request;
      search.historyPending = false;
      const history = await readHistory(chrome, search.text).catch(() => null);
      if (!isCurrent(search)) return;
      search.historyRequest = null;
      if (!request.allRemoved) {
        if (history) search.history = history.filter((item) => !request.removed.has(item.url));
        else if (!search.history) search.history = [];
        showResults(search);
      }
      scheduleHistoryRefresh(search);
    }
    function lookup(text) {
      const search = { text, bookmarks: null, history: null, bookmarkRequest: null, historyRequest: null, historyPending: false };
      query = search;
      refreshBookmarks(search).catch(() => {});
      refreshHistory(search);
    }
    function schedule() {
      cancel();
      hide(); say("");
      const text = eligibleQuery(input.value);
      if (!text || dismissed || !active()) return;
      const mine = seq;
      timer = win.setTimeout(() => {
        timer = null;
        if (mine === seq && active() && !dismissed && eligibleQuery(input.value) === text) lookup(text);
      }, DELAY);
    }

    const subscriptions = [];
    function queueHistoryRefresh(search) {
      search.historyPending = true;
      scheduleHistoryRefresh(search);
    }
    function historyVisited(item) {
      const search = query;
      if (!canRefreshHistory(search) || !eligibleUrl(item?.url)) return;
      // The visit can be reported before the title is available. Let history.search match the active text.
      queueHistoryRefresh(search);
    }
    function tabTitleChanged(_id, change, tab) {
      const search = query;
      if (!canRefreshHistory(search) || typeof change?.title !== "string" || tab?.incognito !== false) return;
      const url = eligibleUrl(tab.url);
      if (!url) return;
      const text = foldTitle(search.text);
      const terms = text.match(/[\p{L}\p{N}]+/gu) || [text];
      const title = foldTitle(change.title);
      // Refetch if a word could now match, or if this address was already returned and may stop matching.
      if (!search.history || search.history.some((item) => item.url === url) || terms.some((term) => title.includes(term))) {
        queueHistoryRefresh(search);
      }
    }
    function historyRemoved(event) {
      if (!alive || (!query && navigating?.item.source !== "history")) return;
      const all = event?.allHistory === true;
      const removed = new Set(!all && Array.isArray(event?.urls) ? event.urls.map(eligibleUrl).filter(Boolean) : []);
      if (!all && !removed.size) return;
      const wasRemoved = (item) => item.source === "history" && (all || removed.has(item.url));
      if (navigating && wasRemoved(navigating.item)) navigating.removed = true;
      const search = query;
      if (!isCurrent(search)) return;
      if (all) {
        if (search.historyRequest) search.historyRequest.allRemoved = true;
        search.historyPending = false;
        clearHistoryTimer();
      } else if (search.historyRequest && !search.historyRequest.allRemoved) {
        for (const url of removed) search.historyRequest.removed.add(url);
      }
      if (!all && !search.history) return;
      const kept = all ? [] : search.history.filter((item) => !wasRemoved(item));
      if (kept.length === search.history?.length) return;
      search.history = kept;
      showResults(search);
    }
    function bookmarksChanged(ids, removed = false) {
      const wasChanged = (item) => item.source === "bookmarks" && ids?.has(item.id);
      if (navigating && wasChanged(navigating.item)) navigating.removed = true;
      const search = query;
      if (!isCurrent(search)) return;
      const kept = search.bookmarks?.filter((item) => !wasChanged(item));
      if (removed && kept && !search.bookmarkRequest && kept.length === search.bookmarks.length) return;
      refreshBookmarks(search).catch(() => {});
      if (kept && kept.length !== search.bookmarks.length) {
        search.bookmarks = kept;
        showResults(search);
      }
    }
    function bookmarkRemoved(id, info) {
      if (!alive || (!query && navigating?.item.source !== "bookmarks")) return;
      // Chromium reports a whole removed subtree in one event.
      const ids = new Set([String(id)]);
      const collect = (node) => {
        if (!node) return;
        ids.add(String(node.id));
        for (const child of node.children || []) collect(child);
      };
      collect(info?.node);
      bookmarksChanged(ids, true);
    }
    function startChanges() {
      if (!alive || !ready || blocked || pageHidden || subscriptions.length) return;
      function listen(event, listener) {
        if (typeof event?.addListener !== "function") return;
        try {
          event.addListener(listener);
          subscriptions.push(() => event.removeListener?.(listener));
        } catch { /* no change events for this store */ }
      }
      listen(chrome?.history?.onVisitRemoved, historyRemoved);
      if (typeof chrome?.history?.search === "function") {
        listen(chrome.history.onVisited, historyVisited);
        listen(chrome.tabs?.onUpdated, tabTitleChanged);
      }
      listen(chrome?.bookmarks?.onRemoved, bookmarkRemoved);
      listen(chrome?.bookmarks?.onChanged, (id) => bookmarksChanged(new Set([String(id)])));
      listen(chrome?.bookmarks?.onCreated, (_id, node) => { if (eligibleUrl(node?.url)) bookmarksChanged(); });
    }
    function stopChanges() {
      for (const unsubscribe of subscriptions.splice(0)) {
        try { unsubscribe(); } catch { /* the store is unavailable */ }
      }
    }

    // ---- preference and tab kind ----
    const area = (() => { try { return chrome?.storage?.local || null; } catch { return null; } })();
    function apply(on) {
      if (enabled === on && ready) { paintToggle(); return; }
      enabled = on;
      paintToggle();
      if (!on) stop();
    }
    async function writePref(on) {
      try { if (!area) return false; await area.set({ [PREF_KEY]: on }); return true; } catch { return false; }
    }
    async function init() {
      let on = true;
      try {
        const got = area ? await area.get([PREF_KEY]) : {};
        if (!prefSeen) on = !(got && got[PREF_KEY] === false);
        else on = enabled;
      } catch { on = prefSeen ? enabled : true; }
      let closed = false;
      try {
        // A private tab (or a tab that cannot be told) gets nothing. The manifest does not allow incognito anyway.
        const tab = chrome.tabs.getCurrent ? await chrome.tabs.getCurrent() : null;
        closed = !tab || tab.incognito === true || chrome.extension?.inIncognitoContext === true;
      } catch { closed = true; }
      if (!alive) return;
      blocked = closed;
      enabled = on;
      ready = true;
      startChanges();
      paintToggle();
      if (active() && eligibleQuery(input.value)) schedule();
    }
    try {
      const event = chrome?.storage?.onChanged;
      if (supported && event && typeof event.addListener === "function") {
        event.addListener((changes, areaName) => {
          if (!alive || (areaName && areaName !== "local") || !changes || !(PREF_KEY in changes)) return;
          prefSeen = true;
          apply(!(changes[PREF_KEY] && changes[PREF_KEY].newValue === false));
        });
      }
    } catch { /* no storage events here */ }

    // ---- events ----
    if (supported) {
      input.addEventListener("input", (event) => {
        dismissed = false;
        if (composing || (event && event.isComposing)) { cancel(); hide(); return; }
        schedule();
      });
      input.addEventListener("compositionstart", () => { composing = true; stop(); });
      input.addEventListener("compositionend", () => { composing = false; dismissed = false; schedule(); });
      input.addEventListener("keydown", (event) => {
        // While the IME composes (Korean included), no key is ours: Enter commits the syllable, not a suggestion.
        if (composing || event.isComposing || event.keyCode === 229) return;
        const key = event.key;
        if (event.ctrlKey || event.metaKey || (event.altKey && key !== "Enter")) return;
        const open = rows.length > 0 && !list.hidden;
        if (key === "Escape") {
          if (open) event.preventDefault();
          dismissed = true; stop();
        } else if (open && (key === "ArrowDown" || key === "ArrowUp")) {
          event.preventDefault();
          // Past either end the selection returns to "none": Enter then sends the typed text itself.
          const next = key === "ArrowDown" ? (current + 1 >= rows.length ? -1 : current + 1) : (current < 0 ? rows.length - 1 : current - 1);
          select(next);
        } else if (open && key === "Enter" && !event.shiftKey && current >= 0) {
          event.preventDefault();
          return choose(rows[current].item, event.altKey);
        }
      });
      input.addEventListener("blur", () => stop());
      if (form && typeof form.addEventListener === "function") form.addEventListener("submit", () => stop());
      if (typeof win.addEventListener === "function") {
        win.addEventListener("pagehide", () => { pageHidden = true; stop(); stopChanges(); });
        win.addEventListener("pageshow", (event) => {
          if (!event.persisted) return;
          pageHidden = false;
          startChanges();
        });
      }
      if (typeof doc.addEventListener === "function") doc.addEventListener("visibilitychange", () => { if (doc.visibilityState === "hidden") stop(); });
      toggle.addEventListener("click", async () => {
        const next = !enabled;
        prefSeen = true;
        apply(next);
        const saved = await writePref(next);
        say(`${next ? "주소 제안을 켰습니다." : "주소 제안을 껐습니다."}${saved ? "" : " 이 설정은 저장되지 않았습니다."}`);
        if (!switchLabel && typeof input.focus === "function") input.focus();
      });
      init().catch(() => {});
    }

    return {
      el: list, status, toggle, selectors: SELECTORS,
      // The mode of the page changed: nothing from the old mode may stay, and Search looks up what is typed again.
      setMode() { stop(); dismissed = false; paintToggle(); if (active() && eligibleQuery(input.value)) schedule(); },
      dismiss() { dismissed = true; stop(); },
      destroy() { alive = false; stop(); stopChanges(); },
    };
  }

  const api = { mount, eligibleQuery, eligibleUrl, displayUrl, merge, PREF_KEY, MAX_RESULTS, SELECTORS };
  (/** @type {any} */ (root)).NaruNewtabSuggestions = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
