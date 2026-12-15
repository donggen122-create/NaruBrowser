// Count real visits in a bounded history sample. Used by the history page and the new tab.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const TOP_SAMPLE = 1000;
  const TOP_URL_CAP = 300;
  const TOP_CONCURRENCY = 4;

  function safeUrl(raw) {
    if (typeof raw !== "string" || !raw || raw.length > 8192) return null;
    try {
      const u = new URL(raw);
      return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
    } catch { return null; }
  }

  function topUrl(raw) {
    const href = safeUrl(raw);
    if (!href) return null;
    const u = new URL(href);
    return u.username || u.password ? null : href;
  }

  // Count visits per hostname across HTTP and HTTPS, sorting tied sites by hostname.
  function groupTopSites(entries, limit) {
    const map = new Map();
    for (const e of entries) {
      if (e.count <= 0) continue;
      const u = new URL(e.url);
      const site = map.get(u.hostname) || { host: u.hostname, origin: u.origin, visits: 0, urls: 0, pages: [] };
      site.visits += e.count;
      site.urls += 1;
      site.pages.push(e);
      if (u.protocol === "https:") site.origin = u.origin;
      map.set(u.hostname, site);
    }
    return [...map.values()]
      .sort((a, b) => b.visits - a.visits || (a.host < b.host ? -1 : a.host > b.host ? 1 : 0)).slice(0, limit);
  }

  /** @param {any} historyApi @param {any} bounds @param {{ sample?: number, cap?: number, isCurrent?: () => boolean, onSample?: (current: number, total?: number) => void }} [opts] */
  async function readTopEntries(historyApi, bounds, {
    sample = TOP_SAMPLE, cap = TOP_URL_CAP, isCurrent = () => true, onSample,
  } = {}) {
    const items = await historyApi.search({ text: "", startTime: bounds.start, endTime: bounds.end, maxResults: sample });
    if (!isCurrent()) return null;
    const list = Array.isArray(items) ? items : [];
    const titles = new Map();
    for (const item of list) {
      const url = topUrl(item?.url);
      if (url && !titles.has(url)) titles.set(url, typeof item.title === "string" ? item.title : "");
      if (titles.size >= cap) break;
    }
    const urls = [...titles.keys()];
    const entries = [];
    const total = urls.length;
    let failed = 0, next = 0;
    async function worker() {
      while (isCurrent() && next < total) {
        const url = urls[next++];
        try {
          const visits = await historyApi.getVisits({ url });
          let count = 0, last = 0;
          for (const visit of Array.isArray(visits) ? visits : []) {
            if (!Number.isFinite(visit?.visitTime) || visit.visitTime < bounds.start || visit.visitTime >= bounds.end) continue;
            count++;
            last = Math.max(last, visit.visitTime);
          }
          entries.push({ url, title: titles.get(url), count, last });
        } catch { failed++; }
      }
    }
    onSample?.(total);
    await Promise.all(Array.from({ length: Math.min(TOP_CONCURRENCY, total) }, worker));
    return isCurrent() ? { entries, failed, total, listed: list.length } : null;
  }

  const api = { safeUrl, topUrl, groupTopSites, readTopEntries, TOP_SAMPLE, TOP_URL_CAP, TOP_CONCURRENCY };
  r.NaruHistoryTopSites = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
