// 0.8 import: turns the job staged by the host into Chromium bookmarks, tabs, tab groups and history.
// Loaded by the service worker with importScripts("import.js") (after naru-api.js) and as a
// CommonJS module in tests. The service worker is the only caller of GET /v1/import without
// `peek`; the host hands the job out once and marks it `claimed`.
(function (root) {
  "use strict";
  const FOLDER_TITLE = "나루 0.8에서 가져옴";
  const MAX_ERRORS = 20;
  const HISTORY_CONCURRENCY = 3;
  const WINDOW_RETRIES = 20;
  const WINDOW_RETRY_MS = 500;
  // Chromium tab group colors: grey blue red yellow green pink purple cyan orange.
  const COLORS = ["grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange"];

  const str = (value) => (typeof value === "string" ? value : "");
  const arr = (value) => (Array.isArray(value) ? value : []);

  // The only place that knows the shape of `job` (contract: docs/CEF_C3_MIGRATION.md).
  function parseJob(job) {
    const src = job && typeof job === "object" ? job : {};
    const tabs = arr(src.tabs).map((t) => ({
      url: str(t && t.url),
      title: str(t && t.title),
      pinned: !!(t && t.pinned),
      groupId: t && t.group_id !== undefined && t.group_id !== null ? t.group_id : null,
    }));
    const groups = arr(src.groups).map((g) => ({
      id: g ? g.id : null,
      title: str(g && g.title),
      color: COLORS.includes(String(g && g.color).toLowerCase()) ? String(g.color).toLowerCase() : "grey",
      collapsed: !!(g && g.collapsed),
    }));
    const bookmarks = arr(src.bookmarks).map((b) => ({ title: str(b && b.title), url: str(b && b.url) }));
    const history = arr(src.history).map((e) => ({ url: str(e && e.url), title: str(e && e.title) }));
    const index = Number.isInteger(src.active_index) ? src.active_index : -1;
    return { tabs, groups, bookmarks, history, activeIndex: index >= 0 && index < tabs.length ? index : -1 };
  }

  function createImporter(env) {
    const chrome = env.chrome;
    const api = env.api;
    const sleep = env.sleep || ((ms) => new Promise((resolve) => setTimeout(resolve, ms)));
    let started = false;

    function makeCollector() {
      const errors = [];
      let total = 0;
      return {
        add(where, error) {
          total += 1;
          if (errors.length < MAX_ERRORS) errors.push(`${where}: ${error && error.message ? error.message : String(error)}`);
        },
        get errors() { return errors; },
        get total() { return total; },
      };
    }

    function findBar(node) {
      if (!node) return null;
      const children = arr(node.children);
      // Chromium: the bookmarks bar is the first folder under the root (id is not hard-coded).
      const bar = children.find((c) => !c.url && (c.folderType === "bookmarks-bar")) || children.find((c) => !c.url);
      return bar || null;
    }

    async function importBookmarks(list, fail) {
      if (!list.length) return 0;
      let folder;
      try {
        const tree = await chrome.bookmarks.getTree();
        const bar = findBar(tree && tree[0]);
        if (!bar) throw new Error("북마크바를 찾지 못했습니다.");
        folder = await chrome.bookmarks.create({ parentId: bar.id, title: FOLDER_TITLE });
      } catch (error) {
        fail("북마크 폴더", error);
        return 0;
      }
      let created = 0;
      for (const b of list) {
        try {
          await chrome.bookmarks.create({ parentId: folder.id, title: b.title || b.url, url: b.url });
          created += 1;
        } catch (error) {
          fail(`북마크 ${b.url}`, error);
        }
      }
      return created;
    }

    async function pickWindow() {
      for (let i = 0; i < WINDOW_RETRIES; i += 1) {
        try {
          const win = await chrome.windows.getLastFocused({ windowTypes: ["normal"] });
          if (win && typeof win.id === "number") return win.id;
        } catch { /* the host may not have opened its first window yet */ }
        await sleep(WINDOW_RETRY_MS);
      }
      const win = await chrome.windows.create({});
      return win.id;
    }

    async function importTabs(parsed, fail) {
      const out = { tabs: 0, groups: 0 };
      if (!parsed.tabs.length) return out;
      let windowId;
      try {
        windowId = await pickWindow();
      } catch (error) {
        fail("창", error);
        return out;
      }
      const made = []; // { index, id }
      for (let i = 0; i < parsed.tabs.length; i += 1) {
        const t = parsed.tabs[i];
        try {
          const tab = await chrome.tabs.create({ windowId, url: t.url, active: false, pinned: t.pinned });
          made.push({ index: i, id: tab.id });
          out.tabs += 1;
        } catch (error) {
          fail(`탭 ${t.url}`, error);
        }
      }
      // Groups: pinned tabs cannot be grouped in Chromium, so they are left out of groups.
      for (const g of parsed.groups) {
        const ids = made.filter((m) => parsed.tabs[m.index].groupId === g.id && !parsed.tabs[m.index].pinned).map((m) => m.id);
        if (!ids.length) continue;
        try {
          const groupId = await chrome.tabs.group({ tabIds: ids, createProperties: { windowId } });
          await chrome.tabGroups.update(groupId, { title: g.title, color: g.color, collapsed: g.collapsed });
          out.groups += 1;
        } catch (error) {
          fail(`그룹 ${g.title}`, error);
        }
      }
      if (parsed.activeIndex >= 0) {
        const target = made.find((m) => m.index === parsed.activeIndex);
        if (target) {
          try { await chrome.tabs.update(target.id, { active: true }); } catch (error) { fail("활성 탭", error); }
        }
      }
      return out;
    }

    async function importHistory(list, fail) {
      let created = 0;
      let next = 0;
      // Oldest first: start order is preserved, a small number run at once.
      async function worker() {
        while (next < list.length) {
          const entry = list[next];
          next += 1;
          try {
            await chrome.history.addUrl({ url: entry.url });
            created += 1;
          } catch (error) {
            fail(`방문 기록 ${entry.url}`, error);
          }
        }
      }
      await Promise.all(Array.from({ length: Math.min(HISTORY_CONCURRENCY, list.length) }, worker));
      return created;
    }

    // Returns "skipped" | "done". Runs at most once per importer (per service worker run).
    async function run() {
      if (started) return "skipped";
      started = true;
      let reply;
      try {
        reply = await api("GET", "/v1/import");
      } catch {
        return "skipped";
      }
      const json = reply && reply.json;
      if (!json || json.status !== "staged" || !json.job) return "skipped";
      const parsed = parseJob(json.job);
      const collector = makeCollector();
      const fail = collector.add.bind(collector);
      const created = { tabs: 0, groups: 0, bookmarks: 0, history: 0 };
      try { created.bookmarks = await importBookmarks(parsed.bookmarks, fail); } catch (e) { fail("북마크", e); }
      try {
        const t = await importTabs(parsed, fail);
        created.tabs = t.tabs;
        created.groups = t.groups;
      } catch (e) { fail("탭", e); }
      try { created.history = await importHistory(parsed.history, fail); } catch (e) { fail("방문 기록", e); }
      try {
        await api("POST", "/v1/import/result", { token: str(json.token), created, errors: collector.errors });
      } catch (error) {
        console.warn("naru import result failed", error);
      }
      return "done";
    }

    return { run };
  }

  const exported = { createImporter, parseJob, FOLDER_TITLE, MAX_ERRORS, COLORS };
  (/** @type {any} */ (root)).NaruImport = exported;
  if (typeof module === "object" && module.exports) module.exports = exported;
})(typeof globalThis !== "undefined" ? globalThis : this);
