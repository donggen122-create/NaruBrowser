(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const MAX_URLS = 5000;
  const CONCURRENCY = 4;

  const compareText = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
  const compareRows = (a, b) => b.visitTime - a.visitTime || compareText(a.url, b.url) ||
    compareText(a.visitId, b.visitId) || compareText(a.transition, b.transition);

  function create({ historyApi, range, query = "", safeUrl, isCurrent = () => true }) {
    const { start, end } = range;
    const rows = [];
    let candidates = null;
    let next = 0, failures = 0, limited = false;
    let sorted = true;
    /** @type {Promise<any>} */
    let pending = Promise.resolve();

    async function search() {
      const items = await historyApi.search({ text: query, startTime: start, endTime: end, maxResults: MAX_URLS + 1 });
      if (!isCurrent()) return;
      limited = items.length >= MAX_URLS + 1;
      const byUrl = new Map();
      for (const item of items) {
        const url = safeUrl(item?.url);
        if (!url) continue;
        const upperBound = Number.isFinite(item.lastVisitTime) ? item.lastVisitTime : Infinity;
        const title = typeof item.title === "string" ? item.title : "";
        const previous = byUrl.get(url);
        if (previous) {
          previous.upperBound = Math.max(previous.upperBound, upperBound);
          if (!previous.title) previous.title = title;
        } else {
          byUrl.set(url, { url, title, upperBound });
        }
      }
      candidates = [...byUrl.values()]
        .sort((a, b) => b.upperBound - a.upperBound || compareText(a.url, b.url))
        .slice(0, MAX_URLS);
    }

    async function loadVisits({ url, title }) {
      if (!isCurrent()) return;
      try {
        const visits = await historyApi.getVisits({ url });
        if (!isCurrent()) return;
        for (const visit of visits) {
          const visitTime = visit?.visitTime;
          if (!Number.isFinite(visitTime) || visitTime < start || visitTime >= end) continue;
          rows.push({
            url, title, visitTime,
            visitId: String(visit.visitId ?? ""),
            transition: typeof visit.transition === "string" ? visit.transition : "",
          });
          sorted = false;
        }
      } catch {
        if (isCurrent()) failures++;
      }
    }

    function sortRows() {
      if (sorted) return;
      rows.sort(compareRows);
      sorted = true;
    }

    async function readPage(count) {
      if (!isCurrent()) return null;
      if (!candidates) {
        try {
          await search();
        } catch (error) {
          if (!isCurrent()) return null;
          throw error;
        }
      }
      while (isCurrent() && next < candidates.length) {
        // Certify an extra row for "more". Equal timestamps can still change the order.
        const upperBound = candidates[next].upperBound;
        if (rows.length > count && Number.isFinite(upperBound)) {
          sortRows();
          if (rows[count].visitTime > upperBound) break;
        }
        const batch = candidates.slice(next, next + CONCURRENCY);
        next += batch.length;
        await Promise.all(batch.map(loadVisits));
      }
      if (!isCurrent()) return null;
      sortRows();
      return { rows: rows.slice(0, count), more: rows.length > count, limited, failures };
    }

    return {
      page(count) {
        // Share the search and visit cache even if page requests overlap.
        const result = pending.then(() => readPage(count));
        pending = result.then(() => {}, () => {});
        return result;
      },
    };
  }

  if (typeof module === "object" && module.exports) module.exports = { create };
  else r.NaruHistoryTimeline = { create };
})(typeof window === "object" ? window : globalThis);
