// The frame of the conversation page (docs/CEF_UI_OVERHAUL.md 6.2, 6.3): the sidebar with the
// conversations, the header of a started conversation with its "…" menu, and the empty screen.
// The page (pages.js) hands in what fills the chat column; the transcript and the composer are not
// built here. Commands, states and the rules of what is enabled are the ones the old header and list
// had. Every dynamic string goes through textContent / setAttribute.
// Works as a classic script (global NaruShellFrame) and as a CommonJS module (node tests).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  const V = r.NaruAiView || (typeof require === "function" ? require("./ai-view.js") : null);
  const toolsApi = () => r.NaruComposerTools || (typeof require === "function" ? require("./composer-tools.js") : null);
  const iconsApi = () => r.NaruIcons || (typeof require === "function" ? require("./ui-icons.js") : null);
  const menuApi = () => r.NaruMenu || (typeof require === "function" ? require("./ui-menu.js") : null);
  const tabsApi = () => r.NaruSidebarTabs || (typeof require === "function" ? require("./sidebar-tabs.js") : null);
  const sessionViewApi = () => r.NaruSessionView || (typeof require === "function" ? require("./session-view.js") : null);
  const snapshotApi = () => r.NaruConversationSnapshot || (typeof require === "function" ? require("./conversation-snapshot.js") : null);
  const searchApi = () => r.NaruConversationSearch || (typeof require === "function" ? require("./conversation-search.js") : null);
  const { h, reconcile } = V;

  // The choice to fold the sidebar away is kept for the next visit; the page works without the storage.
  const SIDEBAR_KEY = "naru.sidebar";
  // At this width and below the sidebar is not part of the page: it opens over the content (shell-frame.css).
  const NARROW_QUERY = "(max-width: 720px)";

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const chars = (value) => Array.from(String(value)).length;
  function setText(el, text) { if (el.textContent !== text) el.textContent = text; }
  function setAttr(el, name, value) { if (el.getAttribute(name) !== value) el.setAttribute(name, value); }
  const stop = (event) => { if (event && typeof event.preventDefault === "function") event.preventDefault(); };
  const halt = (event) => { stop(event); if (event && typeof event.stopPropagation === "function") event.stopPropagation(); };
  const composing = (event) => !!event && (event.isComposing === true || event.keyCode === 229);
  const icon = (doc, name, size) => toolsApi().icon(doc, name, size || 16);

  function iconButton(doc, name, label, role, cls) {
    return h(doc, "button", {
      cls: "ui-button ui-button--icon" + (cls ? " " + cls : ""),
      attrs: { type: "button", "aria-label": label, title: label, "data-role": role },
    }, [icon(doc, name)]);
  }

  // A list row: an icon (or none), a label, and a place at its end for a mark.
  function listRow(doc, iconName, label, role) {
    const text = h(doc, "span", { cls: "ui-row-label", text: label });
    const end = h(doc, "span", { cls: "ui-row-end" });
    end.hidden = true;
    const el = h(doc, "button", { cls: "ui-row", attrs: { type: "button", "data-role": role } }, [...(iconName ? [icon(doc, iconName)] : []), text, end]);
    return { el, text, end };
  }

  function readStoredSidebar(win) {
    try {
      const value = win.localStorage.getItem(SIDEBAR_KEY);
      return value === "collapsed" || value === "open" ? value : null;
    } catch { return null; }
  }
  function writeCollapsed(win, collapsed) {
    try { win.localStorage.setItem(SIDEBAR_KEY, collapsed ? "collapsed" : "open"); } catch { /* the choice lasts for this page only */ }
  }

  // A conversation that has begun gets the header; one that has not shows the empty screen. In the new
  // runtime the rule is the composer's ("이어서 지시하기"); in the old one a message or a run.
  function started(ai) {
    return typeof V.started === "function" ? V.started(ai) : false;
  }

  // conversation id -> { kind: "running" | "waiting", label }. The task list says what the sessions (or
  // the runs of the old runtime) are doing; for the conversation on the screen the page knows it sooner.
  function rowStates(ai) {
    const states = new Map();
    const running = { kind: "running", label: "실행 중" };
    for (const item of ai.tasks.items) {
      if (!item.conversation_id) continue;
      let state = null;
      if (item.session) state = item.status === "running" ? running : item.status === "suspended" ? { kind: "waiting", label: V.SESSION_STATUS.suspended } : null;
      else state = item.status === "running" ? running : item.status === "waiting_approval" ? { kind: "waiting", label: V.TASK_STATUS.waiting_approval } : null;
      if (state && (!states.has(item.conversation_id) || state.kind === "waiting")) states.set(item.conversation_id, state);
    }
    const active = ai.workspace.active_id;
    if (active) {
      const session = V.v1Session(ai);
      let state = null;
      if (session) state = session.status === "running" ? running : session.status === "suspended" ? { kind: "waiting", label: V.SESSION_STATUS.suspended } : null;
      else if (ai.agent.approval) state = { kind: "waiting", label: V.TASK_STATUS.waiting_approval };
      else if (ai.running || ai.agent.running) state = running;
      if (state) states.set(active, state); else states.delete(active);
    }
    return states;
  }

  // ---- sidebar: browser tabs, conversations and their shared search, tasks / routines / settings ----

  // opts: { ui ({ projectId }), win, chrome, openTasks(), openRoutines(), openSettings(), onCollapse(), onNavigate() }
  function createSidebar(doc, ctrl, opts = {}) {
    const ui = opts.ui || { projectId: null };
    const win = opts.win || root;
    const T = toolsApi();
    let archived = false;
    let draft = null; // what was typed and has not come back as the query of the state yet
    let timer = null;
    let typing = false; // an IME composition in the search field
    let searchOpen = false;
    let searchRequest = null;
    let workspaceReady = false;

    const newRow = listRow(doc, "new-chat", "새 대화", "new-conversation");
    // An empty conversation is already there for what the user is about to write: a press on "새 대화" goes to
    // it instead of making one more. (An empty conversation has no header on this page, so it cannot be deleted
    // from here: without this every press would leave one more empty "새 대화" in the list.)
    const emptyOneShown = (ai) => {
      const active = ai.workspace.conversations.find((item) => item.id === ai.workspace.active_id);
      return !!active && active.archived !== true && !started(ai) && (active.project_id || null) === (ui.projectId || null);
    };
    newRow.el.addEventListener("click", () => {
      const ai = ctrl.snapshot().ai;
      if (emptyOneShown(ai)) { if (opts.onNavigate) opts.onNavigate(); return; }
      ctrl.send(V.newConversationCommand(ai, win, ui.projectId))
        .then((reply) => { if (reply && reply.ok && opts.onNavigate) opts.onNavigate(); });
    });
    const searchToggle = iconButton(doc, "search", "대화 검색", "search-toggle", "ui-button--sm");
    const collapseButton = iconButton(doc, "sidebar", "사이드바 접기", "sidebar-collapse", "ui-button--sm");
    collapseButton.addEventListener("click", () => { if (opts.onCollapse) opts.onCollapse(); });
    const top = h(doc, "div", { cls: "shell-side-top" }, [newRow.el, searchToggle, collapseButton]);

    const search = h(doc, "input", { cls: "shell-search-input", attrs: {
      type: "search", "aria-label": "대화 검색", placeholder: "대화 검색", autocomplete: "off", maxlength: String(V.LIMITS.search), "data-role": "search",
    } });
    const searchBox = h(doc, "div", { cls: "shell-search", attrs: { "data-role": "search-box" } }, [icon(doc, "search"), search]);
    searchBox.hidden = true;
    const browserTabs = opts.chrome && tabsApi()?.create(doc, opts.chrome.tabs, {
      bookmarks: opts.chrome.bookmarks,
      tabGroups: opts.chrome.tabGroups,
      sessions: opts.chrome.sessions,
      windows: opts.chrome.windows,
      iconButton: (...args) => iconButton(doc, ...args),
      listRow: (...args) => listRow(doc, ...args),
      focusFallback: () => (searchBox.hidden ? searchToggle : search).focus(),
    });
    const searchLabel = browserTabs ? "탭 및 대화 검색" : "대화 검색";
    setAttr(search, "aria-label", searchLabel);
    setAttr(search, "placeholder", searchLabel);
    setAttr(searchToggle, "aria-label", searchLabel);
    setAttr(searchToggle, "title", searchLabel);

    const sectionTitle = h(doc, "h2", { cls: "ui-section-title", text: "대화", attrs: { "data-role": "list-title" } });
    const filterButton = iconButton(doc, "filter", "대화 거르기", "list-filter", "ui-button--sm");
    const filterHolder = h(doc, "div", { cls: "shell-menu-holder" }, [filterButton]);
    const section = h(doc, "div", { cls: "shell-section" }, [sectionTitle, filterHolder]);
    const status = h(doc, "p", { cls: "shell-list-status", attrs: { "data-role": "list-status", role: "status" } });
    const list = h(doc, "ul", { cls: "shell-list", attrs: { "data-role": "conversation-list" } });
    // What the explicit "보관 해제" of a row of the 보관함 did (spoken by screen readers).
    const restoreNote = h(doc, "p", { cls: "notice shell-list-status", attrs: { role: "status", "aria-live": "polite", "data-role": "restore-message" } });
    restoreNote.hidden = true;
    const showRestoreNote = (text, error) => {
      setText(restoreNote, text || "");
      restoreNote.hidden = !text;
      setAttr(restoreNote, "role", error ? "alert" : "status");
      setAttr(restoreNote, "aria-live", error ? "assertive" : "polite");
      const cls = "notice shell-list-status" + (error ? " is-error" : "");
      if (restoreNote.className !== cls) restoreNote.className = cls;
    };
    const restoring = new Set(); // ids whose 보관 해제 is on its way: no second command for them

    const tasksRow = listRow(doc, "list", "작업", "open-tasks");
    const marker = h(doc, "span", { cls: "ui-badge ui-badge--warn", text: "승인 대기", attrs: { "data-role": "tasks-attention" } });
    marker.hidden = true;
    tasksRow.end.appendChild(marker);
    tasksRow.el.addEventListener("click", () => (opts.openTasks ? opts.openTasks() : null));
    const routinesRow = listRow(doc, "clock", "루틴", "open-routines");
    routinesRow.el.addEventListener("click", () => (opts.openRoutines ? opts.openRoutines() : null));
    const settingsRow = listRow(doc, "gear", "설정", "open-settings-top");
    settingsRow.el.addEventListener("click", () => (opts.openSettings ? opts.openSettings() : null));
    const foot = h(doc, "div", { cls: "ui-sidebar-foot shell-side-foot" }, [tasksRow.el, routinesRow.el, settingsRow.el]);

    const el = h(doc, "nav", { cls: "shell-side", attrs: {
      "aria-label": browserTabs ? "탭 및 대화" : "대화 목록", "data-role": "sidebar",
    } }, [top, searchBox, ...(browserTabs ? [browserTabs.el] : []), section, status, restoreNote, list, foot]);

    // The typed query filters tabs locally and searches the conversations in the host.
    function cancelTimer() {
      if (timer !== null) win.clearTimeout(timer);
      timer = null;
    }
    function requestSearch(query) {
      const previous = searchRequest;
      const request = { query, done: false, promise: null };
      searchRequest = request;
      const send = () => ctrl.send({ type: "ai_search_conversations", query });
      // Do not let a clear overtake a search that is still being processed.
      request.promise = (previous && !previous.done ? previous.promise.then(send) : send()).then((reply) => {
        request.done = true;
        if (searchRequest === request && !reply?.ok) {
          searchRequest = null;
          if (draft === query) draft = null;
        }
        render(ctrl.snapshot());
        return reply;
      });
      return request.promise;
    }
    function flush() {
      cancelTimer();
      if (draft === null || typing) return;
      const { ai } = ctrl.snapshot();
      if (ai.workspace.ready && draft !== (searchRequest?.query ?? ai.workspace.query)) requestSearch(draft);
    }
    function queue() {
      cancelTimer();
      timer = win.setTimeout(flush, V.SEARCH_DELAY_MS);
    }
    function update() {
      draft = Array.from(search.value).slice(0, V.LIMITS.search).join("").trim();
      browserTabs?.search(draft);
      if (workspaceReady) queue();
    }
    search.addEventListener("compositionstart", () => { typing = true; });
    search.addEventListener("compositionend", () => { typing = false; update(); });
    search.addEventListener("input", () => { if (!typing) update(); });
    // Folding the field away ends the search: a field that is not shown must not filter the list.
    function closeSearch() {
      searchOpen = false;
      cancelTimer();
      search.value = "";
      const hostQuery = ctrl.snapshot().ai.workspace.query;
      const needsClear = (searchRequest?.query ?? hostQuery) !== "";
      draft = needsClear || hostQuery !== "" ? "" : null;
      const sent = needsClear && workspaceReady ? requestSearch("") : null;
      render(ctrl.snapshot());
      searchToggle.focus();
      return sent;
    }
    searchToggle.addEventListener("click", () => {
      if (!searchBox.hidden) return closeSearch();
      searchOpen = true;
      render(ctrl.snapshot());
      search.focus();
      return null;
    });
    search.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || composing(event)) return;
      halt(event);
      closeSearch();
    });

    // ---- filter menu: which list (대화 / 보관함) and which project ----
    const viewItem = (value, label, off) => ({
      id: value, label, role: "radio", group: "view", checked: archived === (value === "archived"), disabled: off,
      dataRole: "list-view-option", attrs: { "data-value": value },
      onSelect: () => { archived = value === "archived"; render(ctrl.snapshot()); },
    });
    const projectName = (project) => str(project.name) || "이름 없는 프로젝트";
    function filterItems() {
      const w = ctrl.snapshot().ai.workspace;
      const off = !w.ready;
      // The project chosen here is also the one "새 대화" makes its conversation in: a put-away project is not offered.
      const offered = V.offeredProjects(w, null);
      const now = offered.find((p) => p.id === ui.projectId) || null;
      const projects = [{ id: "", name: "모든 프로젝트" }, ...offered.map((p) => ({ id: p.id, name: projectName(p) }))].map((p) => ({
        id: p.id, label: p.name, role: "radio", group: "project", checked: p.id === (now ? now.id : ""), disabled: off, dataRole: "list-project-option",
        onSelect: () => { ui.projectId = p.id || null; render(ctrl.snapshot()); if (opts.onProject) opts.onProject(); },
      }));
      return [
        viewItem("normal", "대화", off),
        viewItem("archived", "보관함", off),
        { type: "separator" },
        {
          id: "project", label: "프로젝트", meta: now ? projectName(now) : "모두", disabled: off, dataRole: "list-project", submenuRole: "list-project-menu",
          submenu: offered.length > V.MENU_SEARCH_FROM ? [{ type: "search", placeholder: "프로젝트 검색", label: "프로젝트 검색" }, ...projects] : projects,
        },
      ];
    }
    const filterKey = () => {
      const w = ctrl.snapshot().ai.workspace;
      return JSON.stringify([archived, ui.projectId, w.ready, w.projects.map((p) => [p.id, str(p.name), p.archived === true])]);
    };
    const filterMenu = T.menuButton(doc, {
      button: filterButton, parent: filterHolder, placement: "bottom-end", label: "대화 거르기", dataRole: "list-filter-menu", win: opts.win, items: filterItems, key: filterKey,
    });

    // ---- rows ----
    const entries = new Map();
    function makeEntry(id) {
      const row = listRow(doc, null, "", "select");
      row.el.addEventListener("click", () => ctrl.send({ type: "ai_select_conversation", id })
        .then((reply) => { if (reply && reply.ok && opts.onNavigate) opts.onNavigate(); }));
      // The icon of the conversation's project, in the colour the user picked; hidden for the default look.
      const mark = h(doc, "span", { cls: "project-mark", attrs: { "data-role": "row-project-mark" } });
      mark.hidden = true;
      row.el.insertBefore(mark, row.text);
      return { row: h(doc, "li", { attrs: { "data-id": id } }, [row.el]), main: row.el, title: row.text, end: row.end, mark, badge: null, state: "" };
    }
    // A row of the 보관함: the title is only to be read (a put-away conversation cannot be opened: the host
    // refuses it); the one way out is the visible button, which sends ai_archive_conversation once.
    function makeArchivedEntry(id) {
      const title = h(doc, "span", { cls: "ui-row-label", attrs: { "data-role": "archived-title" } });
      const button = h(doc, "button", { cls: "ui-button ui-button--sm", text: "보관 해제", attrs: { type: "button", "data-role": "restore-archived-chat" } });
      button.addEventListener("click", () => restoreArchived(id, button));
      const main = h(doc, "div", { cls: "ui-row shell-archived-row", attrs: { "data-role": "archived-row" } }, [title, button]);
      return { kind: "archived", row: h(doc, "li", { attrs: { "data-id": id } }, [main]), main, title, button };
    }
    async function restoreArchived(id, button) {
      if (restoring.has(id)) return;
      const snap = ctrl.snapshot();
      const item = snap.ai.workspace.conversations.find((c) => c.id === id);
      if (!V.canEdit(snap)) return;
      if (!item || item.archived !== true) { showRestoreNote("이미 보관 해제되었거나 찾을 수 없는 대화입니다.", true); render(ctrl.snapshot()); return; }
      if (entries.get(id)?.button !== button) return;
      const name = str(item.title) || "제목 없는 대화";
      restoring.add(id);
      showRestoreNote("");
      render(snap);
      let reply = null;
      try { reply = await ctrl.send({ type: "ai_archive_conversation", id, archived: false }); } finally { restoring.delete(id); }
      if (reply && reply.ok) showRestoreNote(`보관을 해제했습니다: ${name}`, false);
      else showRestoreNote(`보관을 해제하지 못했습니다: ${(reply && reply.error) || "알 수 없는 오류"}`, true);
      render(ctrl.snapshot());
    }
    // The badge exists only while the conversation could not be moved.
    function paintUnmoved(entry, unmoved) {
      if (unmoved && !entry.badge) {
        entry.badge = h(doc, "span", { cls: "ui-badge ui-badge--warn", text: "옮기지 못함", attrs: { "data-role": "row-unmoved" } });
        entry.main.insertBefore(entry.badge, entry.end);
      } else if (!unmoved && entry.badge) {
        entry.main.removeChild(entry.badge);
        entry.badge = null;
      }
    }
    // A run that goes on: a small spinner. A run that waits for the user: a dot.
    function paintState(entry, state) {
      const key = state ? state.kind + ":" + state.label : "";
      if (entry.state === key) return;
      entry.state = key;
      while (entry.end.children.length) entry.end.removeChild(entry.end.children[0]);
      if (state) {
        entry.end.appendChild(state.kind === "running"
          ? h(doc, "span", { cls: "ui-spinner", attrs: { role: "status", "aria-label": state.label, "data-role": "row-running" } })
          : h(doc, "span", { cls: "ui-dot", attrs: { role: "img", "aria-label": state.label, title: state.label, "data-role": "row-waiting" } }));
      }
      entry.end.hidden = !state;
    }

    function render(snap) {
      const { ai } = snap;
      const w = ai.workspace;
      // A project deleted or put away since it was chosen: the list shows every project again.
      if (ui.projectId && !V.offeredProjects(w, null).some((p) => p.id === ui.projectId)) ui.projectId = null;
      const editable = V.canEdit(snap);
      newRow.el.disabled = !editable;
      setAttr(newRow.el, "title", ui.projectId ? "선택한 프로젝트에 새 대화 만들기" : "프로젝트 없이 새 대화 만들기");

      // The search field: shown while it is open or a search goes on.
      search.disabled = searchToggle.disabled = !w.ready && !browserTabs;
      if (searchRequest?.done && searchRequest.query === w.query) searchRequest = null;
      if (draft !== null && draft === w.query && timer === null && !searchRequest) draft = null;
      if (!workspaceReady && w.ready && draft !== null && timer === null) queue();
      workspaceReady = w.ready;
      if (draft === null && !typing && search.value.trim() !== w.query) search.value = w.query;
      const query = draft === null ? w.query : draft;
      const searching = searchOpen || query !== "";
      searchBox.hidden = !searching;
      browserTabs?.search(query);
      setAttr(searchToggle, "aria-expanded", String(searching));
      setAttr(searchToggle, "aria-label", searching ? searchLabel + " 닫기" : searchLabel);
      setAttr(searchToggle, "title", searching ? searchLabel + " 닫기" : searchLabel);

      // The filter: its button rests until the workspace is there; the title of the section says what is listed.
      filterButton.disabled = !w.ready;
      if (filterMenu.isOpen() && filterButton.disabled) filterMenu.close();
      filterMenu.refresh(false);
      const project = w.projects.find((p) => p.id === ui.projectId) || null;
      setText(sectionTitle, (archived ? "보관함" : "대화") + (project ? " · " + projectName(project) : ""));
      setAttr(filterButton, "data-active", String(archived || !!project));

      const waiting = draft !== null && draft !== w.query;
      const matches = w.ready && !waiting
        // The conversation of a routine run is reached from its routine (its history, "실행 보기" in the home): it is
        // listed here only while it is the one shown, or when a search found it.
        ? w.conversations.filter((item) => item.archived === archived && (!ui.projectId || item.project_id === ui.projectId)
          && (!item.routine_run || item.id === w.active_id || !!w.query))
        : [];
      const ids = new Set(matches.map((item) => item.id));
      for (const id of [...entries.keys()]) if (!ids.has(id)) entries.delete(id);
      const states = rowStates(ai);
      const shownChild = V.activeSubagent(ai);
      const shownParent = shownChild ? shownChild.subagent.parent_id : null;
      const rows = matches.map((item) => {
        let entry = entries.get(item.id);
        const wanted = item.archived === true ? "archived" : "normal";
        if (entry && (entry.kind || "normal") !== wanted) entry = null;
        if (!entry) { entry = wanted === "archived" ? makeArchivedEntry(item.id) : makeEntry(item.id); entries.set(item.id, entry); }
        if (wanted === "archived") {
          setText(entry.title, str(item.title));
          setAttr(entry.title, "title", str(item.title));
          const label = "보관 해제: " + (str(item.title) || "제목 없는 대화");
          setAttr(entry.button, "aria-label", label);
          setAttr(entry.button, "title", label);
          entry.button.disabled = !editable || restoring.has(item.id);
          setAttr(entry.button, "aria-busy", String(restoring.has(item.id)));
          return entry.row;
        }
        // The conversation of a subagent is in no list: while it is shown, the row of its parent is the current one.
        const current = item.id === w.active_id || item.id === shownParent;
        setText(entry.title, str(item.title));
        setAttr(entry.main, "title", str(item.title));
        V.paintProjectMark(doc, entry.mark, w.projects.find((p) => p.id === item.project_id));
        entry.main.disabled = !editable;
        setAttr(entry.main, "aria-current", String(current));
        const cls = "ui-row" + (current ? " is-selected" : "");
        if (entry.main.className !== cls) entry.main.className = cls;
        paintState(entry, states.get(item.id) || null);
        paintUnmoved(entry, V.unmovedConversation(item));
        return entry.row;
      });
      reconcile(list, rows);
      const note = !w.ready ? "" : waiting ? "대화를 검색하는 중입니다."
        : rows.length ? "" : w.query ? "검색에 일치하는 대화가 없습니다." : archived ? "보관된 대화가 없습니다." : "저장된 대화가 없습니다.";
      setText(status, note);
      status.hidden = !note;

      marker.hidden = !ai.tasks.attention.approval;
      tasksRow.end.hidden = marker.hidden;
    }

    let tabsHidden = false;
    return {
      el, render, collapseButton,
      start() {
        if (!tabsHidden) browserTabs?.start();
        if (workspaceReady && draft !== null && timer === null) queue();
      },
      stop() { cancelTimer(); browserTabs?.stop(); },
      hideBrowserTabs() {
        tabsHidden = true;
        if (browserTabs) {
          browserTabs.stop();
          browserTabs.el.hidden = true;
        }
      },
      focus() { (newRow.el.disabled ? collapseButton : newRow.el).focus(); },
    };
  }

  // ---- header of a started conversation: title (renamed in place), "…" menu, side panel ----

  // opts: { win, picker (the provider and model selects of the old runtime), openSidePanel(), onOpenSidebar() }
  function createHeader(doc, ctrl, opts = {}) {
    const T = toolsApi();
    let editing = null; // { id, from }: the title is being renamed in place
    let pending = null; // { id, from, title, ai, answered }: a rename that was sent and is not in the state yet
    let confirming = null; // { kind: "clear" | "delete", id }

    const openButton = iconButton(doc, "sidebar", "사이드바 열기", "sidebar-open", "shell-open");
    openButton.addEventListener("click", () => { if (opts.onOpenSidebar) opts.onOpenSidebar(); });
    const title = h(doc, "button", { cls: "shell-title", attrs: { type: "button", title: "이름 바꾸기", "data-role": "title" } });
    // The look of the conversation's project goes before its name (decorative; the project is named in the menu).
    const headMark = h(doc, "span", { cls: "project-mark", attrs: { "data-role": "heading-project-mark" } });
    headMark.hidden = true;
    const heading = h(doc, "h1", { cls: "shell-heading" }, [headMark, title]);
    const titleInput = h(doc, "input", { cls: "shell-rename-input", attrs: {
      type: "text", "aria-label": "대화 이름", autocomplete: "off", maxlength: String(V.LIMITS.title), "data-role": "title-input",
    } });
    const renameForm = h(doc, "form", { cls: "shell-rename", attrs: { "data-role": "rename-form" } }, [titleInput]);
    renameForm.hidden = true;
    const archivedLabel = h(doc, "span", { cls: "ui-badge", text: "보관됨", attrs: { "data-role": "archived-badge" } });
    // Shown while the user turned off the automatic use of the saved memory for this conversation. It counts for what is
    // sent from now on; the text of earlier answers (already part of the history) is not changed.
    const memoryLabel = h(doc, "span", { cls: "ui-badge", text: "기억 자동 반영 꺼짐", attrs: {
      "data-role": "memory-off-badge", title: "이후에 보내는 요청부터 저장된 기억을 넣지 않습니다. 이미 오간 응답에는 기억이 쓰였을 수 있습니다.",
    } });
    memoryLabel.hidden = true;
    const menuButtonEl = iconButton(doc, "dots", "대화 메뉴", "conversation-menu-button");
    const menuHolder = h(doc, "div", { cls: "shell-menu-holder" }, [menuButtonEl]);
    const panelButton = opts.openSidePanel ? iconButton(doc, "side-panel", "옆 패널로 보내기", "send-to-panel") : null;
    const el = h(doc, "header", { cls: "shell-head", attrs: { "data-role": "chat-head" } }, [
      openButton, heading, renameForm, archivedLabel, memoryLabel, menuHolder, h(doc, "span", { cls: "ui-spacer" }),
      ...(opts.picker ? [opts.picker] : []), ...(panelButton ? [panelButton] : []),
    ]);

    // What a command of the header could not do (the side panel that did not open).
    const message = h(doc, "p", { cls: "notice is-error shell-message", attrs: { role: "alert", "data-role": "frame-message" } });
    message.hidden = true;
    const showMessage = (text) => { setText(message, text || ""); message.hidden = !text; };
    if (panelButton) {
      panelButton.addEventListener("click", async () => {
        showMessage("");
        try { await opts.openSidePanel(); } catch (error) { showMessage(`옆 패널을 열지 못했습니다: ${(error && error.message) || error}`); }
      });
    }

    const copyNote = h(doc, "p", { cls: "notice shell-message", attrs: { role: "status", "aria-live": "polite", "data-role": "copy-id-message" } });
    copyNote.hidden = true;
    const win = opts.win || root;
    let copiedFrom = null;
    let copyTimer = null;
    const showCopyNote = (text, error) => {
      setText(copyNote, text || "");
      copyNote.hidden = !text;
      copyNote.className = `notice${error ? " is-error" : ""} shell-message`;
      if (copyTimer !== null) { win.clearTimeout(copyTimer); copyTimer = null; }
      if (text && !error) copyTimer = win.setTimeout(() => { copyTimer = null; showCopyNote(""); }, 2400);
    };
    // Copies the id of the conversation the menu was built for; a menu that went stale (another conversation is
    // active now) or an empty draft (not in the list) copies nothing.
    async function copyConversationId(id) {
      const w = ctrl.snapshot().ai.workspace;
      if (!id || w.active_id !== id || !w.conversations.some((item) => item.id === id)) return;
      copiedFrom = id;
      const clip = opts.clipboard || win.navigator?.clipboard;
      if (!clip || typeof clip.writeText !== "function") { showCopyNote("대화 ID를 복사하지 못했습니다.", true); return; }
      try {
        await clip.writeText(id);
        if (ctrl.snapshot().ai.workspace.active_id === id) showCopyNote("대화 ID를 복사했습니다.", false);
      } catch {
        if (ctrl.snapshot().ai.workspace.active_id === id) showCopyNote("대화 ID를 복사하지 못했습니다.", true);
      }
    }

    // ---- "대화 파일": the folders and files of artifacts/ of this conversation ----
    // The core lists one folder at a time (ai_session_artifacts: names, kinds, sizes); a file is a download from the
    // session-file route. The list is read only when the user opens the panel or a folder or presses 새로 고침, never on
    // a state. An answer for another conversation or folder, or one that comes after the panel closed, is dropped.
    const FILES_ROOT = "artifacts";
    let files = null; // { id, path, seq, loading, error, entries, more }
    let filesSeq = 0;
    const filesPath = h(doc, "p", { cls: "shell-files-path", attrs: { dir: "auto", "data-role": "conversation-files-path" } });
    const filesUp = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "상위 폴더", attrs: { type: "button", "data-role": "conversation-files-up" } });
    const filesRefresh = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "새로 고침", attrs: { type: "button", "data-role": "conversation-files-refresh" } });
    const filesClose = iconButton(doc, "close", "대화 파일 닫기", "conversation-files-close");
    const binaryArtifactAdd = typeof opts.api?.addSessionArtifact === "function";
    // The legacy JSON command has a smaller limit because it encodes the body as base64.
    const ADD_MAX_MIB = binaryArtifactAdd ? 16 : 1;
    const ADD_MAX_BYTES = ADD_MAX_MIB * 1024 * 1024;
    const ADD_LIMIT_TEXT = `${ADD_MAX_MIB} MiB(${ADD_MAX_BYTES.toLocaleString("ko-KR")}바이트)`;
    const ADD_REVIEW_PAGE_SIZE = 20;
    const filesAdd = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "파일 추가",
      attrs: { type: "button", title: `이 폴더에 내 PC의 파일 추가 (파일당 최대 ${ADD_LIMIT_TEXT})`, "data-role": "conversation-files-add" },
    });
    const filesNew = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "새 폴더",
      attrs: { type: "button", title: "지금 보이는 폴더 안에 빈 폴더 만들기", "data-role": "conversation-files-new-folder" },
    });
    const filesAddInput = h(doc, "input", { attrs: { type: "file", multiple: "", "aria-label": "추가할 파일", "data-role": "conversation-files-add-input" } });
    filesAddInput.hidden = true;
    const filesAddHolder = h(doc, "div", { attrs: { "data-role": "conversation-file-add-holder" } });
    const filesAddProblem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", "data-role": "conversation-file-add-error" } });
    filesAddProblem.hidden = true;
    const filesAddDone = h(doc, "p", { cls: "shell-files-status", attrs: { role: "status", "aria-live": "polite", "data-role": "conversation-file-add-done" } });
    filesAddDone.hidden = true;
    const filesStatus = h(doc, "p", { cls: "shell-files-status", attrs: { role: "status", "aria-live": "polite", "data-role": "conversation-files-status" } });
    const filesList = h(doc, "ul", { cls: "shell-files-list", attrs: { "data-role": "conversation-files-list" } });
    // "더 보기": the next page of the same folder, asked after the last entry the panel has (never by a count).
    const filesMore = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "더 보기",
      attrs: { type: "button", title: "이 폴더의 다음 항목 보기", "data-role": "conversation-files-more" },
    });
    filesMore.hidden = true;
    const filesMoreProblem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-files-more-error" } });
    filesMoreProblem.hidden = true;
    // "휴지통": the private trash of this conversation.
    const filesTrashToggle = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "휴지통",
      attrs: { type: "button", title: "이 대화에서 휴지통으로 옮긴 파일 보기", "aria-pressed": "false", "data-role": "conversation-files-trash-open" },
    });
    const filesNotice = h(doc, "p", { cls: "shell-files-status", attrs: { role: "status", "aria-live": "polite", dir: "auto", "data-role": "conversation-files-notice" } });
    filesNotice.hidden = true;
    const trashStatus = h(doc, "p", { cls: "shell-files-status", attrs: { role: "status", "aria-live": "polite", "data-role": "conversation-trash-status" } });
    const trashProblem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-trash-error" } });
    trashProblem.hidden = true;
    const trashList = h(doc, "ul", { cls: "shell-files-list", attrs: { "data-role": "conversation-trash-list" } });
    // "더 보기" of the trash: older items, asked after the last one shown (its time and id), never by a count.
    const trashMore = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "더 보기",
      attrs: { type: "button", title: "휴지통의 이전 항목 보기", "data-role": "conversation-trash-more" },
    });
    trashMore.hidden = true;
    const trashMoreProblem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-trash-more-error" } });
    trashMoreProblem.hidden = true;
    const trashBox = h(doc, "section", { cls: "shell-files-trash", attrs: { "aria-label": "휴지통", "data-role": "conversation-trash" } }, [
      h(doc, "p", { cls: "shell-files-title", text: "휴지통" }),
      h(doc, "p", { cls: "shell-files-status", text: "파일을 복원하면 이 대화의 원래 폴더로 돌아갑니다.", attrs: { "data-role": "conversation-trash-note" } }),
      trashStatus, trashProblem, trashList, trashMoreProblem, trashMore,
    ]);
    trashBox.hidden = true;
    const filesMoveNote = h(doc, "p", { cls: "shell-files-status", attrs: { tabindex: "-1", "data-role": "conversation-files-move-note" } });
    const filesMoveConfirm = h(doc, "button", {
      cls: "ui-button ui-button--sm", text: "여기로 이동",
      attrs: { type: "button", "data-role": "conversation-files-move-confirm" },
    });
    const filesMoveCancel = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "취소",
      attrs: { type: "button", "data-role": "conversation-files-move-cancel" },
    });
    const filesMoveProblem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", "data-role": "conversation-files-move-error" } });
    const filesMoveBox = h(doc, "div", { cls: "shell-files-add", attrs: { role: "group", "aria-label": "이동할 폴더 선택", "data-role": "conversation-files-move" } }, [
      filesMoveNote, h(doc, "div", { cls: "shell-files-rename" }, [filesMoveConfirm, filesMoveCancel]), filesMoveProblem,
    ]);
    filesMoveBox.hidden = true;
    const filesBox = h(doc, "section", { cls: "shell-files", attrs: { "aria-label": "대화 파일", "data-role": "conversation-files" } }, [
      h(doc, "div", { cls: "shell-files-head" }, [h(doc, "p", { cls: "shell-files-title", text: "대화 파일" }), filesPath, filesUp, filesRefresh, filesAdd, filesNew, filesTrashToggle, filesClose]),
      filesAddInput, filesAddHolder, filesAddProblem, filesAddDone, filesMoveBox, filesNotice, filesStatus, filesList, filesMoreProblem, filesMore, trashBox,
    ]);
    filesBox.hidden = true;

    const fileSize = (n) => (n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`);
    function closeFiles() {
      if (!files) return;
      clearFileBatch();
      clearFilePreview();
      files = null;
      filesSeq += 1;
      paintFiles();
    }
    win.addEventListener?.("pagehide", () => { if (files?.adding || files?.batch) closeFiles(); });
    // Keep the panel in place while a file operation waits for its answer.
    const filesBusy = () => !!(files && (files.editing?.editor.busy || files.adding?.busy || files.batch
      || (files.making && files.making.busy) || files.moving?.busy
      || files.trash?.restoring || files.trash?.purge?.busy));
    function loadFiles(id, path, changedPath = "", moving = null) {
      if (changedPath) {
        // A card changed this folder. Keep the other rows and their drafts while rereading it.
        const name = changedPath.slice(path.length + 1);
        files.entries = files.entries.filter((entry) => entry.kind !== "file" || entry.name !== name);
        if (files.editing?.path === changedPath && files.editing.entryKind === "file") files.editing = null;
        if (files.preview?.path === changedPath) clearFilePreview();
        files.paging = null;
        files.pageError = "";
      } else {
        clearFileBatch();
        clearFilePreview();
        // An open trash view stays open while the same conversation reads another folder.
        const trash = files?.id === id ? files.trash : null;
        if (trash) trash.purge = null;
        files = {
          id, path, seq: ++filesSeq, loading: true, error: "", entries: [], more: false, scanCapped: false,
          paging: null, pageError: "", editing: null, adding: null, batch: null, making: null, moving, addError: "", added: "", trash, notice: "",
        };
      }
      const read = {};
      files.reading = read;
      paintFiles();
      const settle = (reply) => {
        if (files?.reading !== read) return;
        if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
        const listing = reply?.ok ? reply.listing : null;
        const keepRows = !!changedPath && !files.loading && !files.error;
        files.loading = false;
        files.reading = null;
        if (listing && Array.isArray(listing.entries)) {
          const found = new Set(listing.entries.map(entryKey));
          const older = keepRows && listing.more ? files.entries.filter((entry) => !found.has(entryKey(entry))) : [];
          files.entries = [...listing.entries, ...older];
          files.more = listing.more === true;
          files.scanCapped = listing.scan_capped === true;
          files.error = "";
        } else {
          const error = str(reply?.error) || "폴더를 열지 못했습니다.";
          if (keepRows) files.pageError = error;
          else files.error = error;
        }
        paintFiles();
      };
      // A refusal is the panel's to show: `query` raises no error banner over the page.
      const command = { type: "ai_session_artifacts", conversation_id: id, path };
      const asked = typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command);
      return Promise.resolve(asked).then(settle, () => settle(null));
    }
    // 더 보기: one request at a time (a second click while one waits does nothing). The answer is used only if the panel
    // still shows the same listing (same load, conversation and folder, same request); it is appended without any entry
    // already shown. A failed request keeps what is shown and leaves 더 보기 for another try.
    const entryKey = (entry) => `${entry && entry.kind === "folder" ? "d" : "f"}:${str(entry && entry.name)}`;
    function loadMoreFiles() {
      if (!files || files.loading || files.reading || files.error || !files.more || files.paging || filesBusy()) return null;
      const { id, path, seq } = files;
      const last = files.entries[files.entries.length - 1];
      if (!last || (last.kind !== "folder" && last.kind !== "file") || !str(last.name)) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return null; }
      const token = {};
      files.paging = token;
      files.pageError = "";
      paintFiles();
      const settle = (reply) => {
        if (!files || files.seq !== seq || files.id !== id || files.path !== path || files.paging !== token) return;
        if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
        files.paging = null;
        const listing = reply && reply.ok ? reply.listing : null;
        if (listing && Array.isArray(listing.entries) && listing.path === path) {
          const have = new Set(files.entries.map(entryKey));
          const previousCount = have.size;
          for (const entry of listing.entries) {
            const key = entryKey(entry);
            if (!have.has(key)) { have.add(key); files.entries.push(entry); }
          }
          files.more = listing.more === true && have.size > previousCount;
          files.scanCapped = files.scanCapped || listing.scan_capped === true;
        } else files.pageError = reply && typeof reply.error === "string" && reply.error ? reply.error : "다음 항목을 불러오지 못했습니다.";
        paintFiles();
      };
      const command = { type: "ai_session_artifacts", conversation_id: id, path, after_kind: last.kind, after_name: str(last.name) };
      const asked = typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command);
      return Promise.resolve(asked).then(settle, () => settle(null));
    }
    filesMore.addEventListener("click", () => loadMoreFiles());
    // The conversation the menu was built for, and only while it is the one on the screen.
    function openFiles(id) {
      const snap = ctrl.snapshot();
      const current = currentOf(snap.ai.workspace);
      if (!headed(snap) || !current || current.id !== id || !V.v1Session(snap.ai) || V.activeSubagent(snap.ai)) return null;
      if (files?.batch) { files.batch.cancel.focus(); return null; }
      return loadFiles(id, FILES_ROOT);
    }
    function openFolder(id, path) {
      if (!files || files.id !== id || files.loading || filesBusy()) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return null; }
      const moving = files.moving;
      if (moving) {
        if (insideMovingFolder(moving, path)) return null;
        moving.error = "";
      }
      return loadFiles(id, path, "", moving);
    }
    filesUp.addEventListener("click", () => {
      if (!files || files.path === FILES_ROOT) return null;
      return openFolder(files.id, files.path.slice(0, files.path.lastIndexOf("/")));
    });
    filesRefresh.addEventListener("click", () => (files ? openFolder(files.id, files.path) : null));
    filesClose.addEventListener("click", () => { closeFiles(); menuButtonEl.focus(); });
    filesBox.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || composing(event) || !files) return;
      halt(event);
      if (files.moving) { cancelFileMove(); return; }
      if (files.batch) { cancelFileBatch(files.batch); return; }
      closeFiles();
      menuButtonEl.focus();
    });
    // One entry: a folder opens in the panel, a file is a download of the session-file route. A name the core would not
    // give (empty, a dot name, a separator) is left out.
    function fileEntry(id, base, entry) {
      const name = str(entry && entry.name);
      if (!name || name === "." || name === ".." || /[\\/]/.test(name)) return null;
      const path = `${base}/${name}`;
      const entryKind = entry.kind;
      if (entryKind !== "folder" && entryKind !== "file") return null;
      const key = entryKey(entry);
      if (files?.editing?.key === key) return files.editing.editor.el;
      const label = h(doc, "span", { cls: "ui-row-label", text: name, attrs: { dir: "auto" } });
      const kids = [icon(doc, entryKind), label];
      if (entryKind === "file" && Number.isFinite(entry.size) && entry.size >= 0) kids.push(h(doc, "span", { cls: "shell-files-size", text: fileSize(entry.size) }));
      const folder = entryKind === "folder" ? h(doc, "button", {
        cls: "ui-row shell-files-entry",
        attrs: { type: "button", title: path, "data-role": "conversation-folder-open" },
      }, kids) : null;
      if (folder) {
        folder.disabled = filesBusy() || !!files.moving && insideMovingFolder(files.moving, path);
        folder.addEventListener("click", () => {
          if (filesList.contains(folder)) return openFolder(id, path);
        });
      }
      if (files.moving) {
        return h(doc, "li", { cls: "shell-files-item" }, [folder || h(doc, "span", { cls: "ui-row shell-files-entry" }, kids)]);
      }
      const rename = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: "이름 변경",
        attrs: { type: "button", "aria-label": `${name} 이름 변경`, "data-role": `conversation-${entryKind}-rename` },
      });
      rename.disabled = filesBusy();
      rename.addEventListener("click", () => startFileEdit("rename", id, path, entry, rename));
      const move = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: "이동",
        attrs: { type: "button", "aria-label": `${name} 이동`, "data-role": `conversation-${entryKind}-move` },
      });
      move.disabled = filesBusy();
      move.addEventListener("click", () => startFileMove(id, path, entry, move));
      if (folder) {
        fileEditButtons.set(key, { rename, move });
        return h(doc, "li", { cls: "shell-files-item" }, [folder, rename, move]);
      }
      const link = h(doc, "a", {
        cls: "ui-row shell-files-entry",
        attrs: { href: sessionViewApi().fileUrl(id, path), download: name, title: path, "data-role": "conversation-file-download" },
      }, kids);
      sessionViewApi().bindFileDownload(doc, win, link, id, path,
        () => files?.id === id && files.path === base && ctrl.snapshot().ai.workspace.active_id === id);
      const toTrash = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: "휴지통으로",
        attrs: { type: "button", "aria-label": `${name} 휴지통으로 옮기기`, "data-role": "conversation-file-trash" },
      });
      toTrash.disabled = filesBusy();
      toTrash.addEventListener("click", () => startFileEdit("trash", id, path, entry, toTrash));
      fileEditButtons.set(key, { rename, move, trash: toTrash });
      const row = h(doc, "li", { cls: "shell-files-item" }, [link]);
      const preview = files?.preview?.path === path ? files.preview : null;
      const { FILE_TEXT_PREVIEWS, imagePreviewable } = sessionViewApi();
      const image = imagePreviewable(path);
      const kind = image ? "image" : Object.keys(FILE_TEXT_PREVIEWS).find((kind) => FILE_TEXT_PREVIEWS[kind].canRead(path));
      if (kind) {
        const previewLabel = image ? "이미지 미리보기" : FILE_TEXT_PREVIEWS[kind].label;
        const button = h(doc, "button", {
          cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: previewLabel,
          attrs: { type: "button", "aria-label": `${name} ${previewLabel}`, "aria-expanded": String(!!preview), "data-role": "conversation-file-preview-open", "data-path": path },
        });
        button.disabled = filesBusy();
        button.addEventListener("click", () => { void openFilePreview(id, base, path, row, button, kind); });
        row.appendChild(button);
        if (preview) preview.button = button;
      }
      row.appendChild(rename);
      row.appendChild(move);
      row.appendChild(toTrash);
      if (preview) row.appendChild(preview.panel);
      return row;
    }

    function clearFilePreview() {
      const preview = files?.preview;
      if (!preview) return;
      files.preview = null;
      preview.abort?.abort();
      preview.img?.removeAttribute("src");
      preview.button.setAttribute("aria-expanded", "false");
      preview.panel.parentNode?.removeChild(preview.panel);
    }

    async function openFilePreview(id, base, path, row, button, kind) {
      if (!files || files.id !== id || files.path !== base || files.loading || filesBusy() ||
          ctrl.snapshot().ai.workspace.active_id !== id || row.parentNode !== filesList) return;
      const alreadyOpen = files.preview?.path === path;
      clearFilePreview();
      if (alreadyOpen) return;

      const image = kind === "image";
      const body = image
        ? h(doc, "img", { cls: "session-image-preview-img", attrs: { alt: path.slice(base.length + 1), decoding: "async", "data-role": "conversation-file-preview-img" } })
        : h(doc, "pre", { cls: "session-file-preview-text", attrs: { dir: "auto", tabindex: "0", "data-role": "conversation-file-preview-text" } });
      if (image) body.hidden = true;
      const { FILE_TEXT_PREVIEWS, loadImagePreview } = sessionViewApi();
      const note = h(doc, "p", { cls: "session-note muted", text: image ? "불러오는 중…" : FILE_TEXT_PREVIEWS[kind].loading, attrs: { role: "status", "data-role": "conversation-file-preview-note" } });
      const close = h(doc, "button", { cls: "ui-button ui-button--sm", text: "닫기", attrs: { type: "button", "data-role": "conversation-file-preview-close" } });
      const panel = h(doc, "div", { cls: "session-file-preview-box", attrs: { "data-role": "conversation-file-preview", ...(kind === "text" ? {} : { "data-kind": kind }) } }, [body, note, close]);
      const abort = !image && typeof AbortController === "function" ? new AbortController() : null;
      const preview = { path, button, panel, abort, img: image ? body : null };
      files.preview = preview;
      button.setAttribute("aria-expanded", "true");
      close.addEventListener("click", () => {
        if (files?.preview !== preview) return;
        clearFilePreview();
        preview.button.focus();
      });
      row.appendChild(panel);

      const current = () => files?.preview === preview && ctrl.snapshot().ai.workspace.active_id === id;
      if (image) {
        loadImagePreview(body, note, id, path, current);
        return;
      }
      const result = await FILE_TEXT_PREVIEWS[kind].read(win, id, path, abort?.signal);
      if (!current()) return;
      setText(body, result.text);
      setText(note, result.note);
      note.hidden = !result.note;
    }

    // ---- Rename a file or folder in place, or confirm moving a file to the trash ----
    const fileEditButtons = new Map(); // entry key -> this listing's controls
    function startFileEdit(kind, id, path, entry, opener) {
      if (!files || files.id !== id || files.loading || files.moving || filesBusy() || !filesList.contains(opener)) return null;
      const active = () => ctrl.snapshot().ai.workspace.active_id === id;
      if (!active()) { closeFiles(); return null; }
      const key = entryKey(entry);
      const entryKind = entry.kind;
      if (files.preview?.path === path) clearFilePreview();
      files.adding = null;
      files.making = null;
      files.addError = "";
      files.added = "";
      files.notice = "";
      const editor = sessionViewApi().createArtifactEditor(doc, ctrl, {
        kind, id, path, name: entry.name, entryKind, tag: "li",
        current: () => files?.editing?.editor === editor && active(),
        onBusy: paintFiles,
        onCancel() {
          files.editing = null;
          paintFiles();
          fileEditButtons.get(key)?.[kind]?.focus();
        },
        onSuccess() {
          const openTrash = kind === "trash" && !!files.trash;
          loadFiles(id, files.path);
          if (kind !== "trash") return;
          files.notice = "'" + path + "' 파일을 휴지통으로 옮겼습니다. '휴지통'에서 복원할 수 있습니다.";
          if (openTrash) loadTrash(id); else paintFiles();
          filesTrashToggle.focus();
        },
      });
      files.editing = { key, path, entryKind, editor };
      paintFiles();
      editor.focus();
      return null;
    }
    function refreshFilesAfterCardEdit(id, path, kind) {
      if (files?.id !== id || ctrl.snapshot().ai.workspace.active_id !== id) return;
      if (kind === "trash" && files.trash) files.trash.refreshPending = true;
      if (files.path === path.slice(0, path.lastIndexOf("/"))) loadFiles(id, files.path, path);
      else paintFiles();
    }

    function insideMovingFolder(moving, path) {
      return moving.entry.kind === "folder" && (path === moving.path || path.startsWith(moving.path + "/"));
    }
    function startFileMove(id, path, entry, opener) {
      if (!canAdd() || files.id !== id || !filesList.contains(opener)) return;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
      const { seq, entries, more, scanCapped, pageError } = files;
      const origin = { path: files.path, seq, entries: entries.slice(), more, scanCapped, pageError };
      clearFilePreview();
      pickerFolder = null;
      files.editing = null;
      files.adding = null;
      files.making = null;
      files.added = "";
      files.addError = "";
      files.notice = "";
      files.moving = { origin, path, entry, busy: false, error: "" };
      paintFiles();
      filesMoveNote.focus();
    }
    function cancelFileMove() {
      const moving = files?.moving;
      if (!moving || moving.busy) return;
      if (files.seq !== moving.origin.seq) {
        // Cancel restores the pages visible at the start and invalidates pending destination reads.
        files = { ...files, ...moving.origin, seq: ++filesSeq, loading: false, error: "", reading: null, paging: null };
      }
      files.moving = null;
      paintFiles();
      fileEditButtons.get(entryKey(moving.entry))?.move.focus();
    }
    function canConfirmFileMove() {
      const moving = files?.moving;
      return !!moving && !files.loading && !files.reading && !files.error && !filesBusy()
        && files.path !== moving.origin.path && !insideMovingFolder(moving, files.path);
    }
    async function confirmFileMove() {
      if (!canConfirmFileMove()) return;
      const { id, path: destination, moving } = files;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
      moving.busy = true;
      moving.error = "";
      paintFiles();
      const command = { type: "ai_session_artifact_move", conversation_id: id, path: moving.path, destination, entry_kind: moving.entry.kind };
      let reply = null;
      try { reply = await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)); } catch { reply = null; }
      if (files?.moving !== moving) return;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
      if (reply?.ok) {
        const movedPath = str(reply.moved?.path) || `${destination}/${moving.entry.name}`;
        const read = loadFiles(id, destination);
        const target = files;
        files.notice = `'${movedPath}'으로 이동했습니다.`;
        await read;
        if (files === target) fileEditButtons.get(entryKey(moving.entry))?.move.focus();
        return;
      }
      moving.busy = false;
      moving.error = str(reply?.error) || "항목을 이동하지 못했습니다.";
      paintFiles();
      filesMoveConfirm.focus();
    }
    filesMoveCancel.addEventListener("click", cancelFileMove);
    filesMoveConfirm.addEventListener("click", confirmFileMove);
    function paintFileMove() {
      const moving = files?.moving;
      filesMoveBox.hidden = !moving;
      if (!moving) return;
      const item = moving.entry.kind === "folder" ? "폴더를" : "파일을";
      setText(filesMoveNote, `'${moving.entry.name}' ${item} 이동할 폴더를 선택해 주세요.`);
      setText(filesMoveConfirm, moving.busy ? "이동 중…" : "여기로 이동");
      filesMoveConfirm.disabled = !canConfirmFileMove();
      filesMoveCancel.disabled = moving.busy;
      setText(filesMoveProblem, moving.error);
      filesMoveProblem.hidden = !moving.error;
    }

    function loadTrash(id, preserve = false) {
      // Drop answers for an older read. When a card added an item, preserve other rows and their drafts.
      const t = preserve ? files.trash : { id, loading: true, error: "", items: [], more: false, scanCapped: false, paging: null, pageError: "", restoring: "", purge: null, problem: "" };
      files.trash = t;
      const read = {};
      t.reading = read;
      t.refreshPending = false;
      t.paging = null;
      t.pageError = "";
      paintFiles();
      const settle = (reply) => {
        if (files?.trash !== t || t.reading !== read) return;
        if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
        const found = reply?.ok && Array.isArray(reply.trash?.items) ? reply.trash : null;
        const keepRows = preserve && !t.loading && !t.error;
        t.loading = false;
        t.reading = null;
        if (found) {
          const previous = new Map(t.items.map((item) => [item.id, item]));
          const fresh = new Map();
          for (const item of found.items) {
            const key = str(item?.id);
            if (key && !fresh.has(key)) fresh.set(key, previous.get(key) || item);
          }
          const older = keepRows && found.more ? t.items.filter((item) => !fresh.has(item.id)) : [];
          t.items = [...fresh.values(), ...older];
          t.more = found.more === true;
          t.scanCapped = found.scan_capped === true;
          t.error = "";
        } else {
          const error = str(reply?.error) || "휴지통을 열지 못했습니다.";
          if (keepRows) t.pageError = error;
          else t.error = error;
        }
        paintFiles();
      };
      const command = { type: "ai_session_artifact_trash_list", conversation_id: id };
      const asked = typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command);
      return Promise.resolve(asked).then(settle, () => settle(null));
    }
    // 더 보기 of the trash: one request at a time, asked after the last item shown. The answer counts only for the same
    // view and request; items already shown are skipped; a failed request keeps the rows and leaves 더 보기 for a retry.
    function loadMoreTrash() {
      const t = files && files.trash;
      if (!t || t.loading || t.reading || t.error || !t.more || t.paging || t.alt || t.purge || filesBusy()) return null;
      const id = t.id;
      const last = t.items[t.items.length - 1];
      const lastId = str(last && last.id);
      if (!/^[0-9a-f]{32}$/.test(lastId) || !Number.isSafeInteger(last.trashed_at) || last.trashed_at < 0) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return null; }
      const token = {};
      t.paging = token;
      t.pageError = "";
      paintFiles();
      const settle = (reply) => {
        if (!files || files.trash !== t || t.paging !== token) return;
        if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
        t.paging = null;
        const found = reply && reply.ok && reply.trash && Array.isArray(reply.trash.items) ? reply.trash : null;
        if (found) {
          const have = new Set(t.items.map((item) => str(item && item.id)));
          const before = have.size;
          for (const item of found.items) {
            const key = str(item && item.id);
            if (key && !have.has(key)) { have.add(key); t.items.push(item); }
          }
          t.more = found.more === true && have.size > before;
          t.scanCapped = t.scanCapped || found.scan_capped === true;
        } else t.pageError = reply && typeof reply.error === "string" && reply.error ? reply.error : "다음 항목을 불러오지 못했습니다.";
        paintFiles();
      };
      const command = { type: "ai_session_artifact_trash_list", conversation_id: id, after_trashed_at: last.trashed_at, after_id: lastId };
      const asked = typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command);
      return Promise.resolve(asked).then(settle, () => settle(null));
    }
    trashMore.addEventListener("click", () => loadMoreTrash());
    filesTrashToggle.addEventListener("click", () => {
      if (!files || files.loading || files.moving || filesBusy()) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== files.id) { closeFiles(); return null; }
      if (files.preview?.img) clearFilePreview();
      if (files.trash) { files.trash = null; paintFiles(); return null; }
      return loadTrash(files.id);
    });
    // "다른 이름으로 복원": the same restore with one more leaf name, into the old folder only. The field sits in the
    // row, so a refusal (taken name, bad name, folder gone) keeps what was typed and the item stays in the trash.
    const altButtons = new Map();
    function startAltRestore(t, item) {
      if (!files || files.trash !== t || t.loading || t.purge || filesBusy()) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== t.id) { closeFiles(); return null; }
      const from = item.path.slice(item.path.lastIndexOf("/") + 1);
      const input = h(doc, "input", {
        cls: "shell-files-rename-input",
        attrs: { type: "text", "aria-label": `${item.path}을 복원할 새 이름`, autocomplete: "off", maxlength: "255", dir: "auto", "data-role": "conversation-trash-name-input" },
      });
      input.value = from;
      const confirm = h(doc, "button", { cls: "ui-button ui-button--sm", text: "이 이름으로 복원", attrs: { type: "button", "data-role": "conversation-trash-name-confirm" } });
      const cancel = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "conversation-trash-name-cancel" } });
      const problem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-trash-name-error" } });
      problem.hidden = true;
      const kids = [icon(doc, "file"), h(doc, "span", { cls: "ui-row-label", text: item.path, attrs: { dir: "auto", title: item.path } })];
      if (Number.isFinite(item.size) && item.size >= 0) kids.push(h(doc, "span", { cls: "shell-files-size", text: fileSize(item.size) }));
      const li = h(doc, "li", { cls: "shell-files-item shell-files-item--editing", attrs: { "data-role": "conversation-trash-item" } }, [
        h(doc, "span", { cls: "ui-row shell-files-entry" }, kids),
        h(doc, "div", { cls: "shell-files-rename" }, [input, confirm, cancel]), problem,
      ]);
      const a = { itemId: item.id, item, from, li, input, confirm, cancel, problem, busy: false, error: "" };
      input.addEventListener("keydown", (event) => {
        if (composing(event)) return;
        if (event.key === "Escape") { halt(event); cancelAltRestore(t, a); } else if (event.key === "Enter") { halt(event); confirmAltRestore(t, a); }
      });
      confirm.addEventListener("click", () => confirmAltRestore(t, a));
      cancel.addEventListener("click", () => cancelAltRestore(t, a));
      t.alt = a;
      t.problem = "";
      files.notice = "";
      paintFiles();
      input.focus();
      if (typeof input.select === "function") input.select();
      return null;
    }
    function cancelAltRestore(t, a) {
      if (!files || files.trash !== t || t.alt !== a || a.busy) return;
      t.alt = null;
      paintFiles();
      const back = altButtons.get(a.itemId);
      if (back) back.focus();
    }
    function confirmAltRestore(t, a) {
      if (!files || files.trash !== t || t.alt !== a || a.busy || t.loading || filesBusy()) return null;
      const value = a.input.value.trim();
      if (!value) { a.error = "새 이름을 입력해 주세요."; paintFiles(); a.input.focus(); return null; }
      a.busy = true;
      a.error = "";
      return restoreTrashItem(t, a.item, { alt: a, name: value });
    }
    async function restoreTrashItem(t, item, as) {
      if (!files || files.trash !== t || t.loading || t.purge || filesBusy()) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== t.id) { closeFiles(); return null; }
      t.restoring = item.id;
      t.problem = "";
      files.notice = "";
      paintFiles();
      const command = { type: "ai_session_artifact_restore", conversation_id: t.id, id: item.id };
      if (as) command.new_name = as.name;
      let reply = null;
      try { reply = await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)); } catch { reply = null; }
      if (!files || files.trash !== t) return reply;
      if (ctrl.snapshot().ai.workspace.active_id !== t.id) { closeFiles(); return reply; }
      t.restoring = "";
      if (reply && reply.ok) {
        const where = str(reply.restored && reply.restored.path) || item.path;
        loadFiles(t.id, files.path);
        files.notice = as ? `'${where}' 파일을 새 이름으로 복원했습니다.` : `'${where}' 파일을 원래 자리로 복원했습니다.`;
        loadTrash(t.id);
        filesTrashToggle.focus();
        return reply;
      }
      const why = reply && typeof reply.error === "string" && reply.error ? reply.error : "파일을 복원하지 못했습니다.";
      if (as && t.alt === as.alt) {
        // Kept as typed, with the reason beside the field; the item is still in the trash.
        as.alt.busy = false;
        as.alt.error = why;
        paintFiles();
        as.alt.input.focus();
        return reply;
      }
      t.problem = `'${item.path}': ${why}`;
      paintFiles();
      return reply;
    }
    const purgeButtons = new Map();
    let trashDateFormat;
    const trashTime = (item) => {
      if (!Number.isSafeInteger(item.trashed_at) || item.trashed_at < 0) return "";
      const at = new Date(item.trashed_at);
      if (!Number.isFinite(at.getTime())) return "";
      trashDateFormat ||= new Intl.DateTimeFormat("ko-KR", {
        year: "numeric", month: "numeric", day: "numeric",
        hour: "numeric", minute: "numeric", second: "numeric", fractionalSecondDigits: 3,
      });
      return trashDateFormat.format(at);
    };
    function startTrashPurge(t, item, button, time) {
      if (!files || files.trash !== t || files.loading || t.loading || t.paging || t.purge || filesBusy()
        || purgeButtons.get(item.id) !== button || !t.items.includes(item)) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== t.id) { closeFiles(); return null; }
      const yes = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--danger ui-button--sm", text: "영구 삭제",
        attrs: { type: "button", "data-role": "conversation-trash-purge-confirm" },
      });
      const no = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm", text: "취소",
        attrs: { type: "button", "data-role": "conversation-trash-purge-cancel" },
      });
      const question = h(doc, "p", {
        cls: "shell-files-status",
        text: `'${item.path}' 파일을 영구 삭제할까요? 영구 삭제한 파일은 복원할 수 없습니다.`,
        attrs: { dir: "auto", "data-role": "conversation-trash-purge-question" },
      });
      const problem = h(doc, "p", {
        cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-trash-purge-error" },
      });
      const detail = [question];
      if (time) detail.push(h(doc, "p", { cls: "shell-files-status", text: `휴지통으로 옮긴 시각 ${time}` }));
      const form = h(doc, "div", {
        cls: "shell-files-item shell-files-item--editing",
        attrs: { role: "group", "aria-label": `${item.path} 영구 삭제 확인`, "data-role": "conversation-trash-purge-form" },
      }, [...detail, h(doc, "div", { cls: "shell-files-rename" }, [no, yes]), problem]);
      const li = h(doc, "li", { attrs: { "data-role": "conversation-trash-item", "data-id": item.id } }, [form]);
      const p = { item, li, yes, no, problem, busy: false, error: "" };
      form.addEventListener("keydown", (event) => {
        if (event.key === "Escape") { halt(event); cancelTrashPurge(t, p); }
      });
      yes.addEventListener("click", () => confirmTrashPurge(t, p));
      no.addEventListener("click", () => cancelTrashPurge(t, p));
      t.alt = null;
      t.purge = p;
      t.problem = "";
      files.notice = "";
      paintFiles();
      no.focus();
      return null;
    }
    function cancelTrashPurge(t, p) {
      if (!files || files.trash !== t || t.purge !== p || p.busy) return;
      t.purge = null;
      paintFiles();
      purgeButtons.get(p.item.id)?.focus();
    }
    async function confirmTrashPurge(t, p) {
      if (!files || files.trash !== t || files.loading || t.purge !== p || !t.items.includes(p.item) || filesBusy()) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== t.id) { closeFiles(); return null; }
      p.busy = true;
      p.error = "";
      paintFiles();
      const command = { type: "ai_session_artifact_purge", conversation_id: t.id, id: p.item.id };
      let reply = null;
      try { reply = await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)); } catch { reply = null; }
      if (!files || files.trash !== t || t.purge !== p) return reply;
      if (ctrl.snapshot().ai.workspace.active_id !== t.id) { closeFiles(); return reply; }
      if (reply?.ok && reply.purged?.id === p.item.id) {
        t.purge = null;
        t.items = t.items.filter((item) => item.id !== p.item.id);
        files.notice = `'${p.item.path}' 파일을 영구 삭제했습니다.`;
        if (t.items.length === 0 && t.more) loadTrash(t.id);
        else if (t.reading) loadTrash(t.id, true);
        else paintFiles();
        filesTrashToggle.focus();
        return reply;
      }
      p.busy = false;
      p.error = str(reply?.error) || "파일을 영구 삭제하지 못했습니다.";
      paintFiles();
      p.no.focus();
      return reply;
    }
    function trashEntry(t, item) {
      const id = str(item && item.id);
      const path = str(item && item.path);
      if (!/^[0-9a-f]{32}$/.test(id) || !path.startsWith(`${FILES_ROOT}/`)) return null;
      const kids = [icon(doc, "file"), h(doc, "span", { cls: "ui-row-label", text: path, attrs: { dir: "auto", title: path } })];
      if (Number.isFinite(item.size) && item.size >= 0) kids.push(h(doc, "span", { cls: "shell-files-size", text: fileSize(item.size) }));
      const time = trashTime(item);
      const restore = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: t.restoring === id ? "복원 중…" : "복원",
        attrs: { type: "button", "aria-label": `${path} 복원`, "data-role": "conversation-trash-restore" },
      });
      restore.disabled = t.loading || !!t.purge || filesBusy();
      restore.addEventListener("click", () => restoreTrashItem(t, { id, path }));
      const alt = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: "다른 이름으로 복원",
        attrs: { type: "button", "aria-label": `${path} 다른 이름으로 복원`, "data-role": "conversation-trash-restore-as" },
      });
      alt.disabled = restore.disabled;
      alt.addEventListener("click", () => startAltRestore(t, { id, path, size: item.size }));
      altButtons.set(id, alt);
      const purge = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm shell-files-rename-button", text: "영구 삭제",
        attrs: { type: "button", "aria-label": `${path} 영구 삭제`, "data-role": "conversation-trash-purge" },
      });
      purge.disabled = restore.disabled || files.loading || !!t.paging;
      purge.addEventListener("click", () => startTrashPurge(t, item, purge, time));
      purgeButtons.set(id, purge);
      const row = [h(doc, "span", { cls: "ui-row shell-files-entry" }, kids), restore, alt, purge];
      if (time) row.push(h(doc, "span", { cls: "shell-files-trash-time", text: `휴지통으로 옮긴 시각 ${time}` }));
      return h(doc, "li", { cls: "shell-files-item", attrs: { "data-role": "conversation-trash-item", "data-id": id } }, row);
    }
    function paintAlt(a) {
      const busy = a.busy;
      a.input.disabled = busy;
      a.confirm.disabled = busy;
      a.cancel.disabled = busy;
      a.confirm.textContent = busy ? "복원 중…" : "이 이름으로 복원";
      setText(a.problem, a.error);
      a.problem.hidden = !a.error;
    }
    function paintTrash() {
      const t = files && files.trash;
      trashBox.hidden = !t || !!files.moving;
      filesTrashToggle.setAttribute("aria-pressed", t && !files.moving ? "true" : "false");
      filesTrashToggle.disabled = !files || files.loading || !!files.moving || filesBusy();
      const notice = (files && !files.loading && files.notice) || "";
      setText(filesNotice, notice);
      filesNotice.hidden = !notice;
      purgeButtons.clear();
      if (!t) { reconcile(trashList, []); setText(trashProblem, ""); trashProblem.hidden = true; trashMore.hidden = true; trashMoreProblem.hidden = true; return; }
      altButtons.clear();
      const alt = t.alt && !t.loading && !t.error && t.items.some((item) => item && item.id === t.alt.itemId) ? t.alt : null;
      if (!alt) t.alt = null;
      else paintAlt(alt);
      const purge = t.purge;
      if (purge) {
        purge.yes.disabled = files.loading || filesBusy();
        purge.no.disabled = purge.busy;
        purge.yes.textContent = purge.busy ? "영구 삭제 중…" : "영구 삭제";
        setText(purge.problem, purge.error);
        purge.problem.hidden = !purge.error;
      }
      const shown = t.loading || t.error ? [] : t.items.map((item) => {
        if (purge && item === purge.item) return purge.li;
        if (alt && item && item.id === alt.itemId) return alt.li;
        return trashEntry(t, item);
      }).filter(Boolean);
      const note = t.loading ? "휴지통을 불러오는 중입니다." : t.error ? t.error
        : shown.length === 0 ? (t.scanCapped ? "휴지통에 항목이 너무 많아 일부만 확인할 수 있고, 확인한 범위에는 보여 줄 항목이 없습니다." : "휴지통이 비어 있습니다.")
          : t.paging ? "이전 항목을 불러오는 중입니다."
            : t.scanCapped ? `휴지통에 항목이 너무 많아 일부만 확인할 수 있습니다. 보이는 ${shown.length}개가 전부가 아닐 수 있습니다.`
              : t.more ? `최근 ${shown.length}개를 보이고 있습니다. 더 보기로 이전 항목을 볼 수 있습니다.` : "";
      const canMore = !t.loading && !t.error && t.more && shown.length > 0;
      trashMore.hidden = !canMore;
      trashMore.disabled = !canMore || !!t.reading || !!t.paging || !!alt || !!purge || filesBusy();
      setText(trashMoreProblem, t.pageError || "");
      trashMoreProblem.hidden = !t.pageError;
      setText(trashStatus, note);
      trashStatus.hidden = !note;
      trashStatus.className = "shell-files-status" + (t.error ? " is-error" : "");
      setText(trashProblem, t.problem);
      trashProblem.hidden = !t.problem;
      reconcile(trashList, shown);
    }

    // ---- 파일 추가: review the selection, then write into the folder shown in the panel ----
    function canAdd() {
      return !!files && !files.loading && !files.error && !files.moving && !filesBusy();
    }
    let pickerFolder = null;
    filesAdd.addEventListener("click", () => {
      if (!canAdd()) return;
      if (ctrl.snapshot().ai.workspace.active_id !== files.id) { closeFiles(); return; }
      pickerFolder = files.seq;
      filesAddInput.click();
    });
    filesAddInput.addEventListener("change", () => {
      const current = files && files.seq === pickerFolder;
      const picked = current ? Array.from(filesAddInput.files || []) : [];
      filesAddInput.value = "";
      pickerFolder = null;
      if (!picked.length || !current || !canAdd()) return;
      const { id, path } = files;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return; }
      files.editing = null;
      files.making = null;
      files.notice = "";
      files.added = "";
      files.addError = "";
      files.adding = null;
      if (picked.length === 1) startFileAdd(id, path, picked[0]);
      else startFileBatch(id, path, picked);
    });
    const validAddSize = (size) => Number.isSafeInteger(size) && size >= 0;
    const addSizeText = (size) => validAddSize(size) ? `${size.toLocaleString("ko-KR")} B` : "크기 확인 불가";
    function addSizeError(size) {
      if (!validAddSize(size)) return "파일 크기를 확인할 수 없습니다.";
      return size > ADD_MAX_BYTES ? `파일이 너무 큽니다. ${ADD_LIMIT_TEXT} 이하의 파일만 추가할 수 있습니다.` : "";
    }
    function startFileAdd(id, path, file) {
      const size = Number(file.size);
      files.addError = addSizeError(size);
      if (files.addError) {
        paintFiles();
        return null;
      }
      const name = str(file.name);
      const input = h(doc, "input", {
        cls: "shell-files-rename-input",
        attrs: { type: "text", "aria-label": "추가할 파일 이름", autocomplete: "off", maxlength: "255", dir: "auto", "data-role": "conversation-file-add-name" },
      });
      input.value = name;
      const save = h(doc, "button", { cls: "ui-button ui-button--sm", text: "추가", attrs: { type: "button", "data-role": "conversation-file-add-save" } });
      const cancel = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "conversation-file-add-cancel" } });
      const note = h(doc, "p", {
        cls: "shell-files-status",
        text: `${path} 폴더에 추가합니다 (${addSizeText(size)}, 최대 ${ADD_LIMIT_TEXT}). 메시지에 첨부하거나 모델에 보내지 않습니다.`,
        attrs: { dir: "auto", "data-role": "conversation-file-add-note" },
      });
      const box = h(doc, "div", { cls: "shell-files-add", attrs: { role: "group", "aria-label": "파일 추가", "data-role": "conversation-file-add-form" } }, [
        h(doc, "div", { cls: "shell-files-rename" }, [icon(doc, "file"), input, save, cancel]), note,
      ]);
      const a = { id, path, file, size, busy: false, error: "", box, input, save, cancel };
      input.addEventListener("keydown", (event) => {
        if (composing(event)) return;
        if (event.key === "Escape") { halt(event); cancelFileAdd(a); } else if (event.key === "Enter") { halt(event); saveFileAdd(a); }
      });
      save.addEventListener("click", () => saveFileAdd(a));
      cancel.addEventListener("click", () => cancelFileAdd(a));
      files.adding = a;
      paintFiles();
      input.focus();
      return null;
    }
    function cancelFileAdd(a) {
      if (!files || files.adding !== a || a.busy) return;
      files.adding = null;
      paintFiles();
      filesAdd.focus();
    }
    function fileAddTargetCurrent(target) {
      if (files.id !== target.id || files.path !== target.path
          || (filesBox.isConnected ?? doc.getElementById("app")?.contains(filesBox)) === false
          || !filesAddHolder.contains(target.box) || ctrl.snapshot().ai.workspace.active_id !== target.id) {
        closeFiles();
        return false;
      }
      return true;
    }
    const addCurrent = (a) => files?.adding === a && fileAddTargetCurrent(a);
    function base64Of(bytes) {
      let binary = "";
      for (let at = 0; at < bytes.length; at += 8192) binary += String.fromCharCode(...bytes.subarray(at, at + 8192));
      return typeof win.btoa === "function" ? win.btoa(binary) : (r.btoa || btoa)(binary);
    }
    async function readFileAdd(file, expectedSize) {
      try {
        const bytes = await file.arrayBuffer();
        const error = addSizeError(bytes.byteLength);
        if (error) return { error, retry: false };
        if (bytes.byteLength !== expectedSize) {
          return { error: "선택한 파일과 읽은 파일의 크기가 다릅니다. 파일을 다시 선택해 주세요.", retry: false };
        }
        return { bytes };
      } catch {
        return { error: "파일을 읽지 못했습니다. 파일을 다시 선택해 주세요." };
      }
    }
    async function sendFileAdd({ id, path }, name, bytes) {
      try {
        if (binaryArtifactAdd) return await opts.api.addSessionArtifact(id, path, name, bytes);
        const command = { type: "ai_session_artifact_add", conversation_id: id, path, name, data_base64: base64Of(new Uint8Array(bytes)) };
        return await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command));
      } catch { return null; }
    }
    async function saveFileAdd(a) {
      if (!addCurrent(a) || a.busy) return null;
      const name = a.input.value.trim();
      if (!name) { a.error = "파일 이름을 입력해 주세요."; paintFiles(); return null; }
      a.busy = true;
      a.error = "";
      paintFiles();
      const fail = (text) => {
        a.busy = false;
        a.error = text;
        paintFiles();
        a.input.focus();
        return null;
      };
      const read = await readFileAdd(a.file, a.size);
      if (!addCurrent(a)) return null;
      if (read.error) return fail(read.error);
      const reply = await sendFileAdd(a, name, read.bytes);
      if (!addCurrent(a)) return reply;
      if (reply && reply.ok) {
        const added = str(reply.added && reply.added.name) || name;
        loadFiles(a.id, a.path);
        files.added = `'${added}' 파일을 추가했습니다.`;
        paintFiles();
        return reply;
      }
      fail(reply && typeof reply.error === "string" && reply.error ? reply.error : "파일을 추가하지 못했습니다.");
      return reply;
    }

    // Keep only one page of review rows in the DOM. After approval the cursor marks files already saved or skipped.
    function startFileBatch(id, path, items) {
      clearFilePreview();
      const total = items.length;
      const note = h(doc, "p", {
        cls: "shell-files-status", text: `${path} 폴더에 파일 ${total}개를 추가합니다. 파일당 최대 ${ADD_LIMIT_TEXT}입니다.`,
        attrs: { dir: "auto", tabindex: "-1", "data-role": "artifact-add-batch-note" },
      });
      const list = h(doc, "ul", { cls: "shell-files-list shell-files-add-batch-list", attrs: { tabindex: "0", "aria-label": "선택한 파일 이름과 크기" } });
      const previous = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm", text: "이전 파일 목록",
        attrs: { type: "button", "data-role": "artifact-add-batch-previous" },
      });
      const next = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm", text: "다음 파일 목록",
        attrs: { type: "button", "data-role": "artifact-add-batch-next" },
      });
      const range = h(doc, "span", { attrs: { "aria-live": "polite" } });
      const pages = h(doc, "div", { cls: "shell-files-rename shell-files-add-batch-actions" }, [previous, next, range]);
      const input = h(doc, "input", {
        cls: "shell-files-rename-input",
        attrs: { type: "text", "aria-label": "다시 시도할 파일 이름", autocomplete: "off", maxlength: "255", dir: "auto", "data-role": "artifact-add-batch-name" },
      });
      const confirm = h(doc, "button", { cls: "ui-button ui-button--sm", attrs: { type: "button", "data-role": "artifact-add-batch-confirm" } });
      const skip = h(doc, "button", {
        cls: "ui-button ui-button--outline ui-button--sm", text: "이 파일 건너뛰기",
        attrs: { type: "button", "data-role": "artifact-add-batch-skip" },
      });
      const cancel = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", attrs: { type: "button", "data-role": "artifact-add-batch-cancel" } });
      const status = h(doc, "p", { cls: "shell-files-status", attrs: { role: "status", dir: "auto", "data-role": "artifact-add-batch-status" } });
      const problem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "artifact-add-batch-error" } });
      const box = h(doc, "section", { cls: "shell-files-add", attrs: { "aria-label": "여러 파일 추가", "data-role": "artifact-add-batch" } }, [
        note, list, pages, status, problem, h(doc, "div", { cls: "shell-files-rename shell-files-add-batch-actions" }, [input, confirm, skip, cancel]),
      ]);
      const b = { id, path, items, total, index: 0, saved: 0, page: 0, phase: "review", name: "", error: "", retry: false,
        box, list, pages, range, previous, next, status, problem, input, confirm, skip, cancel };
      previous.addEventListener("click", () => turnBatchPage(b, -1));
      next.addEventListener("click", () => turnBatchPage(b, 1));
      confirm.addEventListener("click", () => runFileBatch(b));
      skip.addEventListener("click", () => runFileBatch(b, true));
      cancel.addEventListener("click", () => cancelFileBatch(b));
      input.addEventListener("keydown", (event) => {
        if (!composing(event) && event.key === "Enter") { halt(event); return runFileBatch(b); }
      });
      files.batch = b;
      paintBatchPage(b);
      paintFileBatch(b);
      paintFiles();
      note.focus();
    }
    function clearFileBatch() {
      if (!files?.batch) return;
      files.batch.items.length = 0;
      files.batch = null;
    }
    const batchCurrent = (b) => files?.batch === b && fileAddTargetCurrent(b);
    function turnBatchPage(b, step) {
      if (!batchCurrent(b) || b.phase !== "review") return;
      const page = b.page + step;
      if (page < 0 || page * ADD_REVIEW_PAGE_SIZE >= b.total) return;
      b.page = page;
      paintBatchPage(b);
      b.list.scrollTop = 0;
      b.list.focus();
    }
    function paintBatchPage(b) {
      const start = b.page * ADD_REVIEW_PAGE_SIZE;
      const end = Math.min(start + ADD_REVIEW_PAGE_SIZE, b.total);
      reconcile(b.list, b.items.slice(start, end).map((file) => {
        const name = str(file.name).trim() || "이름 없는 파일";
        const size = Number(file.size);
        const shownSize = addSizeText(size);
        return h(doc, "li", { cls: "shell-files-add-batch-file", attrs: { "data-role": "artifact-add-batch-file" } }, [
          h(doc, "span", { cls: "shell-files-add-batch-name", text: name, attrs: { dir: "auto" } }),
          h(doc, "span", { cls: "shell-files-size", text: addSizeError(size) ? `${shownSize} (추가 불가)` : shownSize }),
        ]);
      }));
      b.previous.disabled = start === 0;
      b.next.disabled = end === b.total;
      setText(b.range, `${start + 1}~${end} / ${b.total}개`);
    }
    function batchCounts(b) {
      return `${b.saved}개 추가, ${b.index - b.saved}개 건너뜀`;
    }
    function paintFileBatch(b) {
      const reviewing = b.phase === "review";
      const failed = b.phase === "failed";
      const stopping = b.phase === "stopping";
      b.list.hidden = !reviewing;
      b.pages.hidden = !reviewing || b.total <= ADD_REVIEW_PAGE_SIZE;
      b.input.hidden = !failed || !b.retry;
      b.confirm.hidden = !reviewing && b.input.hidden;
      b.confirm.disabled = b.confirm.hidden;
      b.skip.hidden = !failed;
      b.skip.disabled = !failed;
      b.cancel.disabled = stopping;
      setText(b.confirm, reviewing ? `${b.total}개 파일 추가` : "다시 시도");
      setText(b.cancel, reviewing ? "취소" : "남은 파일 추가 중단");
      b.status.hidden = reviewing;
      setText(b.status, reviewing ? "" : failed ? batchCounts(b)
        : stopping ? `${batchCounts(b)}. 현재 저장 중인 파일을 마치면 중단합니다.`
          : `${batchCounts(b)}. ${b.total}개 중 ${b.index + 1}번째 파일 ‘${b.name}’을 추가하는 중입니다.`);
      b.problem.hidden = !failed;
      setText(b.problem, failed ? `‘${str(b.items[b.index].name) || "이름 없는 파일"}’ 파일을 추가하지 못했습니다. ${b.error}` : "");
    }
    function failFileBatch(b, name, error, retry = true) {
      const focused = b.box.contains(doc.activeElement);
      b.phase = "failed";
      b.error = error;
      b.retry = retry;
      b.input.value = name;
      paintFileBatch(b);
      if (focused) (retry ? b.input : b.skip).focus();
    }
    function advanceFileBatch(b) {
      b.items[b.index] = null;
      b.index += 1;
    }
    async function runFileBatch(b, skip = false) {
      if (!batchCurrent(b)) return;
      const failed = b.phase === "failed";
      if (skip ? !failed : b.phase !== "review" && (!failed || !b.retry)) return;
      let retryName = failed && !skip ? b.input.value.trim() : null;
      if (skip) advanceFileBatch(b);
      while (b.index < b.total) {
        const file = b.items[b.index];
        const name = retryName ?? str(file.name).trim();
        retryName = null;
        const size = Number(file.size);
        const sizeError = addSizeError(size);
        if (sizeError) { failFileBatch(b, name, sizeError, false); return; }
        if (!name) { failFileBatch(b, name, "파일 이름을 입력해 주세요."); return; }
        const focused = b.box.contains(doc.activeElement);
        b.phase = "reading";
        b.name = name;
        paintFileBatch(b);
        if (focused && doc.activeElement !== b.cancel) b.cancel.focus();
        const read = await readFileAdd(file, size);
        if (!batchCurrent(b)) return;
        if (read.error) { failFileBatch(b, name, read.error, read.retry !== false); return; }
        b.phase = "writing";
        const reply = await sendFileAdd(b, name, read.bytes);
        if (!batchCurrent(b)) return;
        if (reply?.ok) {
          b.saved += 1;
          advanceFileBatch(b);
        }
        if (b.phase === "stopping") { finishFileBatch(b, true); return; }
        if (!reply?.ok) { failFileBatch(b, name, str(reply?.error) || "파일을 추가하지 못했습니다."); return; }
      }
      finishFileBatch(b, false);
    }
    function cancelFileBatch(b) {
      if (!batchCurrent(b) || b.phase === "stopping") return;
      // Once sent, the current write can finish. Discard all following files immediately.
      if (b.phase === "writing") {
        b.phase = "stopping";
        b.items.length = b.index + 1;
        paintFileBatch(b);
        filesClose.focus();
        return;
      }
      finishFileBatch(b, true);
    }
    function finishFileBatch(b, cancelled) {
      const focused = filesBox.contains(doc.activeElement);
      const notice = b.phase === "review" ? "" : cancelled
        ? `파일 추가를 중단했습니다. ${batchCounts(b)}, ${b.total - b.index}개 미처리.`
        : `${b.path} 폴더에 파일 ${b.saved}개를 추가했습니다.${b.index > b.saved ? ` ${b.index - b.saved}개를 건너뛰었습니다.` : ""}`;
      clearFileBatch();
      if (b.saved) loadFiles(b.id, b.path);
      files.notice = notice;
      paintFiles();
      if (focused) (b.saved ? filesClose : filesAdd).focus();
    }

    // ---- 새 폴더: one empty folder directly in the folder the panel shows, only on the click of the user ----
    // The name is typed in a field with 만들기 / 취소. The core makes exactly one folder (never over a file or folder of
    // that name); a refusal keeps the field as typed. An answer that comes after the panel closed, went to another
    // conversation or folder, or was replaced changes nothing; the folder is read again after a success.
    filesNew.addEventListener("click", () => startFolderMake());
    function startFolderMake() {
      if (!canAdd()) return null;
      const id = files.id;
      if (ctrl.snapshot().ai.workspace.active_id !== id) { closeFiles(); return null; }
      files.editing = null; // one edit at a time
      files.adding = null;
      files.notice = "";
      files.added = "";
      files.addError = "";
      const input = h(doc, "input", {
        cls: "shell-files-rename-input",
        attrs: { type: "text", "aria-label": "새 폴더 이름", autocomplete: "off", maxlength: "255", dir: "auto", "data-role": "conversation-folder-new-name" },
      });
      const save = h(doc, "button", { cls: "ui-button ui-button--sm", text: "만들기", attrs: { type: "button", "data-role": "conversation-folder-new-save" } });
      const cancel = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "conversation-folder-new-cancel" } });
      const note = h(doc, "p", { cls: "shell-files-status", text: `${files.path} 폴더 안에 빈 폴더를 만듭니다.`, attrs: { dir: "auto", "data-role": "conversation-folder-new-note" } });
      const problem = h(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-folder-new-error" } });
      problem.hidden = true;
      const box = h(doc, "div", { cls: "shell-files-add", attrs: { role: "group", "aria-label": "새 폴더", "data-role": "conversation-folder-new-form" } }, [
        h(doc, "div", { cls: "shell-files-rename" }, [icon(doc, "folder"), input, save, cancel]), note, problem,
      ]);
      const m = { id, path: files.path, busy: false, error: "", box, input, save, cancel, problem };
      input.addEventListener("keydown", (event) => {
        if (composing(event)) return;
        if (event.key === "Escape") { halt(event); cancelFolderMake(m); } else if (event.key === "Enter") { halt(event); saveFolderMake(m); }
      });
      save.addEventListener("click", () => saveFolderMake(m));
      cancel.addEventListener("click", () => cancelFolderMake(m));
      files.making = m;
      paintFiles();
      input.focus();
      return null;
    }
    const makeCurrent = (m) => !!files && files.making === m && files.id === m.id && files.path === m.path;
    function cancelFolderMake(m) {
      if (!makeCurrent(m) || m.busy) return;
      files.making = null;
      paintFiles();
      filesNew.focus();
    }
    async function saveFolderMake(m) {
      if (!makeCurrent(m) || m.busy) return null;
      if (ctrl.snapshot().ai.workspace.active_id !== m.id) { closeFiles(); return null; }
      const name = m.input.value.trim();
      if (!name) { m.error = "폴더 이름을 입력해 주세요."; paintFiles(); return null; }
      m.busy = true;
      m.error = "";
      paintFiles();
      const command = { type: "ai_session_artifact_create_folder", conversation_id: m.id, path: m.path, name };
      let reply = null;
      try { reply = await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)); } catch { reply = null; }
      if (!makeCurrent(m)) return reply;
      if (ctrl.snapshot().ai.workspace.active_id !== m.id) { closeFiles(); return reply; }
      if (reply && reply.ok) {
        const made = str(reply.created && reply.created.name) || name;
        loadFiles(m.id, m.path);
        files.added = `'${made}' 폴더를 만들었습니다.`;
        paintFiles();
        return reply;
      }
      m.busy = false;
      m.error = reply && typeof reply.error === "string" && reply.error ? reply.error : "폴더를 만들지 못했습니다.";
      paintFiles();
      m.input.focus();
      return reply;
    }
    function paintMake(m) {
      m.input.disabled = m.busy;
      m.save.disabled = m.busy;
      m.cancel.disabled = m.busy;
      setText(m.problem, m.error);
      m.problem.hidden = !m.error;
    }
    function paintAdd() {
      const a = files && files.adding;
      const made = files && files.making;
      if (a) {
        a.input.disabled = a.busy;
        a.save.disabled = a.busy;
        a.cancel.disabled = a.busy;
      }
      if (made) paintMake(made);
      const form = files?.batch || a || made;
      reconcile(filesAddHolder, form ? [form.box] : []);
      const problem = (a && a.error) || (files && files.addError) || "";
      setText(filesAddProblem, problem);
      filesAddProblem.hidden = !problem;
      const done = (files && !files.loading && !files.error && files.added) || "";
      setText(filesAddDone, done);
      filesAddDone.hidden = !done;
    }
    function paintFiles() {
      if (files?.trash?.refreshPending && !files.moving && !filesBusy()) { void loadTrash(files.id, true); return; }
      filesBox.hidden = !files;
      paintAdd();
      paintTrash();
      paintFileMove();
      fileEditButtons.clear();
      if (!files) { filesMore.hidden = true; filesMoreProblem.hidden = true; reconcile(filesList, []); return; }
      setText(filesPath, files.path);
      const busy = filesBusy();
      filesUp.disabled = files.loading || busy || files.path === FILES_ROOT;
      filesRefresh.disabled = files.loading || busy;
      filesAdd.disabled = !canAdd();
      filesNew.disabled = !canAdd();
      const shown = files.loading || files.error ? [] : files.entries.map((entry) => fileEntry(files.id, files.path, entry)).filter(Boolean);
      const note = files.loading ? "불러오는 중입니다." : files.error ? files.error
        : shown.length === 0 ? (files.scanCapped ? "이 폴더는 항목이 너무 많아 일부만 확인할 수 있고, 확인한 범위에는 보여 줄 항목이 없습니다." : "이 폴더에 파일이 없습니다.")
          : files.paging ? "다음 항목을 불러오는 중입니다."
          : files.more ? `${shown.length}개를 보고 있습니다. '더 보기'로 이어서 볼 수 있습니다.`
          : files.scanCapped ? `이 폴더는 항목이 너무 많아 일부만 확인할 수 있습니다. 보이는 ${shown.length}개가 전부가 아닐 수 있습니다.` : "";
      setText(filesStatus, note);
      filesStatus.hidden = !note;
      filesStatus.className = "shell-files-status" + (files.error ? " is-error" : "");
      const canMore = !files.loading && !files.error && files.more && shown.length > 0;
      filesMore.hidden = !canMore;
      filesMore.disabled = !canMore || !!files.reading || !!files.paging || busy;
      setText(filesMoreProblem, files.pageError || "");
      filesMoreProblem.hidden = !files.pageError;
      reconcile(filesList, shown);
    }

    // "비우기" and "삭제" ask first, as they always did.
    const confirmText = h(doc, "p", { cls: "shell-confirm-text", attrs: { "data-role": "confirm-text" } });
    const confirmNo = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "confirm-no" } });
    const confirmYes = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--danger ui-button--sm", attrs: { type: "button", "data-role": "confirm-yes" } });
    const confirmBox = h(doc, "div", { cls: "shell-confirm", attrs: { role: "alertdialog", "data-role": "confirm" } }, [
      icon(doc, "warning"), confirmText, h(doc, "div", { cls: "shell-confirm-actions" }, [confirmNo, confirmYes]),
    ]);
    confirmBox.hidden = true;

    const currentOf = (w) => w.conversations.find((item) => item.id === w.active_id) || null;
    const projectOf = (w) => (w.projects.some((p) => p.id === w.project_id) ? w.project_id : "");

    // ---- rename in place ----
    function startRename() {
      const snap = ctrl.snapshot();
      const current = currentOf(snap.ai.workspace);
      if (!current || !V.canEdit(snap)) return;
      editing = { id: current.id, from: str(current.title) };
      titleInput.value = editing.from;
      render(snap);
      titleInput.focus();
      if (typeof titleInput.select === "function") titleInput.select();
    }
    // Enter saves and so does leaving the field; an empty name saves nothing (on Enter the field stays, as the
    // old form did). A name that did not change sends nothing.
    function saveRename(leaving) {
      if (!editing) return null;
      const snap = ctrl.snapshot();
      const { id, from } = editing;
      const value = titleInput.value.trim();
      const valid = !!value && chars(value) <= V.LIMITS.title;
      if (!valid && !leaving) return null;
      let sent = null;
      if (valid && value !== from && snap.ai.workspace.active_id === id && V.canEdit(snap)) {
        // The new name shows at once and until the state has caught up: the name in it changes, or (the host
        // may have kept the old one) a state arrives after the answer to the command.
        const mine = { id, from, title: value, ai: snap.ai, answered: false };
        pending = mine;
        sent = ctrl.send({ type: "ai_rename_conversation", id, title: value }).then((reply) => {
          if (pending === mine) {
            if (!reply || !reply.ok || ctrl.snapshot().ai !== mine.ai) pending = null; else mine.answered = true;
            render(ctrl.snapshot());
          }
          return reply;
        });
      }
      editing = null;
      render(ctrl.snapshot());
      if (!leaving) title.focus();
      return sent;
    }
    function cancelRename() {
      if (!editing) return;
      editing = null;
      render(ctrl.snapshot());
      title.focus();
    }
    title.addEventListener("click", () => startRename());
    renameForm.addEventListener("submit", (event) => { stop(event); return saveRename(false); });
    titleInput.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || composing(event)) return;
      halt(event);
      cancelRename();
    });
    titleInput.addEventListener("blur", () => saveRename(true));

    // ---- "…" menu ----
    function ask(kind) {
      const id = ctrl.snapshot().ai.workspace.active_id;
      if (!id) return;
      confirming = { kind, id };
      render(ctrl.snapshot());
      confirmNo.focus();
    }
    function assign(projectId) {
      const snap = ctrl.snapshot();
      const w = snap.ai.workspace;
      if (!w.active_id || !V.canEdit(snap) || projectId === projectOf(w)) return;
      ctrl.send({ type: "ai_assign_project", id: w.active_id, project_id: projectId || null });
    }
    function toggleArchive() {
      const snap = ctrl.snapshot();
      const current = currentOf(snap.ai.workspace);
      if (current && V.canEdit(snap)) ctrl.send({ type: "ai_archive_conversation", id: current.id, archived: !current.archived });
    }
    // The entries and what rests are the controls of the old header: 이름 바꾸기 and 보관 need the conversation
    // in the list, the others an active one; all of them rest while a run goes on (canEdit); 비우기 needs messages.
    const headed = (snap) => snap.loaded === true && started(snap.ai);

    // ---- "대화 사본 저장…": an offline snapshot of an ordinary conversation, reviewed in a preview first (conversation-snapshot.js) ----
    // Only a conversation of the new runtime that is in the list and is no subagent, routine run or side chat; the preview is
    // dropped as soon as another conversation is on the screen.
    function snapshotTarget(snap) {
      const { ai } = snap;
      const current = currentOf(ai.workspace);
      if (!headed(snap) || !current || !V.v1Session(ai) || V.activeSubagent(ai)) return null;
      if (current.subagent || current.routine_run || current.side_chat_parent_id || (current.trigger && current.trigger.type === "sidechat")) return null;
      return { id: current.id, title: str(current.title) };
    }
    // A run that goes on (or waits) has no finished record to save yet.
    const snapshotBusy = (snap) => { const session = snap.ai.session; return !!session && (session.status === "running" || session.status === "suspended"); };
    const snapshotMod = snapshotApi();
    const snapshotPanel = snapshotMod ? snapshotMod.createPanel(doc, ctrl, { win, target: snapshotTarget, onClose: () => menuButtonEl.focus() }) : null;
    function openSnapshot(id) {
      if (!snapshotPanel) return null;
      closeFiles();
      if (searchPanel) searchPanel.close(false);
      return snapshotPanel.open(id);
    }
    // "이 대화에서 찾기…": a search in the same saved record, on the input of the user (conversation-search.js). Same ordinary
    // conversations as the snapshot; it reads nothing before the first search.
    const searchMod = searchApi();
    function searchTarget(snap) {
      const current = currentOf(snap.ai.workspace);
      if (current?.private || current?.incognito || current?.ephemeral) return null;
      return snapshotTarget(snap);
    }
    const searchPanel = searchMod && snapshotMod ? searchMod.createPanel(doc, ctrl, { win, target: searchTarget, busy: snapshotBusy, onClose: () => menuButtonEl.focus(), onJump: opts.onSearchJump }) : null;
    function openSearch(id) {
      if (!searchPanel) return null;
      closeFiles();
      if (snapshotPanel) snapshotPanel.close(false);
      return searchPanel.open(id);
    }

    // ---- "대화 요약 고정…": one short personal summary above the transcript of an ordinary conversation ----
    // It is stored by the host with the conversation (`pinned_summary`), is never part of what a model gets, and is
    // written only by the explicit 저장 / 고정 해제. The draft lives in the textarea, so a new state does not touch it;
    // the editor belongs to the conversation it was opened for.
    const SUMMARY_MAX = 1000;
    let summaryEdit = null; // { id, sending }
    const summaryText = h(doc, "p", { cls: "shell-summary-text", attrs: { dir: "auto", "data-role": "pinned-summary-text" } });
    const summaryView = h(doc, "div", { attrs: { "data-role": "pinned-summary-view" } }, [
      h(doc, "p", { cls: "shell-files-title", text: "고정한 대화 요약" }), summaryText,
    ]);
    const summaryInput = h(doc, "textarea", { cls: "shell-summary-input", attrs: {
      rows: "4", "aria-label": "대화 요약", "aria-describedby": "pinned-summary-note", dir: "auto", "data-role": "pinned-summary-input",
    } });
    const summaryNote = h(doc, "p", { cls: "shell-summary-status", text: `나만 보는 메모입니다. 이 기기에만 저장되며 나루에게 보내지 않습니다. 최대 ${SUMMARY_MAX}자.`, attrs: { id: "pinned-summary-note", "data-role": "pinned-summary-note" } });
    const summaryStatus = h(doc, "p", { cls: "shell-summary-status", attrs: { role: "alert", "data-role": "pinned-summary-status" } });
    summaryStatus.hidden = true;
    const summarySave = h(doc, "button", { cls: "ui-button ui-button--sm", text: "저장", attrs: { type: "submit", "data-role": "pinned-summary-save" } });
    const summaryCancel = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "pinned-summary-cancel" } });
    const summaryUnpin = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "고정 해제", attrs: { type: "button", "data-role": "pinned-summary-unpin" } });
    const summaryForm = h(doc, "form", { cls: "shell-summary-form", attrs: { "data-role": "pinned-summary-form" } }, [
      h(doc, "p", { cls: "shell-files-title", text: "대화 요약 고정" }), summaryInput, summaryNote, summaryStatus,
      h(doc, "div", { cls: "shell-summary-actions" }, [summarySave, summaryCancel, summaryUnpin]),
    ]);
    const summaryBox = h(doc, "section", { cls: "shell-summary", attrs: { "aria-label": "대화 요약", "data-role": "pinned-summary" } }, [summaryView, summaryForm]);
    summaryBox.hidden = true;
    summaryView.hidden = true;
    summaryForm.hidden = true;

    function saySummary(text) { setText(summaryStatus, text || ""); summaryStatus.hidden = !text; }
    function paintSummary(snap) {
      const target = snapshotTarget(snap);
      if (summaryEdit && (!target || target.id !== summaryEdit.id)) { summaryEdit = null; summaryInput.value = ""; saySummary(""); }
      const current = currentOf(snap.ai.workspace);
      const saved = target && current ? str(current.pinned_summary) : "";
      setText(summaryText, saved);
      summaryView.hidden = !saved || !!summaryEdit;
      summaryForm.hidden = !summaryEdit;
      summaryBox.hidden = summaryView.hidden && summaryForm.hidden;
      summaryUnpin.hidden = !saved;
      summarySave.disabled = !!(summaryEdit && summaryEdit.sending);
      summaryUnpin.disabled = summarySave.disabled;
    }
    function openSummary(id) {
      const snap = ctrl.snapshot();
      const target = snapshotTarget(snap);
      const current = currentOf(snap.ai.workspace);
      if (!target || !current || target.id !== id) return;
      if (!summaryEdit) {
        summaryEdit = { id, previous: current.pinned_summary || null, sending: false };
        summaryInput.value = str(current.pinned_summary);
        saySummary("");
      }
      paintSummary(snap);
      summaryInput.focus();
    }
    function closeSummary() {
      if (!summaryEdit) return;
      summaryEdit = null;
      summaryInput.value = "";
      saySummary("");
      paintSummary(ctrl.snapshot());
      menuButtonEl.focus();
    }
    // `summary` is the new text, or null to unpin. The command carries the id the editor was opened for; the answer
    // only closes this very editor, so a reply that comes after another conversation was opened changes nothing here.
    function sendSummary(summary) {
      const mine = summaryEdit;
      if (!mine || mine.sending) return null;
      const target = snapshotTarget(ctrl.snapshot());
      if (!target || target.id !== mine.id) { closeSummary(); return null; }
      mine.sending = true;
      saySummary("");
      paintSummary(ctrl.snapshot());
      return ctrl.send({ type: "ai_pin_conversation_summary", id: mine.id, previous: mine.previous, summary }).then((reply) => {
        if (summaryEdit !== mine) return reply;
        mine.sending = false;
        if (reply && reply.ok) closeSummary();
        else { saySummary(reply && typeof reply.error === "string" && reply.error ? reply.error : "요약을 저장하지 못했습니다."); paintSummary(ctrl.snapshot()); }
        return reply;
      });
    }
    function saveSummary() {
      if (!summaryEdit || summaryEdit.sending) return null;
      const text = summaryInput.value.replace(/\r\n?/g, "\n").trim();
      if (!text) { saySummary("요약을 입력해 주세요. 요약을 없애려면 ‘고정 해제’를 누르세요."); return null; }
      if (chars(text) > SUMMARY_MAX) { saySummary(`요약은 ${SUMMARY_MAX}자까지 쓸 수 있습니다.`); return null; }
      return sendSummary(text);
    }
    summaryForm.addEventListener("submit", (event) => { stop(event); return saveSummary(); });
    summaryCancel.addEventListener("click", () => { if (summaryEdit && !summaryEdit.sending) closeSummary(); });
    summaryUnpin.addEventListener("click", () => sendSummary(null));
    summaryInput.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || composing(event)) return;
      halt(event);
      if (summaryEdit && !summaryEdit.sending) closeSummary();
    });

    // ---- "기억 자동 반영 끄기/켜기": the choice of one ordinary conversation for the turns after it ----
    // Only ordinary conversations (no routine home or run, no subagent, no side chat). The command names the conversation
    // and what this screen showed, so a stale screen or another tab cannot change a different conversation; the profile
    // switch of the memory still wins and nothing already sent or saved changes.
    const memoryTarget = (snap) => {
      const current = currentOf(snap.ai.workspace);
      if (!headed(snap) || !current || current.archived || V.activeSubagent(snap.ai)) return null;
      if (current.subagent || current.routine_home || current.routine_run || current.side_chat_parent_id || (current.trigger && current.trigger.type === "sidechat")) return null;
      return current;
    };
    let memorySending = null; // the id of the conversation a choice is on its way for
    function toggleMemory(id) {
      const snap = ctrl.snapshot();
      const target = memoryTarget(snap);
      if (!target || target.id !== id || snap.ai.workspace.active_id !== id || !V.canEdit(snap) || snapshotBusy(snap) || memorySending) return null;
      memorySending = id;
      const previous = target.memory_off === true;
      return ctrl.send({ type: "ai_conversation_memory_off", id, previous, off: !previous }).then((reply) => { memorySending = null; return reply; }, (error) => { memorySending = null; throw error; });
    }

    function menuItems() {
      const snap = ctrl.snapshot();
      const { ai } = snap;
      const w = ai.workspace;
      if (!headed(snap)) return []; // no header, no menu
      const current = currentOf(w);
      const off = !V.canEdit(snap);
      const now = projectOf(w);
      const items = [];
      if (current) items.push({ id: "rename", label: "이름 바꾸기", icon: "pencil", disabled: off, dataRole: "rename", onSelect: () => startRename() });
      if (w.active_id) {
        // Not put-away projects, and the conversation's own one even when it is (marked).
        const offered = V.offeredProjects(w, now);
        const projects = [{ id: "", name: "프로젝트 없음" }, ...offered.map((p) => ({ id: p.id, name: V.projectLabel(p) }))].map((p) => ({
          id: p.id, label: p.name, role: "radio", group: "project", checked: p.id === now, disabled: off, dataRole: "assign-option", onSelect: () => assign(p.id),
        }));
        items.push({
          id: "assign", label: "프로젝트로 옮기기", icon: "project", disabled: off, dataRole: "assign", submenuRole: "assign-menu",
          submenu: offered.length > V.MENU_SEARCH_FROM ? [{ type: "search", placeholder: "프로젝트 검색", label: "프로젝트 검색" }, ...projects] : projects,
        });
      }
      if (current) items.push({ id: "archive", label: current.archived ? "보관 해제" : "보관", icon: "archive", disabled: off, dataRole: "archive", onSelect: () => toggleArchive() });
      if (current) items.push({ id: "copy-id", label: "대화 ID 복사", icon: "copy", dataRole: "copy-id", onSelect: () => copyConversationId(current.id) });
      // Reading the files of a saved conversation of the new runtime changes nothing, so it does not rest during a run.
      if (current && V.v1Session(ai)) items.push({ id: "files", label: "대화 파일", icon: "folder", dataRole: "conversation-files-open", onSelect: () => openFiles(current.id) });
      // Saving reads the record and writes a file on the click of the user only; it rests during a run like the other entries.
      if (snapshotPanel && snapshotTarget(snap)) items.push({ id: "snapshot", label: "대화 사본 저장…", icon: "file", disabled: off || snapshotBusy(snap), dataRole: "conversation-snapshot-open", onSelect: () => openSnapshot(current.id) });
      // Searching only reads the saved record, so it does not rest like the editing entries; a run that goes on has no saved record yet.
      if (searchPanel && searchTarget(snap)) items.push({ id: "search", label: "이 대화에서 찾기…", icon: "search", disabled: snapshotBusy(snap), dataRole: "conversation-search-open", onSelect: () => openSearch(current.id) });
      // The summary is a note kept with the conversation only: it changes nothing a run uses, so it does not rest during a run.
      if (current && !current.routine_home && snapshotTarget(snap)) items.push({ id: "summary", label: str(current.pinned_summary) ? "대화 요약 수정…" : "대화 요약 고정…", icon: "pencil", dataRole: "conversation-summary-open", onSelect: () => openSummary(current.id) });
      // It rests during a run like the other editing entries: the answer in flight keeps what it was sent with.
      const memoryCurrent = memoryTarget(snap);
      if (memoryCurrent) {
        const choice = memoryCurrent.memory_off ? "기억 자동 반영 켜기" : "기억 자동 반영 끄기";
        const scope = ai.memory.enabled ? "이후 요청부터" : "프로필 기억이 꺼져 있음";
        items.push({ id: "memory", label: choice + " (" + scope + ")", icon: "sparkle",
          disabled: off || snapshotBusy(snap), dataRole: "conversation-memory-toggle", onSelect: () => toggleMemory(memoryCurrent.id) });
      }
      // A conversation of the new runtime keeps no messages in `ai.messages`: there the old button never woke up, so it has no entry.
      if (w.active_id && !V.v1Session(ai)) items.push({ id: "clear", label: "비우기", icon: "clear", disabled: off || ai.messages.length === 0, dataRole: "clear", onSelect: () => ask("clear") });
      if (w.active_id) items.push({ type: "separator" }, { id: "delete", label: "삭제", icon: "trash", danger: true, disabled: off, dataRole: "delete", onSelect: () => ask("delete") });
      return items;
    }
    const menuKey = () => {
      const snap = ctrl.snapshot();
      const { ai } = snap;
      const w = ai.workspace;
      const current = currentOf(w);
      return JSON.stringify([headed(snap), w.active_id, !!current, !!(current && current.archived), w.project_id, V.canEdit(snap), !!V.v1Session(ai), !!snapshotTarget(snap), !!searchTarget(snap), snapshotBusy(snap), !!(current && str(current.pinned_summary)), !!memoryTarget(snap), ai.memory.enabled, !!(current && current.memory_off), ai.messages.length === 0, w.projects.map((p) => [p.id, str(p.name), p.archived === true])]);
    };
    const menu = T.menuButton(doc, {
      button: menuButtonEl, parent: menuHolder, placement: "bottom-start", label: "대화 메뉴", dataRole: "conversation-menu", win: opts.win, items: menuItems, key: menuKey,
    });

    // ---- the question before 비우기 / 삭제 ----
    function closeConfirm() {
      if (!confirming) return;
      confirming = null;
      render(ctrl.snapshot());
      menuButtonEl.focus();
    }
    confirmNo.addEventListener("click", () => closeConfirm());
    confirmYes.addEventListener("click", () => {
      if (!confirming) return null;
      const snap = ctrl.snapshot();
      const { kind, id } = confirming;
      let sent = null;
      if (V.canEdit(snap) && snap.ai.workspace.active_id === id) {
        sent = kind === "clear" ? ctrl.send({ type: "ai_clear_conversation" }) : ctrl.send({ type: "ai_delete_conversation", id });
      }
      confirming = null;
      render(ctrl.snapshot());
      return sent;
    });
    confirmBox.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      halt(event);
      closeConfirm();
    });

    function render(snap) {
      const { ai } = snap;
      const w = ai.workspace;
      const current = currentOf(w);
      const editable = V.canEdit(snap);
      const shown = headed(snap);

      // The editor closes when its conversation is no longer the one on the screen or can no longer be edited.
      if (editing && (!shown || !current || current.id !== editing.id || !editable)) editing = null;
      if (pending && (!current || current.id !== pending.id || str(current.title) !== pending.from || (pending.answered && ai !== pending.ai))) pending = null;
      // The conversation of a subagent (docs/CEF_R13_SUBAGENTS.md 2.6) is not in the list: its name is shown, and
      // nothing of the header changes it (no rename, no menu).
      const child = V.activeSubagent(ai);
      const name = pending ? pending.title : current ? str(current.title) : child ? str(child.title) || "하위 에이전트" : "새 대화";
      const renamable = !!current && editable;
      setText(title, name);
      V.paintProjectMark(doc, headMark, current ? w.projects.find((p) => p.id === current.project_id) : null);
      setAttr(title, "aria-disabled", String(!renamable));
      // The tooltip says what a press does; while the name cannot be changed it is the whole name (the line may cut it short).
      setAttr(title, "title", renamable ? "이름 바꾸기" : name);
      heading.hidden = !shown || !!editing;
      renameForm.hidden = !shown || !editing;
      archivedLabel.hidden = !(shown && current && current.archived);
      memoryLabel.hidden = !(memoryTarget(snap) && current.memory_off === true);

      menuHolder.hidden = !shown || !w.active_id || !!child;
      if (menu.isOpen() && menuHolder.hidden) menu.close();
      menu.refresh(false);
      if (panelButton) panelButton.hidden = !shown;
      if (!shown) showMessage("");
      if (copiedFrom && (!shown || w.active_id !== copiedFrom)) { copiedFrom = null; showCopyNote(""); }
      // The panel belongs to the conversation it was opened for; a state never reads the folder again.
      if (files && (!shown || !current || current.id !== files.id || !V.v1Session(ai) || child)) closeFiles();
      // The preview of a snapshot belongs to the conversation it was made for.
      if (snapshotPanel) snapshotPanel.render(snap);
      if (searchPanel) searchPanel.render(snap);
      // The editor of the summary belongs to its conversation; a state that changes nothing about it leaves the draft alone.
      paintSummary(snap);

      // The question belongs to the conversation it was asked about.
      if (confirming && (!shown || w.active_id !== confirming.id)) confirming = null;
      confirmBox.hidden = !confirming;
      // The home conversation of a routine takes the routine with it (docs/CEF_R10_ROUTINES.md 6.4).
      const home = !!(confirming && w.conversations.some((item) => item.id === confirming.id && item.routine_home));
      const question = confirming && confirming.kind === "clear" ? "이 대화의 모든 메시지를 지울까요?"
        : home ? "이 대화와 모든 메시지를 삭제할까요? 이 대화의 루틴도 함께 지워집니다." : "이 대화와 모든 메시지를 삭제할까요?";
      setText(confirmText, question);
      setAttr(confirmBox, "aria-label", question);
      setText(confirmYes, confirming && confirming.kind === "clear" ? "대화 비우기" : "대화 삭제");
      confirmYes.disabled = !editable;
    }

    return { el, render, openButton, confirmBox, message, copyNote, filesBox, refreshFilesAfterCardEdit, snapshotBox: snapshotPanel ? snapshotPanel.el : null, searchBox: searchPanel ? searchPanel.el : null, summaryBox, isEditing: () => !!editing };
  }

  // ---- the frame: sidebar | chat column (header, what the page hands in, the empty mark) ----

  // opts: { win, chrome, ui, scroller, above: [elements between the header and the transcript], below: [elements under it],
  //         picker, openTasks(), openRoutines(), openSettings(), openSidePanel() }
  function createFrame(doc, ctrl, opts = {}) {
    const win = opts.win || root;
    const Menu = menuApi();
    const storedSidebar = readStoredSidebar(win);
    let collapsed = storedSidebar === "collapsed" || (storedSidebar === null && opts.framed === true);
    let manualToggled = false;
    let overlay = false; // the sidebar lies over the content (narrow window only)

    function media() {
      try { return typeof win.matchMedia === "function" ? win.matchMedia(NARROW_QUERY) : null; } catch { return null; }
    }
    const narrow = () => { const found = media(); return !!found && found.matches === true; };

    const sidebar = createSidebar(doc, ctrl, {
      ui: opts.ui, win, chrome: opts.chrome, openTasks: opts.openTasks, openRoutines: opts.openRoutines, openSettings: opts.openSettings,
      onCollapse: () => fold(), onNavigate: () => setOverlay(false),
    });
    const header = createHeader(doc, ctrl, { win, api: opts.api, clipboard: opts.clipboard, picker: opts.picker, openSidePanel: opts.openSidePanel, onOpenSidebar: () => unfold(), onSearchJump: opts.onSearchJump });
    const scrim = h(doc, "div", { cls: "shell-scrim", attrs: { "data-role": "sidebar-scrim" }, on: { click: () => setOverlay(false) } });
    // The empty screen: centered brand lockup, wordmark and subtitle before a conversation begins.
    const I = iconsApi();
    const wordmark = h(doc, "p", { cls: "shell-wordmark", text: "나루", attrs: { "aria-hidden": "true", "data-role": "wordmark" } });
    wordmark.hidden = true;
    const emptyDecor = h(doc, "div", { cls: "shell-empty-decor", attrs: { "aria-hidden": "true" } }, [
      I?.brandMark ? I.brandMark(doc, { size: 42 }) : null,
      wordmark,
      h(doc, "span", { cls: "shell-empty-sub", text: "로컬 · 프라이버시 우선 AI 워크스페이스" }),
    ].filter(Boolean));
    emptyDecor.hidden = true;
    const stage = h(doc, "div", { cls: "shell-stage" }, [...(opts.scroller ? [opts.scroller] : []), emptyDecor].filter(Boolean));
    const chat = h(doc, "div", { cls: "chat shell-chat", attrs: { "data-role": "chat" } }, [
      header.el, header.confirmBox, header.message, header.copyNote, header.filesBox, ...(header.snapshotBox ? [header.snapshotBox] : []), ...(header.searchBox ? [header.searchBox] : []), header.summaryBox, ...(opts.above || []), stage, ...(opts.below || []),
    ]);
    const el = h(doc, "div", { cls: "shell", attrs: { "data-role": "shell" } }, [sidebar.el, scrim, chat]);

    function paint() {
      setAttr(el, "data-sidebar", collapsed ? "collapsed" : "open");
      setAttr(el, "data-overlay", overlay ? "open" : "closed");
      setAttr(header.openButton, "aria-expanded", String(narrow() ? overlay : !collapsed));
      chat.inert = overlay; // what lies under the sidebar takes no key and no click until it is closed
    }
    function setOverlay(on) {
      if (overlay === on) return;
      overlay = on;
      paint();
      if (on) sidebar.focus(); else header.openButton.focus();
    }
    // The button of the sidebar: in a narrow window it closes what lies over the content, else it folds the
    // sidebar away for good (until the button of the header brings it back).
    function fold() {
      if (narrow()) { setOverlay(false); return; }
      manualToggled = true;
      collapsed = true;
      writeCollapsed(win, true);
      paint();
      header.openButton.focus();
    }
    function unfold() {
      if (narrow()) { setOverlay(true); return; }
      manualToggled = true;
      collapsed = false;
      writeCollapsed(win, false);
      paint();
      sidebar.focus();
    }
    if (
      opts.framed !== true
      && win.location?.protocol === "chrome-extension:"
      && typeof win.fetch === "function"
      && typeof opts.api === "function"
    ) {
      Promise.resolve(opts.api("GET", "/v1/frame")).then((reply) => {
        if (reply?.json?.framed === true) {
          sidebar.hideBrowserTabs();
          if (storedSidebar === null && !manualToggled && !narrow()) {
            collapsed = true;
            paint();
          }
        }
      }).catch(() => {});
    }
    sidebar.el.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || !overlay || event.defaultPrevented || (Menu && Menu.anyOpen(doc))) return;
      stop(event);
      setOverlay(false);
    });
    // A window that grows past the narrow width has its sidebar in the page again.
    const watched = media();
    if (watched && typeof watched.addEventListener === "function") watched.addEventListener("change", () => { overlay = false; paint(); });
    win.addEventListener?.("pagehide", sidebar.stop);
    win.addEventListener?.("pageshow", sidebar.start);
    sidebar.start();
    paint();

    return {
      el,
      sidebar,
      header,
      render(snap) {
        sidebar.render(snap);
        header.render(snap);
        const begun = started(snap.ai);
        const hideEmpty = snap.loaded !== true || begun;
        wordmark.hidden = hideEmpty;
        emptyDecor.hidden = hideEmpty;
        setAttr(el, "data-state", snap.loaded !== true ? "loading" : begun ? "started" : "empty");
      },
    };
  }

  const api = { createFrame, createSidebar, createHeader, started, rowStates, SIDEBAR_KEY, NARROW_QUERY };
  r.NaruShellFrame = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
