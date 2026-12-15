// The conversation sidebar's browser tabs belong to the window containing this page. The side panel is not a
// tab: with opts.panel (and opts.windows) its own window is asked from chrome.windows.getCurrent, never from
// the last focused window.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const V = r.NaruAiView || (nodeRequire ? nodeRequire("./ai-view.js") : null);
  const { h, reconcile } = V || {};
  const { pickRecent, isNormalWindow } = r.NaruRecentTab || (nodeRequire ? nodeRequire("./recent-tab.js") : {}) || {};

  const EVENTS = ["onCreated", "onUpdated", "onRemoved", "onActivated", "onMoved", "onAttached", "onDetached", "onReplaced"];
  const CLOSED_PAGE_SIZE = 8;
  const CLOSED_FETCH_LIMIT = 25;
  const AGENT_GROUP_TITLE = "에이전트 탭"; // Same group the background agent creates (background.js).
  // Standard Chromium preset factors. Round only when painting the percent label.
  const ZOOM_FACTORS = [0.25, 1 / 3, 0.5, 2 / 3, 0.75, 0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2, 2.5, 3, 4, 5];
  const ZOOM_LEVELS = ZOOM_FACTORS.map((factor) => Math.round(factor * 100));
  const DESCENDING_ZOOM_FACTORS = [...ZOOM_FACTORS].reverse();
  // Tolerate floating-point noise when a preset is read back from Chromium.
  const ZOOM_EPSILON = 1e-6;
  function nextZoomFactor(factor, dir) {
    if (!Number.isFinite(factor) || factor <= 0) return null;
    return (dir > 0
      ? ZOOM_FACTORS.find((level) => level > factor + ZOOM_EPSILON)
      : DESCENDING_ZOOM_FACTORS.find((level) => level < factor - ZOOM_EPSILON)) ?? null;
  }

  // The public percent helper returns the same values as the display label.
  function nextZoomLevel(factor, dir) {
    const next = nextZoomFactor(factor, dir);
    return next === null ? null : Math.round(next * 100);
  }
  const setAttr =(node, name, value) => {
    if (node.getAttribute(name) !== value) node.setAttribute(name, value);
  };

  // A tab may only be reordered inside its own section: same pinned state and same tab group.
  const sectionOf = (tab) => (tab?.pinned === true ? "p" : "u") + ":" + (Number.isInteger(tab?.groupId) && tab.groupId >= 0 ? tab.groupId : -1);
  // Plans a drag reorder on a window's tab list (sorted by index). The destination index is the one
  // tabs.move expects, i.e. counted after the dragged tab has been removed. Pure: no browser calls.
  function planMove(list, sourceId, targetId, position) {
    const from = list.findIndex((tab) => tab.id === sourceId);
    const at = list.findIndex((tab) => tab.id === targetId);
    if (from === -1 || at === -1 || from === at) return { ok: false, reason: "missing" };
    if (position !== "before" && position !== "after") return { ok: false, reason: "position" };
    const section = sectionOf(list[from]);
    // Every tab between source and target (inclusive) must share the section, so no pin/group boundary is crossed.
    for (let i = Math.min(from, at); i <= Math.max(from, at); i += 1) {
      if (sectionOf(list[i]) !== section) return { ok: false, reason: "boundary" };
    }
    const slot = position === "before" ? at : at + 1; // Gap in the original list.
    if (slot === from || slot === from + 1) return { ok: true, noop: true, index: list[from].index };
    return { ok: true, noop: false, index: slot > from ? slot - 1 : slot };
  }
  const DRAG_TYPE = "application/x-naru-tab-reorder";

  function create(doc, tabs, opts) {
    const panel = opts.panel === true;
    const windows = opts.windows;
    if (typeof tabs?.query !== "function" || typeof tabs.update !== "function") return null;
    if (panel ? typeof windows?.getCurrent !== "function" : typeof tabs.getCurrent !== "function") return null;
    // Where this page lives: a tab page names its window through its own tab, a panel through its window.
    const locate = async () => {
      if (panel) {
        const own = await windows.getCurrent();
        return { windowId: own?.id, tabId: null };
      }
      const current = await tabs.getCurrent();
      return { windowId: current?.windowId, tabId: current?.id };
    };

    const title = h(doc, "h2", { cls: "ui-section-title", text: "브라우저 탭", attrs: { id: "shell-tabs-title" } });
    const add = opts.iconButton("plus", "새 브라우저 탭", "browser-tab-new", "ui-button--sm");
    add.hidden = typeof tabs.create !== "function";
    add.disabled = true;
    const last = h(doc, "button", {
      cls: "ui-button ui-button--sm shell-tab-last",
      text: "직전 탭으로 전환",
      attrs: { type: "button", "data-role": "browser-tab-last" },
    });
    last.disabled = true;
    // Compact multi-select: transient local checkbox state (never chrome.tabs.highlight) feeding one tabs.group call.
    const selectMode = h(doc, "button", {
      cls: "ui-button ui-button--sm shell-tab-select-mode",
      text: "탭 선택",
      attrs: { type: "button", "data-role": "browser-tab-select-mode", "aria-pressed": "false" },
    });
    const head = h(doc, "div", { cls: "shell-section shell-tabs-head" }, [title, add, last, selectMode]);
    const selectCount = h(doc, "span", { cls: "shell-tab-select-count", attrs: { "data-role": "browser-tab-select-count", role: "status" } });
    const selectName = h(doc, "input", {
      cls: "ui-input shell-tab-group-name",
      attrs: { type: "text", maxlength: "60", autocomplete: "off", placeholder: "그룹 이름 (선택)", "aria-label": "새 그룹 이름", "data-role": "browser-tab-select-name" },
    });
    const selectCommit = h(doc, "button", {
      cls: "ui-button ui-button--sm",
      text: "새 그룹으로 묶기",
      attrs: { type: "button", "data-role": "browser-tab-select-group" },
    });
    const selectCancel = h(doc, "button", {
      cls: "ui-button ui-button--sm",
      text: "취소",
      attrs: { type: "button", "data-role": "browser-tab-select-cancel" },
    });
    const selectBar = h(doc, "div", { cls: "shell-tab-select-bar", attrs: { "data-role": "browser-tab-select-bar", role: "group", "aria-label": "탭 선택" } }, [selectCount, selectName, selectCommit, selectCancel]);
    selectBar.hidden = true;
    const status = h(doc, "p", { cls: "shell-list-status", attrs: { "data-role": "browser-tab-status", role: "status" } });
    const list = h(doc, "ul", { cls: "shell-list shell-tab-list", attrs: { "data-role": "browser-tab-list", "aria-labelledby": "shell-tabs-title" } });
    // Recently closed regular tabs and windows (chrome.sessions). Optional: without the API nothing is added.
    const sessionsApi = opts.sessions;
    const canRestore = typeof sessionsApi?.getRecentlyClosed === "function" && typeof sessionsApi?.restore === "function";
    const closedTitle = h(doc, "h3", { cls: "ui-section-title", text: "최근에 닫은 항목", attrs: { id: "shell-closed-title" } });
    const closedStatus = h(doc, "p", { cls: "shell-list-status", attrs: { "data-role": "closed-status", role: "status" } });
    const closedList = h(doc, "ul", { cls: "shell-list shell-closed-list", attrs: { "data-role": "closed-list", "aria-labelledby": "shell-closed-title" } });
    const closedMore = h(doc, "button", {
      cls: "ui-button ui-button--sm shell-closed-more",
      text: "더 보기",
      attrs: { type: "button", "data-role": "closed-more" },
    });
    const closedBox = h(doc, "div", { cls: "shell-closed", attrs: { "data-role": "closed-section" } }, [closedTitle, closedStatus, closedList, closedMore]);
    closedBox.hidden = !canRestore;
    // Optional live preview of a tab the user picks in the browser's own share dialog (tab-preview.js).
    const previewMod = r.NaruTabPreview || (nodeRequire ? nodeRequire("./tab-preview.js") : null);
    const preview = previewMod?.create?.(doc, {}) || null;
    const el = h(doc, "section", { cls: "shell-tabs", attrs: { "data-role": "browser-tabs", "aria-labelledby": "shell-tabs-title" } }, [head, selectBar, status, list, closedBox, ...(preview ? [preview.el] : [])]);
    const sessionEvent = sessionsApi?.onChanged?.addListener && sessionsApi.onChanged.removeListener ? sessionsApi.onChanged : null;

    const events = EVENTS.map((name) => ({
      event: tabs[name],
      handler: name === "onAttached" || name === "onDetached" ? windowChanged : refresh,
    })).filter(({ event }) => event?.addListener && event?.removeListener);
    // Native tab groups are optional: opts.tabGroups is chrome.tabGroups. Every control below is conditional on
    // the calls it needs, and group data is read once per refresh (one query for the window), never per tab.
    const groupsApi = opts.tabGroups;
    const canGroup = typeof tabs.group === "function" && typeof groupsApi?.get === "function";
    const canNameGroups = typeof groupsApi?.update === "function";
    const canCreateGroup = canGroup && canNameGroups;
    const canUngroup = typeof tabs.ungroup === "function";
    const canListGroups = typeof groupsApi?.query === "function";
    const groupEvents = ["onCreated", "onUpdated", "onRemoved", "onMoved"].map((name) => ({
      event: groupsApi?.[name],
      handler: refresh,
    })).filter(({ event }) => event?.addListener && event?.removeListener);
    const entries = new Map();
    const closedEntries = new Map();
    let closedItems = [];
    let closedShown = CLOSED_PAGE_SIZE;
    let closedState = "loading";
    let closedGeneration = 0;
    let closedRestoring = false;
    closedMore.addEventListener("click", () => {
      if (!listening || closedMore.hidden) return;
      const nextIndex = closedShown;
      closedShown += CLOSED_PAGE_SIZE;
      paintClosed(nextIndex);
    });
    const pending = new Set();
    let groups = new Map();
    let actionNotice = "";
    let currentWindow = null;
    let currentTabId = null;
    let placementRevision = 0;
    let snapshot = [];
    let query = "";
    let state = "loading";
    let actionError = "";
    let actionId = 0;
    let generation = 0;
    let lifecycle = 0;
    let listening = false;
    let scheduled = false;
    // Internal tab drag: only ever set by a dragstart on one of this list's own grips.
    let drag = null;
    // Multi-select state: only while `selecting`; picked holds tab ids of selectWindow, in click order.
    let selecting = false;
    let selectWindow = null;
    let commitBusy = false;
    const picked = new Set();
    let cueItem = null;
    const clearCue = () => {
      if (cueItem) cueItem.removeAttribute("data-drop");
      cueItem = null;
    };
    const endDrag = () => { drag = null; clearCue(); };
    const isManaged = (tab) => inGroup(tab) && groups.get(tab.groupId)?.title === AGENT_GROUP_TITLE;
    // Reordering is offered for ordinary tabs of the whole (unfiltered) list only.
    const canDrag = (tab) => canMove && !query && !selecting && !tab.incognito && !pending.has(tab.id) && !isManaged(tab);
    const dropPosition = (event, item) => {
      const rect = item.getBoundingClientRect?.();
      if (!rect || !Number.isFinite(event?.clientY) || !(rect.height > 0)) return "before";
      return event.clientY < rect.top + rect.height / 2 ? "before" : "after";
    };

    const labelFor = (tab) => tab.title?.trim() || "제목 없는 탭";
    // A tab may only swap places with a neighbour of the same pinned state and tab group, so a move never
    // crosses the pinned boundary or pulls a tab into (or out of) a group.
    const neighborOf = (list, id, step) => {
      const at = list.findIndex((tab) => tab.id === id);
      const tab = list[at];
      const next = at === -1 ? undefined : list[at + step];
      if (!next || (tab.pinned === true) !== (next.pinned === true) || (tab.groupId ?? -1) !== (next.groupId ?? -1)) return null;
      return next;
    };
    const canZoom = typeof tabs.getZoom === "function" && typeof tabs.setZoom === "function";
    const zoomEvent = canZoom && tabs.onZoomChange?.addListener && tabs.onZoomChange.removeListener ? tabs.onZoomChange : null;
    const canMove = typeof tabs.move === "function";
    const canDuplicate = typeof tabs.duplicate === "function";
    const canDiscard = typeof tabs.discard === "function";
    const bookmarks = opts.bookmarks;
    const canBookmark = typeof bookmarks?.search === "function" && typeof bookmarks.create === "function" && typeof windows?.get === "function";
    // Keep the lookup and create together even when two rows show the same URL.
    let bookmarking = false;
    const bookmarkUrl = (tab) => {
      const value = tab?.url;
      if (tab?.incognito === true || typeof value !== "string" || !/^https?:\/\//i.test(value)) return "";
      try {
        const url = new URL(value);
        return url.username || url.password || /^https?:\/\/[^/?#]*@/i.test(value) ? "" : value;
      } catch { return ""; }
    };
    // Moving a tab to another window needs the native window calls; destinations are only listed on demand.
    const canMoveWindow = canMove && typeof windows?.getAll === "function" && typeof windows.get === "function" && typeof windows.create === "function";
    const MAX_WINDOW_LABEL = 40;
    // Ordinary, non-private windows other than the source; anything else is never offered.
    function normalizeWindows(found, sourceId) {
      const out = [];
      for (const win of Array.isArray(found) ? found : []) {
        if (!Number.isInteger(win?.id) || win.id === sourceId || win.incognito === true || win.type !== "normal") continue;
        const members = Array.isArray(win.tabs) ? win.tabs : [];
        const lead = members.find((member) => member?.active === true) || members[0];
        let name = lead?.title?.trim() || hostOf(lead?.url) || "";
        if (name.length > MAX_WINDOW_LABEL) name = name.slice(0, MAX_WINDOW_LABEL) + "…";
        out.push({ id: win.id, label: "창 " + win.id + (name ? ": " + name : "") + (members.length ? " (탭 " + members.length + "개)" : "") });
      }
      return out;
    }
    // Site permissions: Chromium's own settings page, opened for the bare http(s) origin only.
    const canSiteSettings = typeof tabs.create === "function" && typeof windows?.get === "function";
    const siteOrigin = (tab) => {
      if (!tab || tab.incognito === true) return "";
      try {
        const url = new URL(tab.url);
        if (url.protocol !== "http:" && url.protocol !== "https:") return "";
        return url.origin;
      } catch { return ""; }
    };
    const DISCARD_HINT = "선택하면 다시 불러오며 페이지에 입력한 내용은 사라질 수 있음";
    // Why a tab may not be paused right now ("" = it may). Judged on a tab object, never on list order.
    const discardBlock = (tab) => {
      if (!tab || !Number.isInteger(tab.id)) return "탭을 찾을 수 없음";
      if (tab.id === currentTabId) return "현재 보고 있는 탭";
      if (!/^https?:\/\//i.test(tab.url || "")) return "웹 페이지가 아닌 탭";
      if (tab.discarded === true) return "이미 일시중지됨";
      if (tab.active === true) return "활성 탭";
      if (tab.pinned === true) return "고정된 탭";
      if (tab.audible === true) return "소리가 나는 탭";
      if (tab.incognito === true) return "시크릿 탭";
      if (tab.autoDiscardable === false) return "일시중지할 수 없는 탭";
      return "";
    };

    const groupName = (groupId) => {
      if (!Number.isInteger(groupId) || groupId < 0) return "";
      return groups.get(groupId)?.title?.trim() || "이름 없는 그룹";
    };
    const inGroup = (tab) => Number.isInteger(tab?.groupId) && tab.groupId >= 0;

    /** @param {() => Promise<any>} action @param {string} failure @param {string | ((res: any) => string)} [success] */
    async function runAction(action, failure, success = "") {
      const id = ++actionId;
      actionError = "";
      actionNotice = "";
      paint();
      const before = lifecycle;
      try {
        const result = await action();
        const succFn = /** @type {any} */ (success);
        if (listening && lifecycle === before && id === actionId) actionNotice = typeof succFn === "function" ? succFn(result) : success;
      } catch {
        if (listening && lifecycle === before && id === actionId) {
          actionError = failure;
          paint();
        }
      }
      if (listening && lifecycle === before) refresh();
    }
    // ---- multi-tab selection ----
    // Ordinary tabs only: not pinned, not private, not in any group (so agent groups and existing groups stay untouched).
    const selectable = (tab) => !!tab && tab.pinned !== true && tab.incognito !== true && !inGroup(tab) && tab.windowId === selectWindow;
    const exitSelect = () => {
      selecting = false;
      selectWindow = null;
      picked.clear();
      selectName.value = "";
    };
    selectMode.addEventListener("click", () => {
      if (!canCreateGroup || !listening || currentWindow === null || selecting) return;
      selecting = true;
      selectWindow = currentWindow;
      picked.clear();
      actionError = "";
      actionNotice = "";
      paint();
    });
    const cancelSelect = () => {
      if (!selecting || commitBusy) return;
      exitSelect();
      paint();
      selectMode.focus();
    };
    selectCancel.addEventListener("click", cancelSelect);
    selectBar.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      event.preventDefault?.();
      event.stopPropagation?.();
      cancelSelect();
    });
    let selectComposing = false;
    selectName.addEventListener("compositionstart", () => { selectComposing = true; });
    selectName.addEventListener("compositionend", () => { selectComposing = false; });
    selectName.addEventListener("keydown", (event) => {
      if (selectComposing || event.isComposing || event.keyCode === 229 || event.key === "Process") return;
      if (event.key !== "Enter") return;
      event.preventDefault?.();
      selectCommit.click?.();
    });
    list.addEventListener("keydown", (event) => {
      if (event.isComposing || event.keyCode === 229) return;
      if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
      const target = event.target;
      const rowButtons = [];
      for (const li of Array.from(list.children || [])) {
        for (const kid of Array.from(li.children || [])) {
          if (kid && kid.tagName === "BUTTON" && kid.getAttribute?.("data-role") === "browser-tab-select") {
            rowButtons.push(kid);
            break;
          }
        }
      }
      if (rowButtons.length === 0) return;
      const idx = rowButtons.indexOf(target);
      if (idx < 0) return;
      event.preventDefault?.();
      let nextIdx = idx;
      if (event.key === "ArrowDown") nextIdx = (idx + 1) % rowButtons.length;
      else if (event.key === "ArrowUp") nextIdx = (idx - 1 + rowButtons.length) % rowButtons.length;
      else if (event.key === "Home") nextIdx = 0;
      else if (event.key === "End") nextIdx = rowButtons.length - 1;
      const next = rowButtons[nextIdx];
      next?.focus?.();
      next?.scrollIntoView?.({ block: "nearest" });
    });
    function togglePick(id, on) {
      if (!selecting || commitBusy) return;
      const tab = snapshot.find((item) => item.id === id);
      if (!selectable(tab)) { paint(); return; }
      const want = on === undefined ? !picked.has(id) : on;
      if (want) picked.add(id); else picked.delete(id);
      paint();
    }
    selectCommit.addEventListener("click", () => {
      if (!listening || !selecting || commitBusy || currentWindow === null || currentWindow !== selectWindow) return;
      if (picked.size < 2) {
        actionNotice = "";
        actionError = "묶을 탭을 2개 이상 선택해 주세요.";
        paint();
        return;
      }
      const ids = [...picked];
      const windowId = selectWindow;
      const placement = placementRevision;
      const before = lifecycle;
      const name = selectName.value.trim();
      commitBusy = true;
      return runAction(async () => {
        try {
          const current = await locate();
          const fresh = (await tabs.query({ windowId })).filter((tab) => Number.isInteger(tab.id));
          if (!listening || lifecycle !== before) return "";
          if (placement !== placementRevision || current?.windowId !== windowId) throw new Error("Tab window changed");
          // Only tabs that are still live, ordinary and ungrouped in this window count; keep the window's own order.
          const live = fresh
            .filter((tab) => ids.includes(tab.id) && tab.windowId === windowId && tab.pinned !== true && tab.incognito !== true && !inGroup(tab))
            .sort((a, b) => a.index - b.index);
          if (live.length !== ids.length) {
            // Something changed under us: nothing is grouped; keep the still-valid picks so the user can look again.
            const keep = new Set(live.map((tab) => tab.id));
            for (const id of [...picked]) if (!keep.has(id)) picked.delete(id);
            return "선택한 탭이 바뀌어 묶지 않았습니다. 남은 선택을 확인해 주세요.";
          }
          const groupId = await tabs.group({ tabIds: live.map((tab) => tab.id), createProperties: { windowId } });
          if (!Number.isInteger(groupId)) throw new Error("No group id");
          let message = "탭 " + live.length + "개를 새 그룹으로 묶었습니다.";
          if (name) {
            try {
              await groupsApi.update(groupId, { title: name });
              message = "탭 " + live.length + "개를 새 그룹 \"" + name + "\"(으)로 묶었습니다.";
            } catch {
              message = "탭 " + live.length + "개를 묶었지만 그룹 이름을 정하지 못했습니다.";
            }
          }
          exitSelect();
          return message;
        } finally {
          commitBusy = false;
        }
      }, "탭을 그룹으로 묶지 못했습니다. 탭이 닫히거나 바뀌었을 수 있습니다.", (message) => message);
    });

    add.addEventListener("click", () => {
      if (!listening || currentWindow === null || add.hidden) return;
      return runAction(() => tabs.create({ windowId: currentWindow }), "새 탭을 열지 못했습니다.");
    });

    // Switches to the most recently used other tab. Judged on a fresh query of this window at click time.
    let lastBusy = false;
    last.addEventListener("click", () => {
      if (!listening || currentWindow === null || last.disabled || lastBusy) return;
      lastBusy = true;
      const windowId = currentWindow;
      const placement = placementRevision;
      const before = lifecycle;
      return runAction(async () => {
        try {
          const current = await locate();
          const win = typeof windows?.get === "function" ? await windows.get(windowId) : null;
          const fresh = await tabs.query({ windowId });
          if (!listening || lifecycle !== before) return "";
          if (placement !== placementRevision || current?.windowId !== windowId) return "창이 바뀌어 전환하지 않았습니다.";
          if (win && !isNormalWindow(win)) return "일반 창에서만 전환할 수 있습니다.";
          const pick = pickRecent(fresh.filter((tab) => tab.windowId === windowId), current.tabId, pending);
          if (!pick.tab) return pick.reason === "unavailable" ? "이 브라우저에서는 최근 사용 시간을 알 수 없습니다." : "전환할 직전 탭이 없습니다.";
          await tabs.update(pick.tab.id, { active: true });
          return "직전 탭으로 전환했습니다.";
        } finally {
          lastBusy = false;
        }
      }, "직전 탭으로 전환하지 못했습니다.", (message) => message);
    });

    function windowChanged(id) {
      if (id === currentTabId || entries.has(id) || pending.has(id)) placementRevision += 1;
      refresh();
    }

    function actOnTab(id, action, failure, success) {
      if (!listening || currentWindow === null || !entries.has(id) || pending.has(id)) return;
      const windowId = currentWindow;
      const placement = placementRevision;
      const before = lifecycle;
      const readTarget = async () => {
        const current = await locate();
        const target = typeof tabs.get === "function"
          ? await tabs.get(id)
          : (await tabs.query({ windowId })).find((tab) => tab.id === id);
        // Tab IDs survive moves. Recheck both tabs and any detach/attach notifications received
        // since the click before applying a tab action.
        if (!listening || lifecycle !== before) return null;
        if (placement !== placementRevision || current?.windowId !== windowId || target?.windowId !== windowId) {
          throw new Error("Tab window changed");
        }
        return target;
      };
      pending.add(id);
      return runAction(async () => {
        try {
          const target = await readTarget();
          if (target) return await action(target, readTarget);
        } finally {
          pending.delete(id);
        }
      }, failure, success);
    }

    // A group is trusted only if Chrome still says it is in this window right now.
    async function freshGroup(groupId, windowId) {
      const group = await groupsApi.get(groupId);
      if (!group || group.windowId !== windowId) throw new Error("Group window changed");
      // The agent's own group is driven by the browser agent; this menu only handles ordinary groups.
      if (group.title === AGENT_GROUP_TITLE) throw new Error("Agent-managed group");
      return group;
    }

    // Undo only what this action created: the new group, and only while it still holds just this tab.
    async function discardNewGroup(groupId, tabId) {
      try {
        if (typeof tabs.query !== "function") return;
        const members = await tabs.query({ groupId });
        if (members.length === 1 && members[0].id === tabId) await tabs.ungroup(tabId);
      } catch { /* The group is already gone or changed; nothing of ours is left to undo. */ }
    }

    function otherPane(source, all) {
      if (!Number.isInteger(source?.splitViewId) || source.splitViewId < 0 || source.incognito) return null;
      const pair = all.filter(tab => tab.splitViewId === source.splitViewId && tab.windowId === source.windowId && !tab.incognito && Number.isInteger(tab.id));
      return pair.length === 2 && pair.some(tab => tab.id === source.id) ? pair.find(tab => tab.id !== source.id) : null;
    }

    function makeEntry(id) {
      const row = opts.listRow("globe", "", "browser-tab-select");
      row.el.addEventListener("click", () => {
        if (selecting) return togglePick(id); // Selecting never navigates.
        return actOnTab(id, () => tabs.update(id, { active: true }), "탭을 전환하지 못했습니다.");
      });
      const check = h(doc, "input", { attrs: { type: "checkbox", "data-role": "browser-tab-select-check" } });
      check.hidden = true;
      check.addEventListener("change", () => togglePick(id, check.checked === true));
      const pin = h(doc, "button", {
        cls: "ui-button ui-button--sm shell-tab-pin",
        text: "고정",
        attrs: { type: "button", "data-role": "browser-tab-pin" },
      });
      pin.addEventListener("click", () => {
        const desired = pin.getAttribute("aria-pressed") !== "true";
        return actOnTab(id, (tab) => {
          if ((tab.pinned === true) !== desired) return tabs.update(id, { pinned: desired });
        }, "탭 고정을 변경하지 못했습니다.");
      });
      const close = opts.iconButton("close", "탭 닫기", "browser-tab-close", "ui-button--sm");
      close.hidden = typeof tabs.remove !== "function";
      close.addEventListener("click", () => {
        if (close.hidden) return;
        return actOnTab(id, () => tabs.remove(id), "탭을 닫지 못했습니다.");
      });
      const menuId = "shell-tab-actions-" + id + "-" + (panel ? "panel" : "page");
      const toggle = h(doc, "button", {
        cls: "ui-button ui-button--sm shell-tab-more",
        text: "작업",
        attrs: { type: "button", "data-role": "browser-tab-actions", "aria-expanded": "false", "aria-controls": menuId },
      });
      const actionButton = (role, text) => h(doc, "button", {
        cls: "ui-button ui-button--sm",
        text,
        attrs: { type: "button", "data-role": role },
      });
      const mute = actionButton("browser-tab-mute", "음소거");
      mute.addEventListener("click", () => {
        if (mute.hidden) return;
        const desired = mute.getAttribute("aria-pressed") !== "true";
        return actOnTab(id, (tab) => {
          if (typeof tab.mutedInfo?.muted !== "boolean") throw new Error("Tab audio state unavailable");
          if (tab.mutedInfo.muted !== desired) return tabs.update(id, { muted: desired });
        }, "탭 소리 설정을 바꾸지 못했습니다.");
      });
      const duplicate = actionButton("browser-tab-duplicate", "복제");
      duplicate.hidden = !canDuplicate;
      duplicate.addEventListener("click", () => actOnTab(id, async (tab) => {
        const copy = await tabs.duplicate(id);
        if (copy && Number.isInteger(copy.windowId) && copy.windowId !== tab.windowId) throw new Error("Tab window changed");
      }, "탭을 복제하지 못했습니다."));
      const bookmark = actionButton("browser-tab-bookmark", "북마크에 추가");
      bookmark.hidden = !canBookmark;
      bookmark.addEventListener("click", async () => {
        if (bookmark.hidden || bookmark.disabled || bookmarking) return;
        bookmarking = true;
        try {
          await actOnTab(id, async (tab, readTarget) => {
            const url = bookmarkUrl(tab);
            if (!url || tab.id !== id) throw new Error("Tab cannot be bookmarked");
            const win = await windows.get(tab.windowId);
            if (win?.id !== tab.windowId || !isNormalWindow(win)) throw new Error("Window not ordinary");
            const matches = await bookmarks.search({ url });
            const fresh = await readTarget();
            if (!fresh) return;
            if (fresh.id !== id || bookmarkUrl(fresh) !== url) throw new Error("Tab changed");
            if (matches.some((node) => node.url === url)) return "이미 북마크에 저장되어 있습니다.";
            await bookmarks.create({ title: fresh.title?.trim() ? fresh.title : url, url });
            return "북마크에 추가했습니다.";
          }, "북마크에 추가하지 못했습니다.", (message) => message);
        } finally {
          bookmarking = false;
        }
      });
      const splitPeer = actionButton("browser-tab-split-peer", "맞은편 탭으로 전환");
      splitPeer.hidden = true;
      splitPeer.addEventListener("click", () => {
        if (splitPeer.hidden) return;
        const expected = splitPeer.getAttribute("data-peer");
        return actOnTab(id, async tab => {
          const neighbors = await tabs.query({windowId: tab.windowId});
          const peer = otherPane(neighbors.find(item => item.id === tab.id), neighbors);
          if (!peer || String(peer.id) !== expected) throw new Error("Split view changed");
          await tabs.update(peer.id, {active: true});
        }, "분할 보기가 바뀌어 맞은편 탭으로 전환하지 못했습니다.");
      });
      const siteButton = actionButton("browser-tab-site-settings", "사이트 권한");
      siteButton.hidden = !canSiteSettings;
      siteButton.addEventListener("click", () => {
        if (siteButton.disabled || siteButton.hidden) return;
        return actOnTab(id, async (tab) => {
          // Judge the tab's newest URL and its window now; the source tab itself is never navigated.
          const origin = siteOrigin(tab);
          if (!origin) throw new Error("No site origin");
          const win = await windows.get(tab.windowId);
          if (!win || win.incognito === true || !isNormalWindow(win)) throw new Error("Window not ordinary");
          if (!listening || currentWindow !== tab.windowId) throw new Error("Window changed");
          await tabs.create({
            windowId: tab.windowId,
            active: true,
            url: "chrome://settings/content/siteDetails?site=" + encodeURIComponent(origin),
          });
          return "사이트 권한 설정을 새 탭에서 열었습니다.";
        }, "사이트 권한을 열지 못했습니다.", (message) => message);
      });
      const moveButton = (role, text, step, failure) => {
        const button = actionButton(role, text);
        button.hidden = !canMove;
        button.addEventListener("click", () => actOnTab(id, async (tab) => {
          const windowId = tab.windowId;
          const list = (await tabs.query({ windowId })).filter((item) => Number.isInteger(item.id)).sort((a, b) => a.index - b.index);
          const next = neighborOf(list, id, step);
          if (!next) throw new Error("No move target");
          await tabs.move(id, { windowId, index: next.index });
        }, failure));
        return button;
      };
      const up = moveButton("browser-tab-move-up", "앞으로", -1, "탭을 앞으로 옮기지 못했습니다.");
      const down = moveButton("browser-tab-move-down", "뒤로", 1, "탭을 뒤로 옮기지 못했습니다.");
      // Native zoom of this tab: read only when the menu opens or the tab's zoom changes, never per list refresh.
      const zoomValue = h(doc, "span", { cls: "shell-tab-zoom-value", attrs: { "data-role": "browser-tab-zoom-value", role: "status" } });
      const zoomOut = actionButton("browser-tab-zoom-out", "축소");
      const zoomIn = actionButton("browser-tab-zoom-in", "확대");
      const zoomReset = actionButton("browser-tab-zoom-reset", "기본");
      for (const control of [zoomValue, zoomOut, zoomIn, zoomReset]) control.hidden = !canZoom;
      zoomOut.addEventListener("click", () => stepZoom(entry, id, -1));
      zoomIn.addEventListener("click", () => stepZoom(entry, id, 1));
      zoomReset.addEventListener("click", () => stepZoom(entry, id, 0));
      const discard = actionButton("browser-tab-discard", "일시중지");
      const discardState = h(doc, "span", { cls: "shell-tab-discard-state", attrs: { "data-role": "browser-tab-discard-state", role: "status" } });
      discard.hidden = !canDiscard;
      discardState.hidden = true;
      discard.addEventListener("click", () => {
        if (discard.disabled || discard.hidden) return;
        return actOnTab(id, async (tab) => {
          // Fresh native state decides; only this exact tab id is ever passed to Chromium.
          if (tab.id !== id || discardBlock(tab)) throw new Error("Tab cannot be paused");
          await tabs.discard(id);
        }, "탭을 일시중지하지 못했습니다.", "탭을 일시중지했습니다. 선택하면 다시 불러옵니다.");
      });
      // Move to another window: the destination list is read only when the user opens this panel.
      const moveOpen = actionButton("browser-tab-move-window", "다른 창으로 이동");
      const moveSelect = h(doc, "select", { cls: "ui-input shell-tab-window-select", attrs: { "data-role": "browser-tab-window-select" } });
      const moveGo = actionButton("browser-tab-window-go", "이동");
      const moveState = h(doc, "span", { cls: "shell-tab-window-state", attrs: { "data-role": "browser-tab-window-state", role: "status" } });
      for (const control of [moveOpen, moveSelect, moveGo, moveState]) control.hidden = !canMoveWindow;
      moveSelect.hidden = true;
      moveGo.hidden = true;
      moveOpen.addEventListener("click", () => {
        if (moveOpen.disabled || moveOpen.hidden) return;
        if (entry.move.open) { closeMove(entry); paint(); } else loadDestinations(entry, id);
      });
      moveGo.addEventListener("click", () => {
        const target = moveSelect.value;
        if (moveGo.disabled || moveGo.hidden) return;
        if (target === "") {
          actionNotice = "";
          actionError = "이동할 창을 선택해 주세요.";
          paint();
          moveSelect.focus();
          return;
        }
        return actOnTab(id, async (tab) => {
          if (tab.incognito === true) throw new Error("Private tab");
          if (inGroup(tab) && groups.get(tab.groupId)?.title === AGENT_GROUP_TITLE) throw new Error("Agent-managed group");
          const source = await windows.get(tab.windowId);
          if (!source || source.id !== tab.windowId || source.incognito === true || source.type !== "normal") throw new Error("Source window not ordinary");
          const destId = target === "new" ? null : Number(target);
          if (destId !== null) {
            if (!Number.isInteger(destId) || destId === tab.windowId) throw new Error("Bad destination");
            const dest = await windows.get(destId);
            if (!dest || dest.id !== destId || dest.incognito === true || dest.type !== "normal") throw new Error("Destination not ordinary");
          }
          // The source tab can be dragged away while the native window reads are outstanding.
          const members = await tabs.query({ windowId: tab.windowId });
          if (!members.some(item => item.id === id && !item.incognito) || !listening || currentWindow !== tab.windowId) throw new Error("Source window changed");
          if (destId === null) {
            const created = await windows.create({ tabId: id });
            if (!created || !Number.isInteger(created.id)) throw new Error("No window created");
            closeMove(entry);
            return "새 창으로 옮겼습니다.";
          }
          const moved = await tabs.move(id, { windowId: destId, index: -1 });
          const result = Array.isArray(moved) ? moved[0] : moved;
          if (result && Number.isInteger(result.windowId) && result.windowId !== destId) throw new Error("Tab landed elsewhere");
          closeMove(entry);
          return "선택한 창으로 옮겼습니다.";
        }, "탭을 다른 창으로 옮기지 못했습니다. 창이 닫혔거나 바뀌었을 수 있습니다.", (message) => message);
      });
      // Native tab group controls. The name field is one shared draft: it names a new group or renames the
      // current one, and a refresh never overwrites what the user has typed.
      const groupLabel = h(doc, "span", { cls: "shell-tab-group-label", attrs: { "data-role": "browser-tab-group-label" } });
      const nameInput = h(doc, "input", {
        cls: "ui-input shell-tab-group-name",
        attrs: { type: "text", maxlength: "60", autocomplete: "off", placeholder: "그룹 이름", "data-role": "browser-tab-group-name" },
      });
      const groupCreate = actionButton("browser-tab-group-create", "새 그룹");
      const groupRename = actionButton("browser-tab-group-rename", "그룹 이름 변경");
      const groupSelect = h(doc, "select", { cls: "ui-input shell-tab-group-select", attrs: { "data-role": "browser-tab-group-select" } });
      const groupJoin = actionButton("browser-tab-group-join", "그룹으로 이동");
      const groupCollapse = actionButton("browser-tab-group-collapse", "그룹 접기");
      const ungroup = actionButton("browser-tab-ungroup", "그룹에서 빼기");
      groupCreate.hidden = !canCreateGroup;
      groupRename.hidden = !canNameGroups;
      groupSelect.hidden = !canGroup || !canListGroups;
      groupJoin.hidden = groupSelect.hidden;
      groupCollapse.hidden = !canNameGroups;
      ungroup.hidden = !canUngroup;
      nameInput.hidden = !canNameGroups;
      groupLabel.hidden = !canListGroups;
      const groupControls = [groupLabel, nameInput, groupCreate, groupRename, groupSelect, groupJoin, groupCollapse, ungroup];
      const entry = { item: null, main: row.el, title: row.text, pin, close, toggle, mute, menu: null, duplicate, bookmark, splitPeer, siteButton, up, down, open: false, nameDirty: false, optionKey: null, groupId: -1, zoomValue, zoomOut, zoomIn, zoomReset, zoom: { state: "idle", factor: null, note: "" }, zoomSeq: 0, zoomBusy: false, zoomUrl: null, url: undefined, discard, discardState, moveOpen, moveSelect, moveGo, moveState, move: { open: false, state: "idle", items: [], seq: 0, key: null } };
      nameInput.addEventListener("input", () => { entry.nameDirty = true; });
      nameInput.addEventListener("keydown", (event) => {
        if (event.key !== "Enter") return;
        event.preventDefault?.();
        (entry.groupId >= 0 ? groupRename : groupCreate).click?.();
      });
      const needName = () => {
        const name = nameInput.value.trim();
        if (name) return name;
        actionNotice = "";
        actionError = "그룹 이름을 입력해 주세요.";
        paint();
        nameInput.focus();
        return "";
      };
      groupCreate.addEventListener("click", () => {
        const name = needName();
        if (!name) return;
        return actOnTab(id, async (tab) => {
          if (tab.pinned === true || inGroup(tab)) throw new Error("Tab cannot start a group");
          const groupId = await tabs.group({ tabIds: [id], createProperties: { windowId: tab.windowId } });
          if (!Number.isInteger(groupId)) throw new Error("No group id");
          try {
            await groupsApi.update(groupId, { title: name });
          } catch (error) {
            await discardNewGroup(groupId, id);
            throw error;
          }
          entry.nameDirty = false;
        }, "그룹을 만들지 못했습니다.", "새 그룹 \"" + name + "\"에 탭을 넣었습니다.");
      });
      groupRename.addEventListener("click", () => {
        const name = needName();
        if (!name) return;
        return actOnTab(id, async (tab) => {
          if (!inGroup(tab)) throw new Error("Tab has no group");
          await freshGroup(tab.groupId, tab.windowId);
          await groupsApi.update(tab.groupId, { title: name });
          entry.nameDirty = false;
        }, "그룹 이름을 바꾸지 못했습니다.", "그룹 이름을 \"" + name + "\"(으)로 바꿨습니다.");
      });
      groupJoin.addEventListener("click", () => {
        const target = Number(groupSelect.value);
        if (groupSelect.value === "" || !Number.isInteger(target)) {
          actionNotice = "";
          actionError = "이동할 그룹을 선택해 주세요.";
          paint();
          groupSelect.focus();
          return;
        }
        return actOnTab(id, async (tab) => {
          if (tab.pinned === true) throw new Error("Pinned tab");
          if (tab.groupId === target) return;
          // The group may have moved to another window or vanished since the list was drawn.
          await freshGroup(target, tab.windowId);
          await tabs.group({ tabIds: [id], groupId: target });
        }, "탭을 그룹으로 옮기지 못했습니다.", "탭을 그룹으로 옮겼습니다.");
      });
      ungroup.addEventListener("click", () => actOnTab(id, async (tab) => {
        if (!inGroup(tab)) return;
        if (canGroup) await freshGroup(tab.groupId, tab.windowId);
        await tabs.ungroup(id);
      }, "탭을 그룹에서 빼지 못했습니다.", "탭을 그룹에서 뺐습니다."));
      groupCollapse.addEventListener("click", () => actOnTab(id, async (tab) => {
        if (!inGroup(tab)) throw new Error("Tab has no group");
        const group = await freshGroup(tab.groupId, tab.windowId);
        if (!group.collapsed) {
          // Collapsing hides its tabs; never hide the tab the user (or this page) is on.
          const members = (await tabs.query({ windowId: tab.windowId })).filter((item) => item.groupId === tab.groupId);
          if (members.some((item) => item.active === true || item.id === currentTabId)) throw new Error("Group holds the active tab");
        }
        await groupsApi.update(tab.groupId, { collapsed: !group.collapsed });
      }, "그룹을 접거나 펼치지 못했습니다.", "그룹 접힘 상태를 바꿨습니다."));
      const menu = h(doc, "div", {
        cls: "shell-tab-actions",
        attrs: { id: menuId, role: "group", "data-role": "browser-tab-action-menu" },
      }, [duplicate, bookmark, splitPeer, siteButton, mute, up, down, moveOpen, moveSelect, moveGo, moveState, discard, discardState, zoomValue, zoomOut, zoomIn, zoomReset, ...groupControls]);
      menu.hidden = true;
      entry.menu = menu;
      Object.assign(entry, { groupLabel, nameInput, groupCreate, groupRename, groupSelect, groupJoin, groupCollapse, ungroup });
      const setOpen = (open) => {
        entry.open = open;
        toggle.setAttribute("aria-expanded", String(open));
        menu.hidden = !open;
        if (!open) closeMove(entry);
        if (!canZoom) return;
        if (open) readZoom(entry, id);
        else entry.zoomSeq += 1; // A read still in flight is no longer wanted.
      };
      toggle.addEventListener("click", () => setOpen(!entry.open));
      // Drag grip: pointer-only; the "앞으로/뒤로" actions in the menu stay the accessible way to reorder.
      const grip = h(doc, "span", {
        cls: "shell-tab-grip",
        text: "⋮⋮",
        attrs: { "data-role": "browser-tab-drag", draggable: "true", "aria-hidden": "true" },
      });
      grip.hidden = !canMove;
      const item = h(doc, "li", { attrs: { "data-tab-id": String(id) } }, [row.el, pin, toggle, close, menu, grip, check]);
      entry.check = check;
      grip.addEventListener("dragstart", (event) => {
        const tab = snapshot.find((candidate) => candidate.id === id);
        if (!listening || currentWindow === null || !tab || entries.get(id) !== entry || tab.windowId !== currentWindow || !canDrag(tab)) {
          event.preventDefault?.();
          return;
        }
        drag = { id, windowId: currentWindow, index: tab.index, section: sectionOf(tab), placement: placementRevision, lifecycle };
        const transfer = event.dataTransfer;
        if (transfer) {
          transfer.effectAllowed = "move";
          // Only an opaque marker; never the title or URL.
          try { transfer.setData(DRAG_TYPE, "tab"); } catch { /* Marker is optional. */ }
          try { transfer.setDragImage?.(item, 0, 0); } catch { /* Default image is fine. */ }
        }
      });
      grip.addEventListener("dragend", endDrag);
      item.addEventListener("dragover", (event) => {
        if (!drag || !listening || drag.lifecycle !== lifecycle || drag.id === id) { clearCue(); return; }
        const position = dropPosition(event, item);
        const plan = planMove(snapshot, drag.id, id, position);
        const source = snapshot.find((tab) => tab.id === drag.id);
        const target = snapshot.find((tab) => tab.id === id);
        if (!plan.ok || plan.noop || !source || !target || target.incognito || isManaged(target) || target.windowId !== drag.windowId) {
          clearCue();
          if (event.dataTransfer) event.dataTransfer.dropEffect = "none";
          return;
        }
        event.preventDefault?.();
        if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
        if (cueItem !== item) clearCue();
        cueItem = item;
        setAttr(item, "data-drop", position);
      });
      item.addEventListener("dragleave", (event) => {
        if (cueItem === item && !(event.relatedTarget && item.contains(event.relatedTarget))) clearCue();
      });
      item.addEventListener("drop", (event) => {
        const started = drag;
        const position = dropPosition(event, item);
        endDrag();
        if (!started) return; // Not ours (page, file, URL): nothing to do.
        event.preventDefault?.();
        event.stopPropagation?.();
        if (started.id === id) return;
        return actOnTab(started.id, async (tab) => {
          if (started.lifecycle !== lifecycle || started.placement !== placementRevision || started.windowId !== tab.windowId) throw new Error("Drag is stale");
          // Judge on fresh native state: the tabs may have moved, closed or changed section since the drag began.
          const list = (await tabs.query({ windowId: tab.windowId })).filter((item) => Number.isInteger(item.id)).sort((a, b) => a.index - b.index);
          const source = list.find((item) => item.id === started.id);
          const target = list.find((item) => item.id === id);
          if (!source || !target || source.index !== started.index || sectionOf(source) !== started.section) throw new Error("Tab moved");
          if (source.incognito || target.incognito || isManaged(source) || isManaged(target)) throw new Error("Agent-managed group");
          const plan = planMove(list, started.id, id, position);
          if (!plan.ok) throw new Error("Move not allowed: " + plan.reason);
          if (plan.noop) return;
          await tabs.move(started.id, { windowId: tab.windowId, index: plan.index });
        }, "탭을 옮기지 못했습니다. 탭이 닫히거나 바뀌었을 수 있습니다.");
      });
      item.addEventListener("keydown", (event) => {
        if (event.key !== "Escape" || !entry.open) return;
        setOpen(false);
        toggle.focus();
        event.preventDefault?.();
        event.stopPropagation?.();
      });
      entry.item = item;
      entry.grip = grip;
      return entry;
    }

    // ---- move to another window ----
    function closeMove(entry) {
      entry.move.seq += 1; // A destination read still in flight is no longer wanted.
      entry.move.open = false;
      entry.move.state = "idle";
      entry.move.items = [];
    }

    async function loadDestinations(entry, id) {
      if (!canMoveWindow || !listening || currentWindow === null) return;
      const seq = ++entry.move.seq;
      const before = lifecycle;
      const source = currentWindow;
      entry.move.open = true;
      entry.move.state = "loading";
      entry.move.items = [];
      paint();
      const stale = () => !listening || lifecycle !== before || entry.move.seq !== seq || entries.get(id) !== entry;
      try {
        const found = await windows.getAll({ populate: true, windowTypes: ["normal"] });
        if (stale()) return;
        entry.move.items = normalizeWindows(found, source);
        entry.move.state = "ready";
      } catch {
        if (stale()) return;
        entry.move.items = [];
        entry.move.state = "error";
      }
      paint();
    }

    // Why a tab may not leave this window right now ("" = it may). Re-judged natively when the move is made.
    const moveBlock = (tab) => {
      if (tab.incognito === true) return "시크릿 탭";
      if (inGroup(tab) && groups.get(tab.groupId)?.title === AGENT_GROUP_TITLE) return "에이전트가 관리하는 그룹";
      return "";
    };

    // Returns the move controls that are unavailable (they cannot keep focus).
    function paintMove(entry, tab, label) {
      if (!canMoveWindow) return [];
      const why = moveBlock(tab);
      const { open, state, items } = entry.move;
      const unavailable = [];
      entry.moveOpen.disabled = why !== "";
      setAttr(entry.moveOpen, "aria-label", "탭을 다른 창으로 이동: " + label);
      setAttr(entry.moveOpen, "title", why ? "탭을 다른 창으로 이동: " + label + " (" + why + ")" : "탭을 다른 창으로 이동: " + label);
      setAttr(entry.moveOpen, "aria-expanded", String(open && !why));
      if (why) {
        if (open) closeMove(entry);
        unavailable.push(entry.moveOpen);
      }
      const showing = entry.move.open && !why;
      const ready = showing && state === "ready";
      entry.moveSelect.hidden = !ready;
      entry.moveGo.hidden = !ready;
      const key = ready ? items.map((item) => item.id + "\u0000" + item.label).join("\u0001") : null;
      if (ready && entry.move.key !== key) {
        const chosen = entry.moveSelect.value;
        entry.move.key = key;
        const options = [h(doc, "option", { text: "창 선택", props: { value: "" } }), h(doc, "option", { text: "새 창", props: { value: "new" } })];
        for (const item of items) options.push(h(doc, "option", { text: item.label, props: { value: String(item.id) } }));
        reconcile(entry.moveSelect, options);
        entry.moveSelect.value = chosen === "new" || items.some((item) => String(item.id) === chosen) ? chosen : "";
      } else if (!ready) entry.move.key = null;
      setAttr(entry.moveSelect, "aria-label", "이동할 창: " + label);
      setAttr(entry.moveGo, "aria-label", "선택한 창으로 탭 이동: " + label);
      setAttr(entry.moveGo, "title", "선택한 창으로 탭 이동: " + label);
      const text = !showing ? "" : state === "loading" ? "창 목록을 불러오는 중입니다."
        : state === "error" ? "창 목록을 불러오지 못했습니다."
          : items.length ? "" : "다른 일반 창이 없습니다. 새 창으로 옮길 수 있습니다.";
      if (entry.moveState.textContent !== text) entry.moveState.textContent = text;
      entry.moveState.hidden = !canMoveWindow || !text;
      return unavailable;
    }

    // ---- native zoom ----
    const zoomStale = (entry, id, seq, before) => !listening || lifecycle !== before || entry.zoomSeq !== seq || entries.get(id) !== entry;

    async function readZoom(entry, id, note = "") {
      if (!canZoom || !listening) return;
      const seq = ++entry.zoomSeq;
      const before = lifecycle;
      entry.zoomUrl = entry.url;
      entry.zoom = { state: "loading", factor: null, note: "" };
      paint();
      try {
        const factor = await tabs.getZoom(id);
        if (zoomStale(entry, id, seq, before)) return;
        if (typeof factor !== "number" || !Number.isFinite(factor) || factor <= 0) throw new Error("No zoom factor");
        entry.zoom = { state: "ready", factor, note };
      } catch {
        if (zoomStale(entry, id, seq, before)) return;
        entry.zoom = { state: "error", factor: null, note: "" };
      }
      paint();
    }

    // dir: 1 zoom in, -1 zoom out, 0 reset to the site default (factor 0), then show what Chromium reports.
    async function stepZoom(entry, id, dir) {
      if (!listening || entry.zoomBusy || entry.zoom.state !== "ready" || entries.get(id) !== entry) return;
      const factor = dir === 0 ? 0 : nextZoomFactor(entry.zoom.factor, dir);
      if (factor === null) return;
      const before = lifecycle;
      entry.zoomBusy = true;
      let note = "";
      try {
        await tabs.setZoom(id, factor);
      } catch {
        note = "변경하지 못했습니다";
      }
      entry.zoomBusy = false;
      if (!listening || lifecycle !== before || entries.get(id) !== entry || !entry.open) return;
      await readZoom(entry, id, note);
    }

    function onZoomChanged(info) {
      const entry = entries.get(info?.tabId);
      if (!entry) return;
      if (entry.open) readZoom(entry, info.tabId);
      else { entry.zoomSeq += 1; entry.zoom = { state: "idle", factor: null, note: "" }; }
    }

    // Returns the zoom controls that are unavailable (they cannot keep focus).
    function paintZoom(entry, label) {
      if (!canZoom) return [];
      const { state, factor, note } = entry.zoom;
      const text = state === "ready" ? "확대/축소: " + Math.round(factor * 100) + "%" + (note ? " (" + note + ")" : "")
        : state === "error" ? "확대/축소: 이 탭에서는 사용할 수 없음"
          : "확대/축소: 확인 중";
      if (entry.zoomValue.textContent !== text) entry.zoomValue.textContent = text;
      setAttr(entry.zoomValue, "aria-label", text + " - " + label);
      const ready = state === "ready";
      const buttons = [
        [entry.zoomOut, "탭 축소: ", !ready || nextZoomFactor(factor, -1) === null],
        [entry.zoomIn, "탭 확대: ", !ready || nextZoomFactor(factor, 1) === null],
        [entry.zoomReset, "탭 확대/축소를 사이트 기본값으로: ", !ready],
      ];
      const unavailable = [];
      for (const [button, prefix, off] of buttons) {
        button.disabled = off;
        setAttr(button, "aria-label", prefix + label);
        setAttr(button, "title", prefix + label);
        if (off) unavailable.push(button);
      }
      return unavailable;
    }

    // Sets the group controls of one row; returns the controls that are now unavailable (they cannot keep focus).
    function paintGroupControls(entry, tab, label, current, groupsWithActive) {
      const grouped = inGroup(tab);
      const pinned = tab.pinned === true;
      const managed = grouped && groups.get(tab.groupId)?.title === AGENT_GROUP_TITLE;
      const unavailable = [];
      entry.groupId = grouped ? tab.groupId : -1;
      const labelText = current ? "그룹: " + current : "그룹 없음";
      if (entry.groupLabel.textContent !== labelText) entry.groupLabel.textContent = labelText;
      const set = (button, text, blocked, why) => {
        button.disabled = blocked;
        setAttr(button, "aria-label", text + label);
        setAttr(button, "title", blocked && why ? text + label + " (" + why + ")" : text + label);
        if (blocked) unavailable.push(button);
      };
      set(entry.groupCreate, "새 그룹에 넣기: ", pinned || grouped, pinned ? "고정된 탭은 그룹에 넣을 수 없음" : "이미 그룹에 있음");
      const agentWhy = "에이전트가 관리하는 그룹";
      set(entry.groupRename, "그룹 이름 변경: ", !grouped || managed, managed ? agentWhy : "그룹에 없는 탭");
      set(entry.ungroup, "그룹에서 빼기: ", !grouped || managed, managed ? agentWhy : "그룹에 없는 탭");
      const collapsed = grouped && groups.get(tab.groupId)?.collapsed === true;
      entry.groupCollapse.textContent = collapsed ? "그룹 펼치기" : "그룹 접기";
      set(entry.groupCollapse, collapsed ? "그룹 펼치기: " : "그룹 접기: ", !grouped || managed || (!collapsed && groupsWithActive.has(tab.groupId)), managed ? agentWhy : grouped ? "활성 탭이 있는 그룹은 접을 수 없음" : "그룹에 없는 탭");
      // Only ordinary groups of this window are offered, never the tab's own group.
      const choices = [...groups.values()].filter((group) => group.id !== tab.groupId && group.title !== AGENT_GROUP_TITLE);
      const key = choices.map((group) => group.id + "\u0000" + groupName(group.id)).join("\u0001");
      if (entry.optionKey !== key) {
        const chosen = entry.groupSelect.value;
        entry.optionKey = key;
        const options = [h(doc, "option", { text: "그룹 선택", props: { value: "" } })];
        for (const group of choices) options.push(h(doc, "option", { text: groupName(group.id), props: { value: String(group.id) } }));
        reconcile(entry.groupSelect, options);
        entry.groupSelect.value = choices.some((group) => String(group.id) === chosen) ? chosen : "";
      }
      setAttr(entry.groupSelect, "aria-label", "이동할 그룹: " + label);
      entry.groupSelect.disabled = pinned || managed || !choices.length;
      set(entry.groupJoin, "선택한 그룹으로 이동: ", pinned || managed || !choices.length, pinned ? "고정된 탭은 그룹에 넣을 수 없음" : managed ? agentWhy : "이동할 그룹 없음");
      if (entry.groupSelect.disabled) unavailable.push(entry.groupSelect);
      setAttr(entry.nameInput, "aria-label", "그룹 이름: " + label);
      // Show the current group's name unless the user has begun typing something else.
      if (!entry.nameDirty) {
        const shown = grouped ? groups.get(tab.groupId)?.title ?? "" : "";
        if (entry.nameInput.value !== shown) entry.nameInput.value = shown;
      }
      return unavailable;
    }

    // ---- recently closed ----
    const hostOf = (url) => { try { return new URL(url).host; } catch { return ""; } };
    const closedTabTitle = (tab) => typeof tab?.title === "string" ? tab.title.trim() : "";
    const closedTabLabel = (tab) => closedTabTitle(tab) || hostOf(tab?.url) || "제목 없는 탭";
    const validClosedId = (id) => typeof id === "string" && id.length > 0 && !/[\s\u0000-\u001f\u007f]/u.test(id);

    function closedWebHost(url) {
      if (typeof url !== "string" || /[\u0000-\u0020\u007f\\]/u.test(url)) return "";
      const authority = /^https?:\/\/([^/?#]+)/i.exec(url)?.[1];
      return authority && !authority.includes("@") ? hostOf(url) : "";
    }

    function normalizeClosed(sessions) {
      const records = Array.isArray(sessions) ? sessions : [];
      const tabsOf = (win) => Array.isArray(win?.tabs) ? win.tabs : [];
      // sessions.restore() receives just one ID. Reject collisions even if one occurrence would be hidden.
      const counts = new Map();
      for (const item of records) {
        for (const entry of [item?.tab, item?.window, ...tabsOf(item?.window)]) {
          const id = entry?.sessionId;
          if (validClosedId(id)) counts.set(id, (counts.get(id) || 0) + 1);
        }
      }
      const out = [];
      for (const item of records) {
        const tab = item?.tab;
        const win = item?.window;
        if (tab && !win) {
          if (tab.incognito === true || counts.get(tab.sessionId) !== 1) continue;
          out.push({ id: tab.sessionId, kind: "tab", label: closedTabLabel(tab), members: /** @type {any[]} */ ([]) });
        } else if (win && !tab) {
          if (win.incognito === true || counts.get(win.sessionId) !== 1) continue;
          const tabs = tabsOf(win);
          if (tabs.some((member) => member?.incognito === true)) continue;
          const members = [];
          if (win.type === undefined || isNormalWindow(win)) {
            for (const member of tabs) {
              if (counts.get(member?.sessionId) !== 1) continue;
              const host = closedWebHost(member.url);
              if (!host) continue;
              const title = closedTabTitle(member);
              const label = title && title !== host ? title + " · " + host : host;
              members.push({ id: member.sessionId, url: member.url, label });
            }
          }
          const first = tabs.find((member) => member && (member.url === undefined || closedWebHost(member.url)));
          const count = tabs.length ? tabs.length + "개 탭" : "탭 수 알 수 없음";
          out.push({ id: win.sessionId, kind: "window", label: "창 (" + count + ")" + (first ? ": " + closedTabLabel(first) : ""), members });
        }
      }
      return out;
    }

    function closedButton(role, text, attrs = {}) {
      return h(doc, "button", { cls: "ui-button ui-button--sm", text, attrs: { type: "button", "data-role": role, ...attrs } });
    }

    function makeClosedEntry(sessionId) {
      const text = h(doc, "span", { cls: "ui-row-label" });
      const button = closedButton("closed-restore", "복원");
      const membersId = "shell-closed-members-" + sessionId;
      const toggle = closedButton("closed-window-toggle", "탭 보기", { "aria-controls": membersId });
      const membersList = h(doc, "ul", { cls: "shell-closed-members", attrs: { id: membersId, "aria-label": "복원할 수 있는 탭" } });
      const row = h(doc, "div", { cls: "shell-closed-row" }, [text, button]);
      const item = h(doc, "li", { attrs: { "data-session-id": sessionId } }, [row]);
      const entry = { item, row, text, button, toggle, membersList, members: new Map(), expanded: false, record: null };
      button.addEventListener("click", () => {
        if (item.parentNode === closedList) return restoreClosed(entry.record);
      });
      toggle.addEventListener("click", () => {
        const rec = /** @type {any} */ (entry.record);
        if (!listening || item.parentNode !== closedList || !rec || !rec.members.length) return;
        entry.expanded = !entry.expanded;
        paintClosed();
      });
      return entry;
    }

    function paintClosedEntry(entry, closed) {
      entry.record = closed;
      if (entry.text.textContent !== closed.label) entry.text.textContent = closed.label;
      setAttr(entry.text, "title", closed.label);
      const what = (closed.kind === "window" ? "닫은 창 복원: " : "닫은 탭 복원: ") + closed.label;
      setAttr(entry.button, "aria-label", what);
      setAttr(entry.button, "title", what);
      setAttr(entry.button, "aria-disabled", String(closedRestoring));

      const hasMembers = closed.members.length > 0;
      if (!hasMembers) entry.expanded = false;
      const toggleLabel = entry.expanded ? "탭 접기" : "탭 보기";
      if (entry.toggle.textContent !== toggleLabel) entry.toggle.textContent = toggleLabel;
      setAttr(entry.toggle, "aria-expanded", String(entry.expanded));
      setAttr(entry.toggle, "aria-label", toggleLabel + ": " + closed.label);
      entry.membersList.hidden = !entry.expanded;
      reconcile(entry.row, hasMembers ? [entry.text, entry.toggle, entry.button] : [entry.text, entry.button]);
      reconcile(entry.item, hasMembers ? [entry.row, entry.membersList] : [entry.row]);

      const members = entry.expanded ? closed.members : [];
      const memberIds = new Set(members.map((member) => member.id));
      for (const id of entry.members.keys()) if (!memberIds.has(id)) entry.members.delete(id);
      reconcile(entry.membersList, members.map((member) => {
        let memberEntry = entry.members.get(member.id);
        if (!memberEntry) {
          const label = h(doc, "span", { cls: "ui-row-label" });
          const button = closedButton("closed-member-restore", "복원", { "data-member-id": member.id });
          const item = h(doc, "li", { cls: "shell-closed-row" }, [label, button]);
          memberEntry = { item, label, button, record: null };
          entry.members.set(member.id, memberEntry);
          button.addEventListener("click", () => {
            if (entry.item.parentNode === closedList && entry.expanded && item.parentNode === entry.membersList) {
              return restoreClosed(entry.record, memberEntry.record);
            }
          });
        }
        memberEntry.record = member;
        if (memberEntry.label.textContent !== member.label) memberEntry.label.textContent = member.label;
        setAttr(memberEntry.label, "title", member.label);
        const name = "닫은 창의 탭 복원: " + member.label;
        setAttr(memberEntry.button, "aria-label", name);
        setAttr(memberEntry.button, "title", name);
        setAttr(memberEntry.button, "aria-disabled", String(closedRestoring));
        return memberEntry.item;
      }));
    }

    function paintClosed(newPageAt = -1) {
      closedBox.hidden = !canRestore;
      if (!canRestore) return;
      const focus = doc.activeElement;
      const oldRows = Array.from(closedList.children);
      const focusedIndex = oldRows.findIndex((item) => item.contains(focus));
      const focusedEntry = focusedIndex < 0 ? null : closedEntries.get(oldRows[focusedIndex].getAttribute("data-session-id"));
      const memberIndex = focusedEntry ? Array.from(focusedEntry.membersList.children).findIndex((item) => item.contains(focus)) : -1;
      const visible = closedItems.slice(0, closedShown);
      const ids = new Set(closedItems.map((entry) => entry.id));
      for (const id of closedEntries.keys()) if (!ids.has(id)) closedEntries.delete(id);
      const rows = visible.map((closed) => {
        let entry = closedEntries.get(closed.id);
        if (!entry) {
          entry = makeClosedEntry(closed.id);
          closedEntries.set(closed.id, entry);
        }
        paintClosedEntry(entry, closed);
        return entry.item;
      });
      reconcile(closedList, rows);
      const note = closedState === "loading" ? "최근에 닫은 항목을 불러오는 중입니다."
        : closedState === "error" ? "최근에 닫은 항목을 불러오지 못했습니다."
          : closedItems.length ? "" : "최근에 닫은 항목이 없습니다.";
      if (closedStatus.textContent !== note) closedStatus.textContent = note;
      closedStatus.hidden = !note;
      closedList.hidden = !closedItems.length;
      closedMore.hidden = visible.length >= closedItems.length;

      if (focusedEntry && closedList.contains(focus)) {
        if (doc.activeElement !== focus) focus.focus();
      } else if (focusedEntry && focusedEntry.item.parentNode === closedList) {
        const members = focusedEntry.record.members;
        const nextId = members[Math.min(memberIndex, members.length - 1)]?.id;
        const next = focusedEntry.members.get(nextId)?.button;
        (next || (focusedEntry.toggle.parentNode ? focusedEntry.toggle : focusedEntry.button)).focus();
      } else if (focusedIndex !== -1 || (focus === closedMore && (closedMore.hidden || newPageAt !== -1))) {
        const index = newPageAt !== -1 ? newPageAt : focusedIndex !== -1 ? focusedIndex : visible.length - 1;
        const next = visible[Math.min(index, visible.length - 1)];
        const entry = next && closedEntries.get(next.id);
        if (entry) (newPageAt !== -1 && next.members.length ? entry.toggle : entry.button).focus();
        else opts.focusFallback();
      }
    }

    async function loadClosed() {
      return normalizeClosed(await sessionsApi.getRecentlyClosed({ maxResults: CLOSED_FETCH_LIMIT }));
    }

    async function refreshClosed() {
      if (!canRestore || !listening) return;
      const request = ++closedGeneration;
      const before = lifecycle;
      try {
        const next = await loadClosed();
        if (!listening || lifecycle !== before || request !== closedGeneration) return;
        closedItems = next;
        closedState = "ready";
      } catch {
        if (!listening || lifecycle !== before || request !== closedGeneration) return;
        closedItems = [];
        closedState = "error";
      }
      paintClosed();
    }

    function restoreClosed(closed, member) {
      if (!listening || !canRestore || closedRestoring) return;
      closedRestoring = true; // A whole-window restore and a member restore must not race one another.
      paintClosed();
      const before = lifecycle;
      return runAction(async () => {
        try {
          const revision = closedGeneration;
          const live = (await loadClosed()).find((entry) => entry.id === closed.id && entry.kind === closed.kind);
          if (!listening || lifecycle !== before) return;
          if (revision !== closedGeneration || !live || (member && !live.members.some((tab) => tab.id === member.id && tab.url === member.url))) {
            throw new Error("Session is gone");
          }
          const restored = await sessionsApi.restore(member ? member.id : closed.id);
          const win = restored?.window;
          const tab = restored?.tab;
          if (!member && closed.kind === "window" && !tab && Number.isInteger(win?.id)) {
            const count = Array.isArray(win.tabs) ? win.tabs.length : 0;
            return "창을 복원했습니다" + (count ? " (탭 " + count + "개)." : ".");
          }
          if ((member || closed.kind === "tab") && !win && Number.isInteger(tab?.id)) {
            return "탭을 복원했습니다: " + (member?.label || closedTabLabel(tab)) + ".";
          }
          throw new Error("Nothing restored");
        } finally {
          if (listening && lifecycle === before) await refreshClosed();
          closedRestoring = false;
          if (listening) paintClosed();
        }
      }, "복원하지 못했습니다. 이미 복원되었거나 목록에서 사라졌을 수 있습니다.", (message) => message);
    }

    function paint() {
      let focus = doc.activeElement;
      // Selection follows live state: another window, or tabs that closed/moved/pinned/grouped, drop out.
      if (selecting && state === "ready") {
        if (currentWindow !== selectWindow) exitSelect();
        else for (const id of [...picked]) if (!selectable(snapshot.find((tab) => tab.id === id))) picked.delete(id);
      }
      const focusedIndex = Array.from(list.children).findIndex((item) => item.contains(focus));
      const matches = snapshot.filter((tab) => !query || [labelFor(tab), tab.url, groupName(tab.groupId)].some((value) => value?.toLowerCase().includes(query)));
      const groupsWithActive = new Set(snapshot.filter((tab) => (tab.active === true || tab.id === currentTabId) && inGroup(tab)).map((tab) => tab.groupId));
      const ids = new Set(matches.map((tab) => tab.id));
      for (const id of entries.keys()) if (!ids.has(id)) entries.delete(id);
      const reread = [];
      const rows = matches.map((tab) => {
        let entry = entries.get(tab.id);
        if (!entry) {
          entry = makeEntry(tab.id);
          entries.set(tab.id, entry);
        }
        const label = labelFor(tab);
        const muted = tab.mutedInfo?.muted;
        const audio = muted === true ? "음소거" : tab.audible === true ? "소리 재생 중" : "";
        const rowTitle = audio ? label + " · " + audio : label;
        if (entry.title.textContent !== rowTitle) entry.title.textContent = rowTitle;
        setAttr(entry.main, "title", rowTitle);
        entry.mute.hidden = typeof muted !== "boolean";
        const peer = otherPane(tab, snapshot);
        entry.splitPeer.hidden = !peer;
        if (peer) {
          setAttr(entry.splitPeer, "data-peer", String(peer.id));
          const action = "맞은편 탭으로 전환: " + labelFor(peer);
          setAttr(entry.splitPeer, "title", action);
          setAttr(entry.splitPeer, "aria-label", action);
        } else if (focus === entry.splitPeer) focus = entry.toggle;
        entry.toggle.hidden = !peer && entry.mute.hidden && !canMove && !canDuplicate && !canBookmark && !canCreateGroup && !canGroup && !canUngroup && !canNameGroups && !canZoom && !canDiscard && !canMoveWindow && !canSiteSettings;
        setAttr(entry.mute, "aria-pressed", String(muted === true));
        setAttr(entry.mute, "aria-label", "탭 음소거: " + label);
        setAttr(entry.mute, "title", (muted ? "탭 음소거 해제: " : "탭 음소거: ") + label);
        setAttr(entry.main, "aria-current", String(tab.active === true));
        entry.main.className = tab.active ? "ui-row is-selected" : "ui-row";
        const pinned = tab.pinned === true;
        setAttr(entry.pin, "aria-pressed", String(pinned));
        setAttr(entry.pin, "aria-label", "탭 고정: " + label);
        setAttr(entry.pin, "title", (pinned ? "탭 고정 해제: " : "탭 고정: ") + label);
        setAttr(entry.close, "aria-label", "탭 닫기: " + label);
        setAttr(entry.close, "title", "탭 닫기: " + label);
        const label2 = label;
        const current = groupName(tab.groupId);
        setAttr(entry.toggle, "aria-label", "탭 작업: " + label2 + (current ? " (그룹: " + current + ")" : ""));
        setAttr(entry.toggle, "title", "탭 작업: " + label2);
        setAttr(entry.menu, "aria-label", "탭 작업: " + label2);
        const index = snapshot.findIndex((item) => item.id === tab.id);
        const states = [
          [entry.duplicate, "탭 복제: ", false],
          [entry.up, "탭을 앞으로 이동: ", !neighborOf(snapshot, tab.id, -1)],
          [entry.down, "탭을 뒤로 이동: ", !neighborOf(snapshot, tab.id, 1)],
        ];
        for (const [button, text, blocked] of states) {
          button.disabled = blocked;
          setAttr(button, "aria-label", text + label2);
          setAttr(button, "title", blocked && index !== -1 ? text + label2 + " (고정·그룹 경계 또는 끝)" : text + label2);
          if (blocked && focus === button) focus = entry.toggle;
        }
        if (canBookmark) {
          const ok = bookmarkUrl(tab) !== "";
          const action = "북마크에 탭 추가: " + label2;
          entry.bookmark.disabled = !ok;
          setAttr(entry.bookmark, "aria-label", action);
          setAttr(entry.bookmark, "title", ok ? action : action + " (일반 웹 페이지만 가능)");
          if (!ok && focus === entry.bookmark) focus = entry.toggle;
        }
        if (canSiteSettings) {
          const ok = siteOrigin(tab) !== "";
          entry.siteButton.disabled = !ok;
          setAttr(entry.siteButton, "aria-label", "사이트 권한 열기: " + label2);
          setAttr(entry.siteButton, "title", ok ? "사이트 권한 열기: " + label2 : "사이트 권한 열기: " + label2 + " (일반 웹 페이지만 가능)");
          if (!ok && focus === entry.siteButton) focus = entry.toggle;
        }
        for (const control of paintMove(entry, tab, label2)) {
          if (focus === control) focus = entry.toggle;
        }
        for (const control of paintGroupControls(entry, tab, label2, current, groupsWithActive)) {
          if (focus === control) focus = entry.toggle;
        }
        if (canDiscard) {
          const why = discardBlock(tab);
          const paused = tab.discarded === true;
          entry.discard.disabled = why !== "";
          setAttr(entry.discard, "aria-label", "탭 일시중지: " + label2);
          setAttr(entry.discard, "title", why ? "탭 일시중지: " + label2 + " (" + why + ")" : "탭 일시중지: " + label2 + " - " + DISCARD_HINT);
          if (why && focus === entry.discard) focus = entry.toggle;
          const text = paused ? "일시중지됨 - " + DISCARD_HINT : "";
          if (entry.discardState.textContent !== text) entry.discardState.textContent = text;
          entry.discardState.hidden = !paused;
          setAttr(entry.main, "data-discarded", String(paused));
        }
        const draggable = canDrag(tab);
        setAttr(entry.grip, "draggable", String(draggable));
        setAttr(entry.grip, "title", draggable ? "끌어서 탭 순서 변경: " + label2 : "탭 순서를 끌어서 바꿀 수 없음: " + label2);
        entry.grip.hidden = !canMove;
        entry.url = tab.url;
        // Compact selection view: per-tab actions are not offered, only the checkbox.
        const eligible = selecting && selectable(tab);
        entry.check.hidden = !selecting;
        entry.check.disabled = !eligible || commitBusy;
        entry.check.checked = picked.has(tab.id);
        setAttr(entry.check, "aria-label", "묶을 탭 선택: " + label2);
        setAttr(entry.check, "title", eligible ? "묶을 탭 선택: " + label2 : "묶을 탭 선택: " + label2 + " (고정·그룹에 속한 탭은 선택할 수 없음)");
        if (selecting) {
          for (const control of [entry.pin, entry.toggle, entry.close, entry.grip]) {
            if (focus === control) focus = entry.main;
            control.hidden = true;
          }
          entry.menu.hidden = true;
        } else {
          entry.pin.hidden = false;
          entry.close.hidden = typeof tabs.remove !== "function";
          entry.menu.hidden = !entry.open;
        }
        for (const control of paintZoom(entry, label2)) {
          if (focus === control) focus = entry.toggle;
        }
        // An open menu whose tab navigated may show another zoom now; read it again once.
        if (canZoom && entry.open && entry.zoomUrl !== tab.url && entry.zoom.state !== "loading") reread.push([entry, tab.id]);
        return entry.item;
      });
      reconcile(list, rows);
      if (focusedIndex !== -1) {
        if (!list.contains(focus)) {
          const next = matches[Math.min(focusedIndex, matches.length - 1)];
          if (next) entries.get(next.id).main.focus();
          else opts.focusFallback();
        } else if (doc.activeElement !== focus) {
          focus.focus({ preventScroll: true });
        }
      }
      add.disabled = currentWindow === null;
      selectMode.hidden = !canCreateGroup || selecting;
      selectMode.disabled = currentWindow === null;
      selectBar.hidden = !selecting;
      if (selecting) {
        const countText = "선택한 탭 " + picked.size + "개" + (picked.size < 2 ? " (2개 이상 선택)" : "");
        if (selectCount.textContent !== countText) selectCount.textContent = countText;
        selectCommit.disabled = picked.size < 2 || commitBusy;
        selectCancel.disabled = commitBusy;
        selectName.disabled = commitBusy;
      }
      {
        const pick = currentWindow === null ? { tab: null, reason: "none" } : pickRecent(snapshot, currentTabId, pending);
        last.disabled = !pick.tab || lastBusy;
        const hint = pick.tab ? "직전 탭으로 전환: " + labelFor(pick.tab)
          : pick.reason === "unavailable" ? "직전 탭으로 전환 (이 브라우저에서는 최근 사용 시간을 알 수 없음)" : "직전 탭으로 전환 (전환할 다른 탭이 없음)";
        setAttr(last, "title", hint);
        setAttr(last, "aria-label", hint);
      }
      const note = actionError || actionNotice || (state === "loading" ? "브라우저 탭을 불러오는 중입니다."
        : state === "error" ? "브라우저 탭을 불러오지 못했습니다."
          : rows.length ? "" : query ? "검색에 일치하는 탭이 없습니다." : "열린 탭이 없습니다.");
      if (status.textContent !== note) status.textContent = note;
      status.hidden = !note;
      list.hidden = !rows.length;
      for (const [entry, id] of reread) readZoom(entry, id);
    }

    function refresh() {
      generation += 1;
      if (!listening || scheduled) return;
      scheduled = true;
      const before = lifecycle;
      Promise.resolve().then(async () => {
        if (!listening || lifecycle !== before) return;
        scheduled = false;
        const request = generation;
        try {
          const current = await locate();
          if (request !== generation) return;
          if (!Number.isInteger(current.windowId) || current.windowId < 0) throw new Error("No tab window");
          // One query per window for tabs and one for its groups; a failing group query never hides the tabs.
          const [found, foundGroups] = await Promise.all([
            tabs.query({ windowId: current.windowId }),
            canListGroups
              ? Promise.resolve().then(() => groupsApi.query({ windowId: current.windowId })).catch(() => null)
              : null,
          ]);
          if (request !== generation) return;
          currentWindow = current.windowId;
          currentTabId = current.tabId;
          if (Array.isArray(foundGroups)) {
            groups = new Map(foundGroups.filter((group) => Number.isInteger(group?.id) && (group.windowId === undefined || group.windowId === current.windowId)).map((group) => [group.id, group]));
          } else if (!canListGroups) groups = new Map();
          snapshot = found.filter((tab) => Number.isInteger(tab.id) && tab.id >= 0).sort((a, b) => a.index - b.index);
          state = "ready";
        } catch {
          if (request !== generation) return;
          currentWindow = null;
          currentTabId = null;
          groups = new Map();
          snapshot = [];
          state = "error";
        }
        paint();
      });
    }

    function start() {
      if (listening) return;
      listening = true;
      lifecycle += 1;
      for (const { event, handler } of [...events, ...groupEvents]) event.addListener(handler);
      sessionEvent?.addListener(refreshClosed);
      zoomEvent?.addListener(onZoomChanged);
      preview?.start();
      refresh();
      refreshClosed();
    }

    function stop() {
      if (!listening) return;
      listening = false;
      lifecycle += 1;
      generation += 1;
      scheduled = false;
      endDrag();
      exitSelect();
      commitBusy = false;
      preview?.stop();
      for (const { event, handler } of [...events, ...groupEvents]) event.removeListener(handler);
      sessionEvent?.removeListener(refreshClosed);
      zoomEvent?.removeListener(onZoomChanged);
      closedGeneration += 1;
    }

    paint();
    paintClosed();
    return {
      el, start, stop,
      search(value) {
        const next = value.toLowerCase();
        if (next === query) return;
        query = next;
        paint();
      },
    };
  }

  const api = { create, ZOOM_LEVELS, nextZoomLevel, planMove, pickRecent };
  r.NaruSidebarTabs = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
