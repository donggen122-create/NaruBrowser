// Profile-local visit suggestions for regular new tabs.
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  const PREF_KEY = "naru.newtab.topSites";
  const LIST_ID = "start-top-sites-list";
  const LIMIT = 6;
  const { groupTopSites, readTopEntries, topUrl } = r.NaruHistoryTopSites ||
    (typeof require === "function" ? require("./history-top-sites.js") : {});

  function mount({ doc, win, chrome, h, reconcile, options = null }) {
    const list = h(doc, "ul", { cls: "start-shortcut-list", props: { hidden: true }, attrs: {
      id: LIST_ID, "data-role": LIST_ID, "aria-label": "자주 방문한 사이트",
    } });
    const toggle = h(doc, "button", { cls: "ui-switch", attrs: {
      type: "button", "aria-label": "자주 방문한 사이트", "aria-pressed": "false",
      "aria-controls": LIST_ID, "data-role": "start-top-sites-toggle",
    }, on: { click: savePreference } });
    const status = h(doc, "p", { cls: "start-hint", attrs: { role: "status", "data-role": "start-top-sites-status" } });
    const controls = h(doc, "div", { cls: "start-top-sites-controls", props: { hidden: true } },
      [h(doc, "span", { text: "자주 방문한 사이트" }), toggle]);
    if (options) {
      options.appendChild(controls);
      options.appendChild(status);
    }
    const section = h(doc, "section", { cls: "start-top-sites", props: { hidden: true }, attrs: {
      "aria-label": "자주 방문한 사이트", "data-role": "start-top-sites",
    } }, options ? [h(doc, "h2", { cls: "start-sites-title", text: "자주 방문한 사이트" }), list] : [controls, list, status]);
    if (chrome?.extension?.inIncognitoContext) return section;
    const area = chrome?.storage?.local;
    const history = chrome?.history;
    if (!area || typeof history?.search !== "function" || typeof history.getVisits !== "function") return section;

    let enabled = false, suspended = false, saving = false;
    let preferenceVersion = 0, readVersion = 0;
    let timer = null, reading = false, needsRefresh = false;
    const canRead = () => enabled && !suspended && doc.visibilityState !== "hidden";
    const changes = chrome.storage.onChanged;
    const visits = history.onVisited;
    const removals = history.onVisitRemoved;

    function paint(sites, message = "") {
      const existing = new Map(Array.from(list.children, (row) => [row.children[0].getAttribute("href"), row]));
      reconcile(list, sites.map(({ host, origin }) => {
        const ch = Array.from(String(host || "").trim())[0];
        const initial = ch ? ch.toUpperCase() : "";
        return existing.get(origin) || h(doc, "li", {}, [
          h(doc, "a", { cls: "ui-button ui-button--sm start-top-site", attrs: {
            href: origin, rel: "noreferrer", title: origin, "data-role": "start-top-site",
            ...(initial ? { "data-initial": initial } : {}),
          } }, [h(doc, "span", { text: host })]),
        ]);
      }));
      list.hidden = !sites.length;
      status.textContent = message;
    }

    function invalidate() {
      readVersion++;
      if (timer !== null) win.clearTimeout(timer);
      timer = null;
    }

    function schedule() {
      if (canRead() && needsRefresh && !reading && timer === null) timer = win.setTimeout(refresh, 150);
    }

    function requestRefresh() {
      needsRefresh = true;
      schedule();
    }

    async function refresh() {
      timer = null;
      if (!canRead()) return;
      reading = true;
      needsRefresh = false;
      const version = readVersion;
      const current = () => version === readVersion && canRead();
      const today = new Date();
      const start = new Date(today.getFullYear(), today.getMonth(), today.getDate() - 6).getTime();
      try {
        const result = await readTopEntries(history, { start, end: today.getTime() + 1 }, {
          sample: 120, cap: 80, isCurrent: current,
        });
        if (!result || !current()) return;
        const { entries, failed } = result;
        const sites = groupTopSites(entries, LIMIT).filter((site) => site.visits > 1);
        const empty = failed && !entries.length ? "방문 기록을 읽지 못했습니다." : "자주 방문한 사이트가 아직 없습니다.";
        paint(sites, sites.length ? "" : empty);
      } catch {
        if (current()) paint([], "방문 기록을 읽지 못했습니다.");
      } finally {
        reading = false;
        schedule();
      }
    }

    function setEnabled(next) {
      if (enabled === next) return;
      enabled = next;
      toggle.setAttribute("aria-pressed", String(enabled));
      toggle.className = enabled ? "ui-switch is-on" : "ui-switch";
      invalidate();
      paint([]);
      if (enabled) requestRefresh();
    }

    function preferenceChanged(updates, scope) {
      if (scope !== "local" || !(PREF_KEY in updates)) return;
      preferenceVersion++;
      setEnabled(updates[PREF_KEY].newValue !== false);
    }

    async function savePreference() {
      if (section.hidden || saving) return;
      saving = true;
      const version = preferenceVersion;
      const next = !enabled;
      try {
        await area.set({ [PREF_KEY]: next });
        if (version === preferenceVersion) setEnabled(next);
      } catch { status.textContent = "표시 설정을 저장하지 못했습니다."; }
      finally { saving = false; }
    }

    function visited(item) {
      if (enabled && topUrl(item?.url)) requestRefresh();
    }
    function removed() {
      if (!enabled) return;
      invalidate();
      paint([]);
      requestRefresh();
    }

    (async () => {
      const tab = await chrome.tabs.getCurrent();
      if (tab?.incognito !== false) return;
      changes?.addListener(preferenceChanged);
      visits?.addListener(visited);
      removals?.addListener(removed);
      doc.addEventListener("visibilitychange", () => {
        if (doc.visibilityState === "hidden") invalidate();
        else if (enabled) requestRefresh();
      });
      win.addEventListener("pagehide", (event) => {
        suspended = true;
        invalidate();
        if (event.persisted) return;
        changes?.removeListener(preferenceChanged);
        visits?.removeListener(visited);
        removals?.removeListener(removed);
      });
      win.addEventListener("pageshow", (event) => {
        if (!event.persisted) return;
        suspended = false;
        removed();
      });
      const stored = await area.get(PREF_KEY);
      if (preferenceVersion === 0) setEnabled(stored[PREF_KEY] !== false);
      controls.hidden = section.hidden = false;
    })().catch(() => {});
    return section;
  }

  const api = { mount, PREF_KEY };
  r.NaruNewtabTopSites = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
