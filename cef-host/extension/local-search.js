// Local search of the new tab: open web tabs, bookmarks, history and (optionally) conversation titles, asked for on purpose.
// The typed text goes only to chrome.tabs / bookmarks / history (the browser's own stores) and to the page's own
// listChats() callback (an in-memory snapshot); it is never sent to the web, the AI or the server, and never stored.
// Exports mount(); see mount() for the integration.
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const LIMIT = 5;          // results added per source
  const DELAY = 200;        // ms between the last key and the search
  const HISTORY_REFRESH_DELAY = 200;
  const MAX_QUERY = 200;
  const SOURCES = [
    { key: "tabs", label: "열린 탭", action: "전환" },
    { key: "bookmarks", label: "북마크", action: "열기" },
    { key: "history", label: "방문 기록", action: "열기" },
  ];

  const isWeb = (url) => {
    if (typeof url !== "string") return false;
    try { const p = new URL(url).protocol; return p === "http:" || p === "https:"; } catch { return false; }
  };
  const hostOf = (url) => { try { return new URL(url).host; } catch { return ""; } };
  function safeWebAddress(value) {
    // URL accepts missing slashes and strips some whitespace. Require an explicit web address first.
    if (typeof value !== "string") return "";
    const authority = /^https?:\/\/([^/?#]+)/i.exec(value)?.[1];
    if (!authority || authority.includes("@") || /[\u0000-\u0020\u007f\\]/u.test(value)) return "";
    try { return new URL(value).href; } catch { return ""; }
  }
  function savedAddress(raw) {
    try {
      const url = new URL(raw);
      return url.host + url.pathname + url.search + url.hash;
    } catch { return ""; }
  }
  const clean = (value) => (typeof value === "string" ? value.trim().slice(0, MAX_QUERY) : "");
  const entry = (source, id, title, url, extra) => ({ source, id, title: String(title || "").trim() || hostOf(url) || url, url, ...extra });

  async function searchTabs(chrome, text, limit) {
    const needle = text.toLowerCase();
    const tabs = await chrome.tabs.query({});
    const out = [];
    for (const tab of Array.isArray(tabs) ? tabs : []) {
      if (!tab || tab.incognito === true || !Number.isInteger(tab.id) || !isWeb(tab.url)) continue;
      if (!`${tab.title || ""}\n${tab.url}`.toLowerCase().includes(needle)) continue;
      out.push(entry("tabs", tab.id, tab.title, tab.url, { windowId: tab.windowId }));
      if (out.length >= limit) break;
    }
    return out;
  }
  async function searchBookmarks(chrome, text, limit) {
    const nodes = await chrome.bookmarks.search(text);
    return (Array.isArray(nodes) ? nodes : []).filter((node) => node && isWeb(node.url))
      .slice(0, limit).map((node) => entry("bookmarks", node.id, node.title, node.url, { managed: !!node.unmodifiable }));
  }
  // The root is a container for the permanent folders. Its managed subtrees are read-only.
  async function readBookmarkEditor(bookmarks, id) {
    const [root] = await bookmarks.getTree();
    const folders = new Map();
    const pending = (root?.children ?? []).slice().reverse().map(node => ({ node, path: [] }));
    let bookmark;
    while (pending.length) {
      const { node, path } = pending.pop();
      if (node.unmodifiable || node.folderType === "managed" || typeof node.id !== "string") continue;
      if (typeof node.url === "string") {
        if (node.id === id) bookmark = node;
        continue;
      }
      const here = [...path, node.title?.trim() || "이름 없는 폴더"];
      folders.set(node.id, here.join(" / "));
      for (let i = (node.children?.length ?? 0) - 1; i >= 0; i--) {
        pending.push({ node: node.children[i], path: here });
      }
    }
    return { bookmark, folders };
  }
  async function searchHistory(chrome, text, limit) {
    // Asks for a few extra: non-web entries are dropped after the browser has counted them.
    const items = await chrome.history.search({ text, maxResults: limit * 4, startTime: 0 });
    return (Array.isArray(items) ? items : []).filter((item) => item && isWeb(item.url))
      .slice(0, limit).map((item) => entry("history", item.id || item.url, item.title, item.url));
  }
  const CHAT_SOURCE = { key: "chats", label: "대화", action: "열기" };
  const chatId = (c) => (c && typeof c.id === "string" ? c.id.trim() : "");
  const chatArchived = (c) => !!(c.archived || c.archivedAt);
  const chatStamp = (c) => { const v = c.updatedAt ?? c.updated_at; const n = typeof v === "number" ? v : Date.parse(v); return Number.isFinite(n) ? n : 0; };
  // Live, unarchived conversations with an id, newest update first (ties keep the caller's order).
  function liveChats(listChats) {
    const all = listChats();
    return (Array.isArray(all) ? all : []).filter((c) => c && chatId(c) && !chatArchived(c))
      .map((c, i) => ({ c, i, t: chatStamp(c) })).sort((a, b) => b.t - a.t || a.i - b.i).map((x) => x.c);
  }
  const CLOSED_SOURCE = { key: "closed", label: "최근 닫힘", action: "복원" };
  const CLOSED_FETCH = 25;
  const WINDOW_PAGE_BATCH = 3;
  const hasSessions = (chrome) => typeof chrome?.sessions?.getRecentlyClosed === "function" && typeof chrome.sessions.restore === "function";
  const validSessionId = (id) => typeof id === "string" && id.length > 0 && !/[\s\u0000-\u001f\u007f]/u.test(id);
  const windowTabs = (win) => Array.isArray(win?.tabs) ? win.tabs : [];
  // A closed window is offered only when restoring it (which brings back the WHOLE window) is harmless to show:
  // a normal, non-private window whose tabs are all ordinary HTTP(S) tabs with a URL. Anything mixed is left out.
  function eligibleWindow(win) {
    if (!win || win.incognito === true || (win.type !== undefined && win.type !== "normal")) return null;
    const tabs = windowTabs(win);
    if (!tabs.length || tabs.some((tab) => !tab || tab.incognito === true || !safeWebAddress(tab.url))) return null;
    return tabs;
  }
  // Recently closed items: single regular web tabs ({ kind: "tab" }) and eligible whole windows ({ kind: "window" }).
  // Private tabs, mixed windows and entries without a session ID are skipped.
  async function closedItems(chrome) {
    const sessions = await chrome.sessions.getRecentlyClosed({ maxResults: CLOSED_FETCH });
    const records = Array.isArray(sessions) ? sessions : [];
    const idCounts = new Map();
    for (const item of records) {
      for (const entry of [item?.tab, item?.window, ...windowTabs(item?.window)]) {
        const id = entry?.sessionId;
        if (validSessionId(id)) idCounts.set(id, (idCounts.get(id) || 0) + 1);
      }
    }
    const out = [];
    for (const item of records) {
      if (item?.window && !item.tab) {
        const id = item.window.sessionId;
        if (idCounts.get(id) !== 1) continue;
        const tabs = eligibleWindow(item.window);
        if (tabs) {
          const memberIds = new Set(tabs.map((tab) => tab.sessionId).filter((id) => idCounts.get(id) === 1));
          out.push({ kind: "window", id, tabs, memberIds });
        }
        continue;
      }
      const tab = item?.tab;
      if (!tab || item.window || tab.incognito === true || idCounts.get(tab.sessionId) !== 1 || !safeWebAddress(tab.url)) continue;
      out.push({ kind: "tab", id: tab.sessionId, tab });
    }
    return out;
  }
  const tabText = (tab) => `${tab.title || ""}\n${tab.url}`.toLowerCase();
  async function searchClosed(chrome, text, limit) {
    const needle = text.toLowerCase();
    const out = [];
    for (const item of await closedItems(chrome)) {
      if (item.kind === "tab") {
        if (tabText(item.tab).includes(needle)) out.push({ ...entry("closed", item.id, item.tab.title, item.tab.url), kind: "tab" });
      } else {
        const hits = [];
        item.tabs.forEach((tab, index) => { if (tabText(tab).includes(needle)) hits.push({ tab, index }); });
        if (hits.length) {
          const hit = hits[0].tab;
          const matches = hits.length > WINDOW_PAGE_BATCH ? ` · 일치 ${hits.length}개` : "";
          out.push({ source: "closed", kind: "window", id: item.id, title: `닫힌 창 · 탭 ${item.tabs.length}개`,
            subtitle: `창 전체 복원 · ${String(hit.title || "").trim().slice(0, 60) || hostOf(hit.url)}${matches}`,
            pages: hits.map(({ tab, index }) => ({ index, url: tab.url, memberId: item.memberIds?.has(tab.sessionId) ? tab.sessionId : undefined,
              title: String(tab.title || "").trim() || hostOf(tab.url) || tab.url })) });
        }
      }
      if (out.length >= limit) break;
    }
    return out;
  }
  // Installed extensions: opt-in. Needs the optional "management" permission, which the user grants from the panel.
  // Only the name and description are read, only in memory, and only to match the typed text; nothing is stored or sent.
  const EXT_SOURCE = { key: "extensions", label: "설치된 확장", action: "세부 정보" };
  const EXT_ID = /^[a-p]{32}$/;
  const MANAGEMENT = { permissions: ["management"] };
  const hasPermissions = (chrome) => ["contains", "request", "remove"].every((name) => typeof chrome?.permissions?.[name] === "function");
  async function searchExtensions(chrome, text, limit) {
    const needle = text.toLowerCase();
    const all = await chrome.management.getAll();
    const selfId = chrome.runtime && chrome.runtime.id;
    const out = [];
    for (const info of Array.isArray(all) ? all : []) {
      // Ordinary extensions only: no apps or themes, no Naru itself, and only well-formed IDs.
      if (!info || info.type !== "extension" || info.id === selfId || typeof info.id !== "string" || !EXT_ID.test(info.id)) continue;
      const name = typeof info.name === "string" ? info.name.trim() : "";
      const description = typeof info.description === "string" ? info.description.trim() : "";
      if (!name || !`${name}\n${description}`.toLowerCase().includes(needle)) continue;
      out.push({ source: "extensions", id: info.id, title: name, subtitle: description.slice(0, 120) || "설명 없음" });
      if (out.length >= limit) break;
    }
    return out;
  }
  const READERS = { tabs: searchTabs, bookmarks: searchBookmarks, history: searchHistory, closed: searchClosed, extensions: searchExtensions };

  const SELECTORS = {
    root: '[data-role="local-search"]', toggle: '[data-role="local-search-toggle"]', panel: '[data-role="local-search-panel"]',
    input: '[data-role="local-search-input"]', status: '[data-role="local-search-status"]', results: '[data-role="local-search-results"]',
    item: '[data-role="local-search-item"]', group: "[data-source]",
    sourceMore: '[data-role="local-search-source-more"]',
  };

  // doc, win, chrome: the page's own. options: { limit, delay, container, listChats, openChat }.
  // listChats() -> [{ id, title, archived?, updatedAt? }] and openChat(id) are local callbacks; the "대화" source
  // exists only when both are functions. openChat is called only on an explicit click/Enter, after rechecking the id.
  // Returns { el, open(), close(), search(text), destroy(), selectors }; `el` is appended to `container` when given.
  /** @param {any} [options] */
  function mount({ doc, win, chrome, container, limit = LIMIT, delay = DELAY, listChats, openChat } = {}) {
    const batch = Number.isSafeInteger(limit) && limit > 0 ? limit : LIMIT;
    const withChats = typeof listChats === "function" && typeof openChat === "function";
    const withClosed = hasSessions(chrome);
    const withExt = hasPermissions(chrome);
    const bookmarks = chrome?.bookmarks;
    const withBookmarkEdit = ["getTree", "update", "move"].every(name => typeof bookmarks?.[name] === "function");
    const baseSources = [...SOURCES, ...(withClosed ? [CLOSED_SOURCE] : []), ...(withChats ? [CHAT_SOURCE] : [])];
    const sources = baseSources;
    let extOn = false;   // mirrors chrome.permissions: true only while "management" is actually granted
    const currentSources = () => (extOn ? [...baseSources, EXT_SOURCE] : baseSources);
    const readers = withChats ? { ...READERS, chats: async (_c, text, max) => {
      const needle = text.toLowerCase();
      return liveChats(listChats).filter((c) => typeof c.title === "string" && c.title.toLowerCase().includes(needle)).slice(0, max)
        .map((c) => ({ source: "chats", id: chatId(c), title: c.title.trim() || "제목 없는 대화", subtitle: "이 기기의 대화" }));
    } } : READERS;
    const make = (tag, attrs = {}, text) => {
      const node = doc.createElement(tag);
      for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
      if (text) node.textContent = text;
      return node;
    };
    const toggle = make("button", { type: "button", class: "ui-button ui-button--sm local-search-toggle", "aria-expanded": "false", "aria-controls": "local-search-panel", "data-role": "local-search-toggle" }, withChats ? "내 탭·북마크·기록·대화 검색" : "내 탭·북마크·기록 검색");
    const input = make("input", { type: "search", role: "combobox", "aria-autocomplete": "list", "aria-controls": "local-search-results", "aria-expanded": "false", id: "local-search-input", class: "local-search-input", autocomplete: "off", spellcheck: "false", placeholder: "이 기기에서 찾기", "data-role": "local-search-input" });
    const label = make("label", { class: "local-search-label", for: "local-search-input" }, sources.map(source => source.label).join(", ") + "에서 찾기");
    const note = make("p", { class: "local-search-note" }, "입력한 내용은 이 기기 안에서만 쓰이며 저장되지 않습니다.");
    const status = make("p", { class: "local-search-status", role: "status", "aria-live": "polite", "data-role": "local-search-status" });
    const list = make("div", { id: "local-search-results", class: "local-search-results", role: "listbox", "aria-label": "검색 결과", "data-role": "local-search-results" });
    const panel = make("div", { class: "local-search-panel", id: "local-search-panel", role: "search", "data-role": "local-search-panel" });
    const extToggle = make("button", { type: "button", class: "ui-button ui-button--sm local-search-ext-toggle", "aria-pressed": "false", "aria-describedby": "local-search-ext-note", "data-role": "local-search-ext-toggle" }, "확장 검색 켜기");
    const extNote = make("p", { class: "local-search-note", id: "local-search-ext-note", "data-role": "local-search-ext-note" },
      "확장 이름과 설명을 이 기기에서 찾으려면 Chromium의 ‘앱, 확장 프로그램 및 테마 관리’ 권한이 필요합니다. 끄면 이 권한이 해제됩니다.");
    const children = [label, input, note, status, list];
    const editorPanel = make("div", { class: "local-search-bookmark-editor", role: "group", "aria-label": "북마크 편집", "data-role": "local-search-bookmark-editor" });
    const editLocation = make("p", { class: "local-search-note" });
    const editStatus = make("p", { id: "local-search-bookmark-status", class: "local-search-status", role: "status", "data-role": "local-search-bookmark-status" });
    const editTitle = make("input", { type: "text", id: "local-search-bookmark-title", class: "local-search-input", autocomplete: "off", "data-role": "local-search-bookmark-title" });
    const editUrl = make("input", { type: "url", id: "local-search-bookmark-url", class: "local-search-input", autocomplete: "off", autocapitalize: "none", spellcheck: "false", "aria-describedby": "local-search-bookmark-status", "data-role": "local-search-bookmark-url" });
    const editFolder = make("select", { id: "local-search-bookmark-folder", class: "local-search-input", "data-role": "local-search-bookmark-folder" });
    const editButton = (action, label) => make("button", { type: "button", class: "ui-button ui-button--sm", "data-role": `local-search-bookmark-${action}` }, label);
    const editRename = editButton("rename", "이름 저장");
    const editSaveUrl = editButton("save-url", "주소 저장");
    const editMove = editButton("move", "폴더 이동");
    const editClose = editButton("close", "편집 닫기");
    const invalidBookmarkUrl = "로그인 정보가 없는 전체 웹 주소를 입력하세요. 주소는 http:// 또는 https://로 시작해야 합니다.";
    const bookmarkEdits = {
      title: { field: editTitle, button: editRename, busy: "북마크 이름을 저장하는 중…", success: "북마크 이름을 저장했습니다.", failure: "북마크 이름을 저장하지 못했습니다." },
      url: { field: editUrl, button: editSaveUrl, busy: "북마크 주소를 저장하는 중…", success: "북마크 주소를 저장했습니다.", failure: "북마크 주소를 저장하지 못했습니다." },
      move: { field: editFolder, button: editMove, busy: "북마크를 옮기는 중…", success: "북마크를 옮겼습니다.", failure: "북마크를 옮기지 못했습니다." },
    };
    for (const node of [
      make("label", { for: "local-search-bookmark-title", class: "local-search-label" }, "북마크 이름"),
      editTitle, editRename,
      make("label", { for: "local-search-bookmark-url", class: "local-search-label" }, "북마크 주소"),
      editUrl, editSaveUrl, editLocation,
      make("label", { for: "local-search-bookmark-folder", class: "local-search-label" }, "이동할 폴더"),
      editFolder, editMove, editStatus, editClose,
    ]) editorPanel.appendChild(node);
    editorPanel.hidden = true;
    if (withBookmarkEdit) children.push(editorPanel);
    if (withExt) children.push(extToggle, extNote);
    for (const child of children) panel.appendChild(child);
    panel.hidden = true;
    const el = make("div", { class: "local-search", "data-role": "local-search" });
    el.appendChild(toggle);
    el.appendChild(panel);
    if (container) container.appendChild(el);

    let timer = null;
    let seq = 0;
    let rows = [];
    let current = -1;
    let alive = true;
    let rendered = null;
    let lookup = null;
    let composing = false;
    let editor = null;

    const clear = () => { rendered = null; while (list.children.length) list.removeChild(list.children[0]); rows = []; current = -1; input.removeAttribute("aria-activedescendant"); };
    const say = (text) => { status.textContent = text; };
    const cancel = () => {
      seq += 1;
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      clearGroupTimer(lookup?.updates.get("history"));
      lookup = null;
    };

    function highlight(index, scroll = true) {
      if (!rows.length) return;
      current = (index + rows.length) % rows.length;
      rows.forEach((row, i) => { row.node.setAttribute("aria-selected", String(i === current)); row.node.setAttribute("class", `${row.base}${i === current ? " is-active" : ""}`); });
      input.setAttribute("aria-activedescendant", rows[current].node.getAttribute("id"));
      if (scroll) rows[current].node.scrollIntoView?.({ block: "nearest" });
    }

    function closeBookmarkEditor(focus = false) {
      editor = null;
      editorPanel.hidden = true;
      if (focus) input.focus();
    }

    function paintBookmarkControls() {
      const ready = editor?.bookmark && !editor.busy;
      editTitle.disabled = !ready;
      editUrl.disabled = !ready;
      editFolder.disabled = !ready || editFolder.children.length < 2;
      editRename.disabled = !ready || editTitle.value.trim() === editor.bookmark.title;
      editSaveUrl.disabled = !ready || editUrl.value.trim() === editor.urlForEdit;
      editMove.disabled = editFolder.disabled || !editor.folders.has(editFolder.value);
    }

    function paintBookmarkFolders() {
      const { bookmark, folders } = editor;
      const here = folders.get(bookmark.parentId);
      editLocation.textContent = here ? `현재 위치 · ${here}` : "";
      while (editFolder.children.length) editFolder.removeChild(editFolder.children[0]);
      editFolder.appendChild(make("option", { value: "" }, "폴더 선택"));
      for (const [id, path] of folders) {
        if (id !== bookmark.parentId) editFolder.appendChild(make("option", { value: id }, path));
      }
      editFolder.value = "";
    }

    async function openBookmarkEditor(result) {
      /** @type {any} */
      const opened = editor = { busy: true };
      editTitle.value = "";
      editUrl.value = "";
      editUrl.removeAttribute("aria-invalid");
      editFolder.value = "";
      editLocation.textContent = "";
      editStatus.textContent = "북마크 정보를 불러오는 중…";
      paintBookmarkControls();
      editorPanel.hidden = false;
      editClose.focus();
      try {
        const { bookmark, folders } = await readBookmarkEditor(bookmarks, result.id);
        if (editor !== opened) return;
        if (!bookmark || bookmark.url !== result.url) {
          editStatus.textContent = "북마크를 찾을 수 없거나 편집할 수 없습니다.";
          changed("bookmarks");
          return;
        }
        opened.bookmark = bookmark;
        opened.folders = folders;
        opened.urlForEdit = safeWebAddress(bookmark.url);
        editTitle.value = bookmark.title;
        editUrl.value = opened.urlForEdit;
        paintBookmarkFolders();
        editStatus.textContent = opened.urlForEdit ? "" : "주소를 바꾸려면 로그인 정보가 없는 전체 웹 주소를 입력하세요.";
      } catch {
        if (editor === opened) editStatus.textContent = "북마크 정보를 불러오지 못했습니다.";
      } finally {
        if (editor === opened) {
          opened.busy = false;
          paintBookmarkControls();
          if (opened.bookmark && doc.activeElement === editClose) editTitle.focus();
        }
      }
    }

    async function saveBookmark(action) {
      const { field, button, busy, success, failure } = bookmarkEdits[action];
      if (!editor?.bookmark || editor.busy || button.disabled) return;
      const editing = editor;
      const before = editing.bookmark;
      const move = action === "move";
      let value = move ? field.value : field.value.trim();
      if (action === "url") {
        value = safeWebAddress(value);
        if (!value) {
          editUrl.setAttribute("aria-invalid", "true");
          editStatus.textContent = invalidBookmarkUrl;
          editUrl.focus();
          return;
        }
        if (value === editing.urlForEdit) {
          editUrl.value = editing.urlForEdit;
          paintBookmarkControls();
          return;
        }
      }
      editing.busy = true;
      paintBookmarkControls();
      editStatus.textContent = busy;
      try {
        const { bookmark, folders } = await readBookmarkEditor(bookmarks, before.id);
        if (editor !== editing) return;
        if (!bookmark || bookmark.url !== before.url || bookmark.title !== before.title || bookmark.parentId !== before.parentId) {
          editStatus.textContent = "북마크가 바뀌었거나 편집할 수 없습니다. 검색 결과에서 다시 선택하세요.";
          editing.bookmark = null;
          changed("bookmarks");
          return;
        }
        if (move && (!folders.has(value) || folders.get(value) !== editing.folders.get(value))) {
          editing.folders = folders;
          paintBookmarkFolders();
          editStatus.textContent = "이동할 폴더가 바뀌었습니다. 폴더를 다시 선택하세요.";
          return;
        }
        const updated = move ? await bookmarks.move(bookmark.id, { parentId: value }) : await bookmarks.update(bookmark.id, { [action]: value });
        if (alive && !panel.hidden) changed("bookmarks");
        if (editor !== editing) return;
        editing.bookmark = updated;
        editing.folders = folders;
        paintBookmarkFolders();
        if (action === "url") {
          editing.urlForEdit = safeWebAddress(updated.url);
          editUrl.value = editing.urlForEdit;
        } else if (!move) {
          editTitle.value = updated.title;
        }
        editStatus.textContent = success;
      } catch {
        if (editor === editing) editStatus.textContent = failure;
      } finally {
        if (editor === editing) {
          editing.busy = false;
          paintBookmarkControls();
          if (editing.bookmark && (editorPanel.contains(doc.activeElement) || doc.activeElement === doc.body)) {
            (field.disabled ? editTitle : field).focus();
          }
        }
      }
    }

    async function chooseChat(result) {
      try {
        const live = liveChats(listChats).some((c) => chatId(c) === result.id);
        if (!live) { say("대화를 찾을 수 없습니다. 삭제되었거나 보관되었을 수 있습니다."); return; }
        if ((await openChat(result.id)) === false) say("대화를 열지 못했습니다.");
      } catch {
        say("대화를 열지 못했습니다.");
      }
    }

    const restoring = new Set();
    async function chooseClosed(result) {
      if (restoring.has(result.id)) return;
      restoring.add(result.id);
      const member = result.kind === "window-page-restore";
      const kind = member || result.kind === "window" ? "window" : "tab";
      const search = lookup;
      const revision = search?.revisions.closed;
      try {
        const live = (await closedItems(chrome)).find((item) => item.kind === kind && item.id === result.id);
        if (member && (!alive || lookup !== search)) return;
        const liveMember = member && live?.memberIds?.has(result.memberId) && live.tabs.find(tab => tab.sessionId === result.memberId);
        if (!live || (member && (revision !== search?.revisions.closed || liveMember?.url !== result.url))) {
          say("복원할 수 없습니다. 이미 복원되었거나 목록에서 사라졌습니다.");
          return;
        }
        const restored = await chrome.sessions.restore(member ? result.memberId : result.id);
        if (member) {
          if (alive && lookup === search) say(Number.isInteger(restored?.tab?.id) && !restored.window ? "이 탭을 복원했습니다." : "탭을 복원하지 못했습니다.");
        } else if (kind === "window") say(restored?.window ? "창을 복원했습니다." : "복원하지 못했습니다.");
        else say(restored?.tab ? "탭을 복원했습니다." : "복원하지 못했습니다.");
      } catch {
        if (!member || (alive && lookup === search)) say("복원하지 못했습니다.");
      } finally {
        restoring.delete(result.id);
      }
    }

    // One page of a closed window, opened alone as a new active tab in this page's own normal window.
    // The window stays in the recently-closed list: nothing is restored, so there is no back stack either.
    const opening = new Set();
    async function chooseWindowPage(result) {
      const guard = `${result.id}\n${result.index}`;
      if (opening.has(guard)) return;
      opening.add(guard);
      try {
        // Re-read the session: the window must still be reported, still eligible, and still hold this very address at this position.
        const win_ = (await closedItems(chrome)).find((item) => item.kind === "window" && item.id === result.id);
        const tab = win_ && win_.tabs[result.index];
        if (!tab || tab.url !== result.url || !isWeb(tab.url)) { say("열 수 없습니다. 닫힌 창이 바뀌었거나 목록에서 사라졌습니다."); return; }
        const here = typeof chrome.tabs?.getCurrent === "function" ? await chrome.tabs.getCurrent() : null;
        if (!alive) return;
        if (!here || here.incognito === true || !Number.isInteger(here.windowId)) { say("이 창에서는 열 수 없습니다."); return; }
        if (typeof chrome.windows?.get === "function") {
          const own = await chrome.windows.get(here.windowId);
          if (!own || own.incognito === true || (own.type !== undefined && own.type !== "normal")) { say("이 창에서는 열 수 없습니다."); return; }
        }
        const created = await chrome.tabs.create({ url: tab.url, windowId: here.windowId, active: true });
        say(created ? "이 페이지만 새 탭으로 열었습니다. 닫힌 창은 그대로 남아 있습니다." : "열지 못했습니다.");
      } catch {
        say("열지 못했습니다.");
      } finally {
        opening.delete(guard);
      }
    }

    async function chooseExtension(result) {
      // Only the details page of this one extension; never enables, removes or installs anything.
      if (!extOn || typeof result.id !== "string" || !EXT_ID.test(result.id)) return;
      try {
        if (!(await chrome.permissions.contains(MANAGEMENT))) { refreshExt(); say("확장 검색 권한이 없어 열지 않았습니다."); return; }
        const url = `chrome://extensions/?id=${result.id}`;
        const here = typeof chrome.tabs.getCurrent === "function" ? await chrome.tabs.getCurrent() : null;
        if (here && Number.isInteger(here.id)) await chrome.tabs.update(here.id, { url });
        else await chrome.tabs.create({ url });
      } catch {
        say("확장 세부 정보를 열지 못했습니다.");
      }
    }

    function paintExt() {
      extToggle.textContent = extOn ? "확장 검색 끄기" : "확장 검색 켜기";
      extToggle.setAttribute("aria-pressed", String(extOn));
    }
    // The permission itself is the truth; the latest answer wins and a stale one is dropped.
    function setExt(on) {
      if (!alive || on === extOn) return;
      extOn = on;
      paintExt();
      if (!lookup || panel.hidden) return;
      if (!rendered) {
        search(lookup.text);
      } else if (on) {
        changed("extensions");
      } else {
        lookup.updates.delete("extensions");
        const { groups, text } = rendered;
        delete groups.extensions;
        render(groups, text, rows[current]?.item);
      }
    }
    let permSeq = 0;
    // Nothing touches chrome.permissions while the panel is closed: contains() and the listeners exist only between open and close.
    let watching = false;
    let permissionBusy = false;
    async function refreshExt() {
      if (!withExt || !watching) return;
      const mine = ++permSeq;
      let granted = false;
      try { granted = (await chrome.permissions.contains(MANAGEMENT)) === true; } catch { granted = false; }
      if (alive && mine === permSeq) {
        setExt(granted);
        extToggle.disabled = permissionBusy;
      }
    }
    async function toggleExt() {
      if (!watching || extToggle.disabled) return;
      permissionBusy = true;
      extToggle.disabled = true;
      let ok = false;
      try {
        // request() is the first call in the click handler so it keeps the user gesture.
        if (extOn) { ok = (await chrome.permissions.remove(MANAGEMENT)) === true; if (alive) say(ok ? "확장 검색을 껐습니다." : "권한을 돌려주지 못했습니다."); }
        else { ok = (await chrome.permissions.request(MANAGEMENT)) === true; if (alive) say(ok ? "확장 검색을 켰습니다." : "허용하지 않아 기존 검색만 사용합니다."); }
      } catch {
        if (alive) say(extOn ? "권한을 돌려주지 못했습니다." : "허용하지 않아 기존 검색만 사용합니다.");
      }
      permissionBusy = false;
      await refreshExt();
    }
    const onPermissionChange = () => { refreshExt(); };
    function startWatch() {
      if (!withExt || !alive) return;
      if (!watching) {
        watching = true;
        extToggle.disabled = true;
        for (const name of ["onAdded", "onRemoved"]) chrome.permissions[name]?.addListener?.(onPermissionChange);
      }
      refreshExt();
    }
    function stopWatch() {
      if (!withExt || !watching) return;
      watching = false;
      permSeq += 1; // an answer still in flight is stale now
      for (const name of ["onAdded", "onRemoved"]) chrome.permissions[name]?.removeListener?.(onPermissionChange);
    }

    async function choose(result) {
      if (result?.kind === "source-more") return showMore(result);
      if (result?.kind === "window-more") {
        if (!rendered) return;
        const closedWindow = rendered.groups.closed.items.find(item => item.kind === "window" && item.id === result.id);
        const next = closedWindow?.pages[result.shown];
        if (!next) return;
        rendered.windowLimits.set(result.id, result.shown + WINDOW_PAGE_BATCH);
        render(rendered.groups, rendered.text, { source: "closed", kind: "window-page", id: result.id, index: next.index });
        input.focus();
        return;
      }
      if (result?.kind === "bookmark-edit") return openBookmarkEditor(result);
      if (result && result.source === "extensions") return chooseExtension(result);
      if (result && result.source === "closed" && result.kind === "window-page") return withClosed && result.id && Number.isInteger(result.index) && isWeb(result.url) ? chooseWindowPage(result) : undefined;
      if (result?.kind === "window-page-restore") return withClosed ? chooseClosed(result) : undefined;
      if (result && result.source === "closed") return withClosed && result.id && (result.kind === "window" || isWeb(result.url)) ? chooseClosed(result) : undefined;
      if (result && result.source === "chats") return withChats && result.id ? chooseChat(result) : undefined;
      if (!result || !isWeb(result.url)) return;
      try {
        if (result.source === "tabs") {
          const activated = await chrome.tabs.update(result.id, { active: true });
          const windowId = activated?.windowId ?? result.windowId;
          if (Number.isInteger(windowId)) await chrome.windows.update(windowId, { focused: true });
        } else {
          const here = typeof chrome.tabs.getCurrent === "function" ? await chrome.tabs.getCurrent() : null;
          if (here && Number.isInteger(here.id)) await chrome.tabs.update(here.id, { url: result.url });
          else await chrome.tabs.create({ url: result.url });
        }
      } catch {
        say("열지 못했습니다. 탭이 이미 닫혔을 수 있습니다.");
      }
    }

    const sameItem = (a, b) => a.source === b.source && a.id === b.id && a.kind === b.kind
      && (a.kind === "window-page-restore" ? a.memberId === b.memberId && a.url === b.url : a.index === b.index);
    const visibleCount = (key) => lookup?.updates.get(key)?.count ?? batch;
    function render(groups, text, keep) {
      const windowLimits = rendered?.text === text ? rendered.windowLimits : new Map();
      clear();
      const active = currentSources().filter(source => groups[source.key]);
      let total = 0;
      for (const source of active) {
        const group = groups[source.key];
        const section = make("div", { class: `local-search-group local-search-group--${source.key}`, role: "group", "aria-label": source.label, "data-source": source.key });
        section.appendChild(make("h3", { class: "local-search-heading" }, source.label));
        if (group.error) section.appendChild(make("p", { class: "local-search-empty is-error", "data-role": "local-search-error" }, "불러오지 못했습니다."));
        else if (!group.items.length) section.appendChild(make("p", { class: "local-search-empty" }, "결과 없음"));
        // Address-only opening and native restoration are separate listbox options, like the bookmark actions.
        const addRow = (item, parent = section) => {
          const page = item.kind === "window-page";
          const restorePage = item.kind === "window-page-restore";
          const windowMore = item.kind === "window-more";
          const sourceMore = item.kind === "source-more";
          const more = windowMore || sourceMore;
          const edit = item.kind === "bookmark-edit";
          const base = "local-search-item" + (page || windowMore ? " local-search-item--page" : edit || restorePage ? " local-search-item--bookmark-edit" : "");
          const role = sourceMore ? "local-search-source-more" : windowMore ? "local-search-window-more" : page ? "local-search-window-page"
            : restorePage ? "local-search-window-page-restore" : edit ? "local-search-bookmark-edit" : "local-search-item";
          const index = rows.length;
          const attrs = { class: base, role: "option", id: `local-search-${source.key}-${index}`, "aria-selected": "false", "data-source": source.key, "data-role": role };
          if (page) { attrs["data-kind"] = "window-page"; attrs["aria-label"] = `닫힌 창의 이 페이지만 새 탭으로 열기: ${item.title}`; }
          if (edit) attrs["aria-label"] = `북마크 편집 · ${item.title}`;
          if (restorePage) {
            attrs["data-member-id"] = item.memberId;
            attrs["aria-label"] = `닫힌 창의 이 탭 복원: ${item.title}`;
          }
          const node = make("div", attrs, more ? item.title : edit ? "편집" : restorePage ? "탭 복원" : undefined);
          if (!edit && !more && !restorePage) {
            node.appendChild(make("span", { class: "local-search-title" }, item.title));
            const address = page || item.source === "bookmarks" || item.source === "history" ? savedAddress(item.url) : hostOf(item.url);
            node.appendChild(make("span", { class: "local-search-meta" }, `${item.subtitle || address} · ${page ? "이 페이지만 새 탭으로 열기 (창은 그대로)" : source.action}`));
          }
          node.addEventListener("click", () => {
            if (rows[index]?.node !== node) return;
            highlight(index);
            return choose(item);
          });
          rows.push({ node, item, base });
          parent.appendChild(node);
        };
        const count = visibleCount(source.key);
        for (const item of group.items.slice(0, count)) {
          if (withBookmarkEdit && item.source === "bookmarks" && !item.managed && typeof item.id === "string" && item.id) {
            const pair = make("div", { class: "local-search-bookmark-result", role: "presentation" });
            section.appendChild(pair);
            addRow(item, pair);
            addRow({ ...item, kind: "bookmark-edit" }, pair);
          } else {
            addRow(item);
          }
          total += 1;
          if (item.kind === "window") {
            const shown = Math.min(item.pages.length, windowLimits.get(item.id) || WINDOW_PAGE_BATCH);
            for (const page of item.pages.slice(0, shown)) {
              const option = { ...page, source: "closed", id: item.id, kind: "window-page" };
              if (page.memberId) {
                const pair = make("div", { class: "local-search-bookmark-result", role: "presentation" });
                section.appendChild(pair);
                addRow(option, pair);
                addRow({ ...option, kind: "window-page-restore" }, pair);
              } else addRow(option);
            }
            const remaining = item.pages.length - shown;
            if (remaining) addRow({ source: "closed", kind: "window-more", id: item.id, shown,
              title: `다음 ${Math.min(remaining, WINDOW_PAGE_BATCH)}개 보기 · 일치하는 페이지 ${shown}/${item.pages.length}개 표시` });
          }
        }
        if (group.items.length > count) addRow({ source: source.key, kind: "source-more", title: `${source.label} 더 보기` });
        list.appendChild(section);
      }
      if (active.every((s) => groups[s.key].error)) {
        clear();
        say("검색하지 못했습니다. 잠시 뒤 다시 시도해 주세요.");
      } else {
        say(total ? `${total}개 결과` : `'${text}'에 맞는 결과가 없습니다.`);
      }
      rendered = { groups, text, windowLimits };
      let keptIndex = keep ? rows.findIndex(row => sameItem(row.item, keep)) : -1;
      if (keptIndex === -1 && keep?.kind === "window-page-restore") {
        keptIndex = rows.findIndex(({ item }) => item.kind === "window-page" && item.id === keep.id);
      }
      if (rows.length) highlight(Math.max(0, keptIndex), !editor);
    }

    function clearGroupTimer(update) {
      if (update?.timer == null) return;
      win.clearTimeout(update.timer);
      update.timer = null;
    }

    async function readGroup(key, text, count) {
      try { return { items: await readers[key](chrome, text, count + 1), error: false }; }
      catch { return { items: [], error: true }; }
    }

    function groupUpdate(search, key) {
      if (!search.updates.has(key)) search.updates.set(key, { count: batch, dirty: false, timer: null });
      return search.updates.get(key);
    }

    function scheduleGroup(search, key, update) {
      if (!update.dirty || update.running || update.scheduled || update.timer !== null) return;
      const run = () => {
        update.scheduled = false;
        update.timer = null;
        return refreshGroup(search, key, update);
      };
      if (key === "history" && !update.expansion) {
        update.timer = win.setTimeout(run, HISTORY_REFRESH_DELAY);
      } else {
        update.scheduled = true;
        return Promise.resolve().then(run);
      }
    }

    // Store changes and expansion share one in-flight read per group. A newer change
    // invalidates its reply, and the next read uses the current requested result count.
    function refreshGroup(search, key, update) {
      if (lookup !== search || search.updates.get(key) !== update || !update.dirty) return;
      if (update.running) return update.running;
      const expansion = update.expansion;
      const count = expansion ? update.count + batch : update.count;
      const revision = search.revisions[key];
      update.dirty = false;
      update.running = readGroup(key, search.text, count).then(group => {
        update.running = null;
        if (lookup !== search || search.updates.get(key) !== update) return;
        if (revision === search.revisions[key] && expansion === update.expansion) {
          update.expansion = null;
          if (expansion && group.error) {
            say("결과를 더 불러오지 못했습니다. 다시 시도해 주세요.");
            return;
          }
          const { groups, text } = rendered;
          let keep = rows[current]?.item;
          const moveFocus = expansion && keep && sameItem(keep, expansion.item) && doc.activeElement === expansion.focus;
          if (moveFocus) {
            const previous = new Set(groups[key].items.slice(0, update.count).map(item => item.id));
            const shown = group.items.slice(0, count);
            const next = shown.find(item => !previous.has(item.id));
            keep = next || (group.items.length > count ? keep : shown.at(-1));
          }
          update.count = count;
          render({ ...groups, [key]: group }, text, keep);
          if (moveFocus) input.focus({ preventScroll: true });
        }
        return scheduleGroup(search, key, update);
      });
      return update.running;
    }

    function showMore(item) {
      if (!lookup || !rendered) return;
      const update = groupUpdate(lookup, item.source);
      if (update.expansion) return;
      update.expansion = { item, focus: doc.activeElement };
      update.dirty = true;
      clearGroupTimer(update);
      return refreshGroup(lookup, item.source, update);
    }

    function changed(key) {
      if (!lookup) return;
      if (!rendered && key === "history") {
        groupUpdate(lookup, key).dirty = true;
        return;
      }
      lookup.revisions[key]++;
      if (!rendered) return;
      const update = groupUpdate(lookup, key);
      update.dirty = true;
      scheduleGroup(lookup, key, update);
    }

    // Remove rows as soon as the store reports deletion. A reply taken before the
    // deletion is invalidated even when it included a hidden lookahead row.
    function onHistoryRemoved(event) {
      if (!lookup || !event) return;
      lookup.revisions.history++;
      const update = lookup.updates.get("history");
      if (event.allHistory && update) {
        clearGroupTimer(update);
        update.expansion = null;
        update.dirty = false;
      }
      if (!rendered) return;
      const { groups, text } = rendered;
      const old = groups.history.items;
      const items = event.allHistory ? [] : old.filter(item => !event.urls?.includes(item.url));
      if (items.length !== old.length) {
        render({ ...groups, history: { ...groups.history, items } }, text, rows[current]?.item);
      }
      if (!event.allHistory && (update?.running || (items.length !== old.length && old.length > visibleCount("history")))) {
        const history = groupUpdate(lookup, "history");
        history.dirty = true;
        scheduleGroup(lookup, "history", history);
      }
    }

    function onTabUpdated(_id, info, tab) {
      if (info && ("title" in info || "url" in info)) changed("tabs");
      if (!lookup || typeof info?.title !== "string" || tab?.incognito !== false || !isWeb(tab.url)) return;
      const fold = value => value.normalize("NFKD").toLowerCase().replace(/\p{M}/gu, "");
      const text = fold(lookup.text);
      const terms = text.match(/[\p{L}\p{N}]+/gu) || [text];
      const titleAndUrl = fold(`${info.title}\n${tab.url}`);
      const items = rendered?.groups.history.items;
      if (!items || items.some(item => item.url === tab.url) || terms.some(term => titleAndUrl.includes(term))) changed("history");
    }

    const subscriptions = [];
    function startChanges() {
      if (subscriptions.length) return;
      function listen(event, listener) {
        if (!event?.addListener) return;
        event.addListener(listener);
        subscriptions.push(() => event.removeListener(listener));
      }
      for (const name of ["onCreated", "onChanged", "onRemoved", "onMoved"]) listen(bookmarks?.[name], () => changed("bookmarks"));
      for (const name of ["onCreated", "onRemoved", "onReplaced", "onMoved", "onAttached"]) listen(chrome.tabs?.[name], () => changed("tabs"));
      listen(chrome.tabs?.onUpdated, onTabUpdated);
      listen(chrome.history?.onVisited, item => {
        if (item?.incognito !== true && isWeb(item?.url)) changed("history");
      });
      listen(chrome.history?.onVisitRemoved, onHistoryRemoved);
      if (withClosed) listen(chrome.sessions.onChanged, () => changed("closed"));
    }
    function stopChanges() {
      for (const unsubscribe of subscriptions.splice(0)) unsubscribe();
    }

    async function search(raw) {
      if (!alive || panel.hidden || composing) return;
      cancel();
      closeBookmarkEditor();
      clear();
      const text = clean(raw);
      if (!text) { say("검색어를 입력하세요."); return; }
      const revisions = { history: 0, bookmarks: 0, tabs: 0, closed: 0, extensions: 0 };
      const search = lookup = { text, revisions, updates: new Map() };
      say("찾는 중…");
      const readAt = { ...revisions };
      const keys = currentSources().map(source => source.key);
      const groups = Object.fromEntries(await Promise.all(keys.map(async key => [key, await readGroup(key, text, batch)])));
      while (lookup === search) {
        const dirty = keys.filter(key => readAt[key] !== revisions[key]);
        if (!dirty.length) {
          render(groups, text);
          const history = search.updates.get("history");
          if (history) scheduleGroup(search, "history", history);
          return;
        }
        for (const key of dirty) readAt[key] = revisions[key];
        await Promise.all(dirty.map(async key => { groups[key] = await readGroup(key, text, batch); }));
      }
    }

    function open() {
      panel.hidden = false;
      toggle.setAttribute("aria-expanded", "true");
      input.setAttribute("aria-expanded", "true");
      if (!status.textContent) say("검색어를 입력하세요.");
      startChanges();
      startWatch(); // the permission may have been revoked or granted elsewhere
      input.focus();
    }
    function close() {
      composing = false;
      cancel(); stopChanges();
      stopWatch();
      closeBookmarkEditor();
      panel.hidden = true;
      setExt(false);
      toggle.setAttribute("aria-expanded", "false");
      input.setAttribute("aria-expanded", "false");
      input.value = ""; clear(); say("");
      toggle.focus();
    }

    toggle.addEventListener("click", () => (panel.hidden ? open() : close()));
    extToggle.addEventListener("click", () => toggleExt());
    extToggle.addEventListener("keydown", (event) => { if (event.key === "Escape") { event.preventDefault(); close(); } });
    editClose.addEventListener("click", () => closeBookmarkEditor(true));
    for (const [action, { field, button }] of Object.entries(bookmarkEdits)) {
      button.addEventListener("click", () => saveBookmark(action));
      if (action === "move") continue;
      field.addEventListener("keydown", (event) => {
        if (event.key !== "Enter" || event.isComposing || event.keyCode === 229) return;
        event.preventDefault();
        return saveBookmark(action);
      });
    }
    editTitle.addEventListener("input", paintBookmarkControls);
    editUrl.addEventListener("input", () => {
      editUrl.removeAttribute("aria-invalid");
      if (editStatus.textContent === invalidBookmarkUrl) editStatus.textContent = "";
      paintBookmarkControls();
    });
    editFolder.addEventListener("change", paintBookmarkControls);
    editorPanel.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      closeBookmarkEditor(true);
    });
    function scheduleInput(event) {
      if (panel.hidden) return;
      const text = clean(input.value);
      if (!composing && !event?.isComposing && lookup?.text === text) return;
      cancel();
      closeBookmarkEditor();
      clear();
      if (composing || event?.isComposing) { say(""); return; }
      if (!text) { say("검색어를 입력하세요."); return; }
      const mine = seq;
      timer = win.setTimeout(() => { timer = null; if (mine === seq) search(input.value); }, delay);
    }
    input.addEventListener("input", scheduleInput);
    input.addEventListener("compositionstart", () => { composing = true; scheduleInput(); });
    input.addEventListener("compositionend", () => { composing = false; scheduleInput(); });
    input.addEventListener("keydown", (event) => {
      if (composing || event.isComposing || event.keyCode === 229) return;
      const key = event.key;
      if (key === "Escape") { event.preventDefault(); close(); }
      else if (key === "ArrowDown" || key === "ArrowUp") { event.preventDefault(); if (rows.length) highlight(current + (key === "ArrowDown" ? 1 : -1)); }
      else if (key === "Enter") {
        event.preventDefault();
        if (timer !== null) { win.clearTimeout(timer); timer = null; return search(input.value); } // results for this text are not there yet
        if (event.repeat && rows[current]?.item.source === "closed") return;
        if (rows[current]) return choose(rows[current].item);
      }
    });

    return {
      el, open, close, search, selectors: SELECTORS,
      destroy() {
        alive = false; cancel(); stopChanges(); stopWatch(); closeBookmarkEditor(); clear(); el.remove?.();
      },
    };
  }

  const api = { mount, isWeb, SELECTORS, LIMIT };
  r.NaruLocalSearch = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
