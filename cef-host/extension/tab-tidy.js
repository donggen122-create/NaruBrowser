// Tidy Tabs: a local preview of same-host tab groups within each chosen window, applied only on an
// explicit click through native chrome.tabs / chrome.tabGroups. No network, no model, no storage,
// no telemetry. A fresh tab snapshot is taken before every mutation; existing groups, pinned,
// incognito and non-http(s) tabs are never touched; undo only ungroups tabs this run grouped.
(function (root) {
  "use strict";

  const NONE = -1;               // chrome.tabGroups.TAB_GROUP_ID_NONE
  const MAX_TITLE = 40;
  const MAX_LISTED = 5;

  function hostOf(tab) {
    if (!tab || typeof tab.url !== "string") return null;
    let u;
    try { u = new URL(tab.url); } catch (_) { return null; }
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    const host = u.hostname.toLowerCase().replace(/^www\./, "");
    return host || null;
  }

  const eligible = (tab) => !!tab && Number.isInteger(tab.id) && !tab.pinned && !tab.incognito &&
    (tab.groupId === undefined || tab.groupId === NONE) && hostOf(tab) !== null;

  const clip = (s, n) => (s.length > n ? s.slice(0, n - 1) + "…" : s);

  // Suggestions: same host, >= 2 eligible tabs, in order of first appearance.
  function plan(tabs) {
    const byHost = new Map();
    for (const tab of tabs || []) {
      if (!eligible(tab)) continue;
      const host = hostOf(tab);
      if (!byHost.has(host)) byHost.set(host, []);
      byHost.get(host).push(tab);
    }
    const out = [];
    for (const [host, list] of byHost) {
      if (list.length < 2) continue;
      out.push({
        key: host,
        label: clip(host, MAX_TITLE),
        count: list.length,
        tabIds: list.map((t) => t.id),
        titles: list.map((t) => clip(String(t.title || t.url || ""), 80)),
      });
    }
    return out;
  }

  const supported = (c) => !!(c && c.tabs && typeof c.tabs.group === "function" && typeof c.tabs.ungroup === "function" &&
    typeof c.tabs.query === "function" && c.tabGroups && typeof c.tabGroups.update === "function");

  const normalWindow = (w) => !!w && Number.isInteger(w.id) && !w.incognito && (w.type === undefined || w.type === "normal");

  // All-window scope: separate suggestions per normal, non-private window. Tabs are never grouped
  // across windows. Current window (when known) is labelled apart from numbered other windows.
  function planWindows(windows, currentId) {
    const out = [];
    let n = 0;
    for (const w of windows || []) {
      if (!normalWindow(w)) continue;
      const isCurrent = currentId !== undefined && w.id === currentId;
      if (!isCurrent) n += 1;
      const windowLabel = isCurrent ? "현재 창" : (currentId === undefined ? "창 " : "다른 창 ") + n;
      for (const s of plan((w.tabs || []).filter((t) => t && t.windowId === w.id))) {
        out.push({ ...s, host: s.key, key: w.id + ":" + s.key, windowId: w.id, windowLabel });
      }
    }
    return out;
  }

  // Recheck the exact tabs shown for each selected group before applying it. Selections carrying a
  // windowId (all-window scope) are read fresh from that window; others use the current window.
  async function apply(chrome, selected) {
    /** @type {{ created: any[], skipped: any[], failed: any[] }} */
    const report = { created: [], skipped: [], failed: [] };
    if (!supported(chrome)) { report.failed.push({ reason: "unsupported" }); return report; }
    let current;   // lazily read current-window snapshot for the legacy path
    for (const sel of selected) {
      const { key, tabIds } = sel;
      let tabs, windowId;
      if (Number.isInteger(sel.windowId)) {
        windowId = sel.windowId;
        try {
          if (typeof chrome.windows?.get === "function" && !normalWindow(await chrome.windows.get(windowId))) throw new Error("window");
          tabs = (await chrome.tabs.query({ windowId })).filter((t) => t && t.windowId === windowId);
        } catch (_) { report.skipped.push({ key, reason: "changed" }); continue; }
      } else {
        if (!current) {
          try { current = await chrome.tabs.query({ currentWindow: true }); } catch (_) { report.failed.push({ reason: "query" }); return report; }
        }
        tabs = current;
        windowId = tabs.length ? tabs[0].windowId : undefined;
      }
      const s = new Map(plan(tabs).map((p) => [p.key, p])).get(sel.host !== undefined ? sel.host : key);
      const approved = new Set(tabIds);
      if (!s || s.tabIds.length !== approved.size || s.tabIds.some((id) => !approved.has(id))) { report.skipped.push({ key, reason: "changed" }); continue; }
      let groupId;
      try {
        groupId = await chrome.tabs.group(windowId === undefined ? { tabIds: s.tabIds } : { tabIds: s.tabIds, createProperties: { windowId } });
      } catch (_) { report.failed.push({ key, reason: "group" }); continue; }
      const entry = { key, groupId, windowId, tabIds: s.tabIds.slice(), titled: true };
      try { await chrome.tabGroups.update(groupId, { title: s.label }); } catch (_) { entry.titled = false; }
      report.created.push(entry);
    }
    return report;
  }

  // Ungroup only tabs from this run that are still in the group this run made.
  async function undo(chrome, created) {
    /** @type {{ ungrouped: number, left: number, failed: number, done: any[] }} */
    const result = { ungrouped: 0, left: 0, failed: 0, done: [] };
    if (!supported(chrome)) { result.failed = created.length; return result; }
    for (const g of created) {
      let tabs;
      try { tabs = await chrome.tabs.query({ groupId: g.groupId }); } catch (_) { result.failed += 1; continue; }
      const mine = new Set(g.tabIds);
      const ids = tabs.filter((t) => mine.has(t.id) && t.groupId === g.groupId && (g.windowId === undefined || t.windowId === g.windowId)).map((t) => t.id);
      result.left += g.tabIds.length - ids.length;
      if (ids.length) {
        try { await chrome.tabs.ungroup(ids); result.ungrouped += ids.length; } catch (_) { result.failed += 1; continue; }
      }
      result.done.push(g.groupId);
    }
    return result;
  }

  function mount({ doc, chrome }) {
    const $ = (id) => doc.getElementById(id);
    const list = $("tt-list"), summary = $("tt-summary"), status = $("tt-status");
    const scanBtn = $("tt-scan"), applyBtn = $("tt-apply"), undoBtn = $("tt-undo");
    const scopeAll = $("tt-scope-all");
    const scopeRadios = doc.querySelectorAll('input[name="tt-scope"]');
    /** @type {any[]} */ let suggestions = [], /** @type {any[]} */ created = [];
    let busy = false;

    const allScope = () => !!scopeAll?.checked;
    const say = (text, error) => { status.textContent = text; if (error) status.setAttribute("data-error", ""); else status.removeAttribute("data-error"); };
    const selected = () => suggestions.filter((s) => s.input?.checked);
    const sync = () => {
      for (const r of scopeRadios) r.disabled = busy;
      scanBtn.disabled = busy || !supported(chrome);
      applyBtn.disabled = busy || !selected().length;
      undoBtn.disabled = busy || !created.length;
    };

    function render() {
      while (list.firstChild) list.removeChild(list.firstChild);
      for (const s of suggestions) {
        const li = doc.createElement("li");
        li.className = "tt-item";
        const label = doc.createElement("label");
        const input = doc.createElement("input");
        input.type = "checkbox";
        input.checked = true;
        input.addEventListener("change", sync);
        s.input = input;
        const name = doc.createElement("span");
        name.textContent = s.label + (s.windowLabel ? " · " + s.windowLabel : "") + " ";
        const count = doc.createElement("span");
        count.className = "tt-count";
        count.textContent = "탭 " + s.count + "개";
        label.appendChild(input); label.appendChild(name); label.appendChild(count);
        li.appendChild(label);
        const ul = doc.createElement("ul");
        ul.className = "tt-tabs";
        s.titles.slice(0, MAX_LISTED).forEach((t) => { const x = doc.createElement("li"); x.textContent = t; ul.appendChild(x); });
        if (s.titles.length > MAX_LISTED) { const x = doc.createElement("li"); x.textContent = "외 " + (s.titles.length - MAX_LISTED) + "개"; ul.appendChild(x); }
        li.appendChild(ul);
        list.appendChild(li);
      }
      summary.textContent = suggestions.length
        ? suggestions.length + "개 그룹 제안, 탭 " + suggestions.reduce((n, s) => n + s.count, 0) + "개. 만들 그룹을 고른 뒤 단추를 누르세요."
        : "묶을 만한 탭이 없습니다. 같은 사이트의 그룹 없는 일반 탭이 둘 이상 있어야 합니다.";
      sync();
    }

    async function scan() {
      if (!supported(chrome)) { suggestions = []; render(); return; }
      try {
        if (allScope()) {
          if (typeof chrome.windows?.getAll !== "function") { suggestions = []; say("이 환경에서는 모든 창을 확인할 수 없습니다.", true); render(); return; }
          let currentId;
          try { currentId = (await chrome.windows.getCurrent())?.id; } catch (_) { currentId = undefined; }
          suggestions = planWindows(await chrome.windows.getAll({ populate: true, windowTypes: ["normal"] }), currentId);
        } else {
          suggestions = plan(await chrome.tabs.query({ currentWindow: true }));
        }
      } catch (_) { suggestions = []; say("탭 목록을 읽지 못했습니다. 잠시 뒤 다시 시도하세요.", true); }
      render();
    }

    const guarded = async (fn) => { if (busy) return; busy = true; sync(); try { await fn(); } finally { busy = false; sync(); } };

    scanBtn.addEventListener("click", () => guarded(async () => { say(""); await scan(); }));
    // A scope change drops old proposals, then rescans in the new scope.
    for (const r of scopeRadios) r.addEventListener("change", () => guarded(async () => { suggestions = []; render(); say(""); await scan(); }));
    applyBtn.addEventListener("click", () => guarded(async () => {
      const chosen = selected();
      if (!chosen.length) return;
      const r = await apply(chrome, chosen);
      created = created.concat(r.created);
      const parts = [];
      if (r.created.length) parts.push("그룹 " + r.created.length + "개를 만들었습니다.");
      if (r.skipped.length) parts.push("탭이 바뀌어 건너뛴 제안 " + r.skipped.length + "개.");
      if (r.failed.length) parts.push("만들지 못한 그룹 " + r.failed.length + "개. 다시 눌러 남은 것만 시도할 수 있습니다.");
      const untitled = r.created.filter((g) => !g.titled).length;
      if (untitled) parts.push("이름을 붙이지 못한 그룹 " + untitled + "개.");
      say(parts.join(" ") || "만든 그룹이 없습니다.", !r.created.length);
      await scan();
    }));
    undoBtn.addEventListener("click", () => guarded(async () => {
      const r = await undo(chrome, created);
      const done = new Set(r.done);
      created = created.filter((g) => !done.has(g.groupId));
      const parts = ["그룹에서 탭 " + r.ungrouped + "개를 풀었습니다."];
      if (r.left) parts.push("그 뒤 옮겨졌거나 닫힌 탭 " + r.left + "개는 그대로 두었습니다.");
      if (r.failed) parts.push("되돌리지 못한 그룹 " + r.failed + "개가 있어 다시 시도할 수 있습니다.");
      say(parts.join(" "), !!r.failed);
      await scan();
    }));

    if (!supported(chrome)) say("이 환경에서는 탭 그룹 기능을 쓸 수 없어 제안을 만들 수 없습니다.", true);
    return guarded(scan);
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { plan, planWindows, apply, undo, hostOf, eligible, supported, mount };
  } else {
    const r = /** @type {any} */ (root);
    mount({ doc: r.document, chrome: r.chrome });
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
