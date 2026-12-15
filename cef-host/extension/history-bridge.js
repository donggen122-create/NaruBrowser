// Answers the searches of the browsing history that a run of the agent asks for (docs/CEF_R12_TOOLS.md 3).
//
// Only this extension can read the history (`chrome.history`). The core publishes the oldest waiting
// request in the state as `ai.history_request` = { id, queries, from_ms, to_ms, domain, limit } and
// the answer goes back as the command `ai_history_result` { id, results: [{ url, title,
// last_visit_ms, visit_count }] } or { id, error }. The core checks everything again, so this only
// has to be right, not safe. Fed with every state by the service worker (attention.js) and by the
// conversation page and the side panel (their controller), so a page that is open answers at once
// and the service worker covers the runs nobody watches. Two answers to one id are harmless: the
// core takes the first and refuses the rest.
// Works as a classic script (importScripts / <script>) and as a CommonJS module (tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const MAX_LIMIT = 50;
  const MAX_QUERIES = 5;
  // Without a domain a search needs no more than the answer holds; with one, most of what a search
  // finds is thrown away again, so it looks further.
  const DOMAIN_SEARCH_MAX = 1000;
  const MAX_ERROR_CHARS = 200;
  // The ids that were answered, so a state that is published again does not search again.
  const KEEP_IDS = 100;

  const isObj = (value) => !!value && typeof value === "object";
  const isText = (value) => typeof value === "string";

  // The request of a state, or null. A request that is not well formed is returned as { id, bad: true }
  // when it has an id, so that it is answered with an error and does not hold the queue.
  function requestOf(state) {
    const ai = state && isObj(state.ai) ? state.ai : null;
    const request = ai && isObj(ai.history_request) ? ai.history_request : null;
    if (!request || !isText(request.id) || !request.id) return null;
    const queries = Array.isArray(request.queries) ? request.queries.filter((query) => isText(query) && query.trim()) : [];
    const limit = request.limit;
    if (!queries.length || queries.length > MAX_QUERIES || !Number.isInteger(limit) || limit < 1 || limit > MAX_LIMIT) {
      return { id: request.id, bad: true };
    }
    const time = (value) => (typeof value === "number" && Number.isFinite(value) ? value : null);
    return {
      id: request.id,
      queries,
      fromMs: time(request.from_ms),
      toMs: time(request.to_ms),
      domain: isText(request.domain) && request.domain ? request.domain.toLowerCase() : null,
      limit,
    };
  }

  function hostOf(address) {
    try { return new URL(address).hostname.toLowerCase(); } catch { return ""; }
  }

  function isWebAddress(address) {
    try {
      const { protocol } = new URL(address);
      return protocol === "http:" || protocol === "https:";
    } catch { return false; }
  }

  // The host is the domain or one of its subdomains.
  function inDomain(address, domain) {
    const host = hostOf(address).replace(/\.$/, "");
    return host === domain || host.endsWith(`.${domain}`);
  }

  // Merges the results of the queries by address (the newest visit, the most visits, the title of the
  // newest visit that has one), keeps the domain, newest first, at most `2 * limit`.
  function merge(lists, request) {
    const byAddress = new Map();
    for (const list of lists) {
      for (const item of Array.isArray(list) ? list : []) {
        if (!isObj(item) || !isText(item.url) || !isWebAddress(item.url)) continue;
        if (request.domain && !inDomain(item.url, request.domain)) continue;
        const last = item.lastVisitTime;
        if (typeof last !== "number" || !Number.isFinite(last)) continue;
        const count = typeof item.visitCount === "number" && Number.isFinite(item.visitCount) ? item.visitCount : 1;
        const title = isText(item.title) ? item.title : "";
        const known = byAddress.get(item.url);
        if (!known) {
          byAddress.set(item.url, { url: item.url, title, last_visit_ms: last, visit_count: count });
          continue;
        }
        known.visit_count = Math.max(known.visit_count, count);
        if (last > known.last_visit_ms) {
          known.last_visit_ms = last;
          if (title) known.title = title;
        } else if (!known.title) known.title = title;
      }
    }
    return [...byAddress.values()]
      .sort((a, b) => b.last_visit_ms - a.last_visit_ms || (a.url < b.url ? -1 : a.url > b.url ? 1 : 0))
      .slice(0, request.limit * 2);
  }

  function createHistoryBridge({ chrome, api, log = (...args) => console.warn(...args) }) {
    const handled = new Set();

    function remember(id) {
      handled.add(id);
      if (handled.size > KEEP_IDS) handled.delete(handled.values().next().value);
    }

    async function search(request) {
      const perQuery = request.domain ? DOMAIN_SEARCH_MAX : request.limit * 2;
      // `chrome.history.search` looks at the last 24 hours when no start time is given.
      const base = { startTime: request.fromMs === null ? 0 : request.fromMs, maxResults: perQuery };
      if (request.toMs !== null) base.endTime = request.toMs;
      const lists = await Promise.all(request.queries.map((text) => chrome.history.search({ ...base, text })));
      return merge(lists, request);
    }

    async function answer(request) {
      let command;
      try {
        if (request.bad) throw new Error("bad request");
        command = { type: "ai_history_result", id: request.id, results: await search(request) };
      } catch (error) {
        const reason = String((error && error.message) || error).replace(/\s+/g, " ").trim().slice(0, MAX_ERROR_CHARS);
        command = { type: "ai_history_result", id: request.id, error: reason || "history search failed" };
      }
      try {
        return await api.command(command);
      } catch (error) {
        log("naru history answer failed", error);
        return null;
      }
    }

    // Looks at one state. Answers a request it has not answered yet; never throws. Resolves when the
    // answer was sent (or at once when there is nothing to do).
    function onState(state) {
      let request;
      try { request = requestOf(state); } catch { request = null; }
      if (!request || handled.has(request.id)) return Promise.resolve(null);
      remember(request.id);
      return answer(request).catch((error) => { log("naru history failed", error); return null; });
    }

    return { onState };
  }

  const NaruHistoryBridge = { createHistoryBridge, requestOf, merge };
  r.NaruHistoryBridge = NaruHistoryBridge;
  if (typeof module === "object" && module.exports) module.exports = NaruHistoryBridge;
})(typeof globalThis !== "undefined" ? globalThis : this);
