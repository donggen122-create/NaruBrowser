// Pure helper functions and command-palette builders extracted from frame-shell.js.
// Zero HTML sinks (uses createElement/createElementNS and textContent exclusively).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const SVG_NS = "http://www.w3.org/2000/svg";
  const SHELL_PREFIX = "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/";
  /** @type {typeof import("./settings-catalog.js") | undefined} */
  let settingsCatalog = r.NaruSettingsCatalog ||
    (typeof require === "function" ? require("./settings-catalog.js") : undefined);

  async function loadSettingsCatalog() {
    if (settingsCatalog) return;
    // The frame document is a classic script entry point. Load the shared, packaged catalog under script-src 'self'.
    await import("./settings-catalog.js");
    settingsCatalog = r.NaruSettingsCatalog;
  }

  const DEFAULT_BOOKMARKS = [
    { id: "github", label: "GitHub", url: "https://github.com" },
    { id: "youtube", label: "YouTube", url: "https://www.youtube.com" },
    { id: "naver", label: "Naver", url: "https://www.naver.com" },
    { id: "google", label: "Google", url: "https://www.google.com" },
    { id: "vault", label: "Naru Vault", url: "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/vault.html" },
    { id: "chat", label: "Naru Chat", url: "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/conversation.html" },
  ];

  const NARU_SCREENS = [
    { id: "screen-vault", group: "나루 화면", title: "Vault 보안 센터", page: "vault.html" },
    { id: "screen-settings", group: "나루 화면", title: "나루 설정", page: "settings.html" },
    { id: "screen-extensions", group: "나루 화면", title: "확장 프로그램 관리", page: "settings.html#devices-extensions" },
    { id: "screen-tasks", group: "나루 화면", title: "작업 목록", page: "tasks.html" },
    { id: "screen-scheduled-routines", group: "나루 화면", title: "예약 루틴", page: "routines.html" },
    { id: "screen-sync", group: "나루 화면", title: "클라우드 동기화", page: "cloud-sync.html" },
    { id: "screen-activity", group: "나루 화면", title: "상황 인식 · 활동 기록", page: "context-activity.html" },
    { id: "screen-profiles", group: "나루 화면", title: "프로필 관리", page: "profiles.html" },
    { id: "screen-terminal", group: "나루 화면", title: "내장 터미널", page: "terminal.html" },
    { id: "screen-usage", group: "나루 화면", title: "사용량 리포트", page: "usage-report.html" },
  ];
  const SETTINGS_SHORTCUTS = [
    { id: "screen-shortcuts", sectionId: "keyboard-shortcuts" },
    { id: "screen-adblock", sectionId: "ad-blocking" },
    { id: "screen-search-engines", rowId: "default-search-engine" },
  ];

  /** @param {any} ev @param {boolean} composing */
  function isImeKeyEvent(ev, composing) {
    return Boolean(
      composing || (ev && (ev.isComposing === true || ev.keyCode === 229 || ev.key === "Process"))
    );
  }

  /** @param {any} parent @param {any[]} nodes */
  function setChildren(parent, nodes) {
    const valid = nodes.filter(Boolean);
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren(...valid);
      return;
    }
    while (parent.children && parent.children.length > 0) {
      parent.removeChild(parent.children[parent.children.length - 1]);
    }
    for (const node of valid) {
      parent.appendChild(node);
    }
  }

  /** @param {Document} doc @param {string} tag @param {any} [opts] @param {any[]} [children] */
  function el(doc, tag, opts, children) {
    const node = doc.createElement(tag);
    if (opts && opts.cls) node.className = opts.cls;
    if (opts && opts.text !== undefined) node.textContent = String(opts.text);
    if (opts && opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        if (v !== undefined && v !== null) node.setAttribute(k, String(v));
      }
    }
    if (Array.isArray(children)) {
      for (const child of children) {
        if (child) node.appendChild(child);
      }
    }
    return node;
  }

  /** @param {Document} doc @param {string[]} paths @param {number} [size] */
  function frameSvg(doc, paths, size) {
    const px = String(size || 15);
    const svg = doc.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 16 16");
    svg.setAttribute("width", px);
    svg.setAttribute("height", px);
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "1.5");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    svg.setAttribute("aria-hidden", "true");
    for (const d of paths) {
      const p = doc.createElementNS(SVG_NS, "path");
      p.setAttribute("d", d);
      svg.appendChild(p);
    }
    return svg;
  }

  /** @param {Document} doc @param {string} name @param {number} [size] */
  function icon(doc, name, size) {
    const iconsApi = (typeof globalThis !== "undefined" && /** @type {any} */ (globalThis).NaruIcons) || r.NaruIcons;
    if (iconsApi && typeof iconsApi.icon === "function" && iconsApi.spec && iconsApi.spec(name)) {
      return iconsApi.icon(doc, name, { size: size || 15 });
    }
    /** @type {Record<string, string[]>} */
    const extra = {
      back: ["M10 3.5L5.5 8 10 12.5"],
      forward: ["M6 3.5L10.5 8 6 12.5"],
      reload: ["M13 8a5 5 0 1 1-1.3-3.4", "M13 3v3h-3"],
      lock: ["M4.5 7.5h7a1 1 0 0 1 1 1v4a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-4a1 1 0 0 1 1-1z", "M5.5 7.5V5.5a2.5 2.5 0 0 1 5 0v2"],
      warn: ["M8 2.5L14 13H2L8 2.5z", "M8 6.5v3", "M8 11.2h.01"],
      key: ["M5.5 10.5a2.8 2.8 0 1 1 2.2-4.5l5.8 0v2.2h-1.8v1.5h-1.8V8.2H8.1a2.8 2.8 0 0 1-2.6 2.3z"],
      split: ["M2.5 3.5h11v9h-11z", "M8 3.5v9"],
      swap: ["M3 6h10l-2.5-2.5", "M13 10H3l2.5 2.5"],
      find: ["M7 11.5a4.5 4.5 0 1 1 0-9 4.5 4.5 0 0 1 0 9z", "M10.5 10.5L13.5 13.5"],
      up: ["M4 10l4-4 4 4"],
      down: ["M4 6l4 4 4-4"],
      mute: ["M3 6.5h2.5L9 3.5v9L5.5 9.5H3z", "M11 6l3 4", "M14 6l-3 4"],
      pin: ["M5.5 3.5h5v2l1.5 2v1H8.5v4h-1v-4H4v-1l1.5-2z"],
      more: ["M4 8h.01", "M8 8h.01", "M12 8h.01"],
      shield: ["M8 2.5l5 2v3.8c0 2.8-2 4.8-5 5.7-3-.9-5-2.9-5-5.7V4.5l5-2z"],
      star: ["M8 2.3l1.8 3.6 4 .6-2.9 2.8.7 4-3.6-1.9-3.6 1.9.7-4-2.9-2.8 4-.6z"],
      download: ["M8 2.5v7.5", "M5 7l3 3 3-3", "M3 13h10"],
      volume: ["M3 6.5h2.5L9 3.5v9L5.5 9.5H3z", "M11.5 5.5a3.5 3.5 0 0 1 0 5"],
      plug: ["M6 2.5v3", "M10 2.5v3", "M4.5 5.5h7v2.5a3.5 3.5 0 0 1-7 0z", "M8 11.5v2.5"],
      pause: ["M5.5 3.5v9", "M10.5 3.5v9"],
      play: ["M5 3.5l7 4.5-7 4.5z"],
      folder: ["M2.5 4.5h4l1.5 1.5h5.5v6h-11z"],
      "win-min": ["M3.5 8.5h9"],
      "win-max": ["M3.5 3.5h9v9h-9z"],
      "win-restore": ["M5 3.5h7.5V11", "M3.5 5.5h7v7h-7z"],
      "win-close": ["M4 4l8 8", "M12 4l-8 8"],
    };
    return frameSvg(doc, extra[name] || ["M8 3.5v9M3.5 8h9"], size || 15);
  }

  /** @param {unknown} url */
  function safeFaviconSrc(url) {
    if (typeof url !== "string") return "";
    const trimmed = url.trim();
    if (!trimmed || /[\x00-\x1f\s\\]/.test(trimmed)) return "";
    if (trimmed.startsWith("chrome-extension://") && trimmed.length <= 2048) {
      return trimmed;
    }
    if (/^data:image\/png;base64,[A-Za-z0-9+/=]{8,65536}$/.test(trimmed)) {
      return trimmed;
    }
    return "";
  }

  /** @type {Readonly<Record<string, string>>} */
  const COMPAT_BREADCRUMBS = Object.freeze({
    profiles: "프로필",
    conversations: "대화 목록",
    devices: "기기와 도구",
    import: "0.8에서 가져오기",
    migration: "대화 옮기기",
  });

  /** @param {string} path @param {string} hash @returns {string | undefined} */
  function settingsBreadcrumb(path, hash) {
    const catalog = settingsCatalog;
    if (!catalog) return path === "settings.html" ? "나루 · 설정" : undefined;
    /** @type {(string | null | undefined)[]} */
    let labels;
    if (path === "settings.html") {
      const route = catalog.resolveRoute(hash);
      if (route.kind === "compat" && route.legacySection) {
        labels = [COMPAT_BREADCRUMBS[route.legacySection] || catalog.PAGES[route.legacySection]?.label];
      } else {
        const page = catalog.PAGES[route.pageId || "general"];
        const parent = catalog.MEMORY_PAGES.includes(page.id)
          ? catalog.GROUPS.flatMap(({ pages }) => pages).find((entry) => entry.id === "memory")
          : undefined;
        const tab = page.tabs?.find((entry) => entry.id === route.tabId);
        const section = catalog.SECTIONS.find((entry) => entry.pageId === page.id &&
          entry.tabId === route.tabId && entry.id === route.sectionId);
        labels = [
          parent?.label,
          page.label,
          tab?.label,
          route.rowId ? catalog.ROW_BY_ID[route.rowId]?.label : section?.title,
        ];
      }
    } else {
      const page = Object.values(catalog.PAGES).find((entry) => entry.href === path + hash);
      if (!page) return undefined;
      labels = [page.label];
    }
    return ["나루 · 설정", ...labels.filter(Boolean)].join(" › ");
  }

  /** @param {string} url @param {string} title */
  function displayAddress(url, title) {
    if (!url) return "나루 · 새 탭 / 워크스페이스";
    if (url === "about:blank") return title || "비공개 새 탭";
    if (url.startsWith(SHELL_PREFIX)) {
      const path = activeNaruPage(url);
      const hashIdx = url.indexOf("#");
      const breadcrumb = settingsBreadcrumb(path, hashIdx >= 0 ? url.slice(hashIdx) : "");
      if (breadcrumb) return breadcrumb;
      /** @type {Record<string, string>} */
      const names = {
        "newtab.html": "나루 · 새 탭 / 워크스페이스",
        "conversation.html": "나루 · 대화",
        "vault.html": "나루 · Vault 보안 센터",
        "tasks.html": "나루 · 작업",
        "routines.html": "나루 · 예약 루틴",
        "context-activity.html": "나루 · 상황 인식 · OCR",
        "cloud-sync.html": "나루 · 클라우드 동기화",
      };
      return Object.hasOwn(names, path) ? names[path] : (title ? "나루 · " + title : "나루");
    }
    return url.replace(/^https?:\/\//, "");
  }

  /** @param {string} url */
  function activeNaruPage(url) {
    if (!url || !url.startsWith(SHELL_PREFIX)) return "";
    return url.slice(SHELL_PREFIX.length).split(/[?#]/)[0] || "";
  }

  /** @param {string} url */
  function securityKind(url) {
    if (!url || url.startsWith("chrome-extension://") || url === "about:blank") return "naru";
    if (url.startsWith("https://")) return "https";
    if (url.startsWith("http://")) return "http";
    return "naru";
  }

  /** @param {string} method @param {string} path @param {any} [body] */
  async function apiCall(method, path, body) {
    const bridge = (typeof globalThis !== "undefined" && /** @type {any} */ (globalThis).naruApi) || r.naruApi;
    if (typeof bridge === "function") {
      const reply = await bridge(method, path, body);
      if (reply && typeof reply === "object" && reply.ok === undefined) {
        return { ...reply, ok: reply.status >= 200 && reply.status < 300 };
      }
      return reply;
    }
    const res = await fetch("https://naru-api.localhost" + path, {
      method,
      headers: body !== undefined ? { "Content-Type": "application/json" } : undefined,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  }

  /** @param {Document} doc @param {any} win */
  function isDarkActive(doc, win) {
    const attr = doc.documentElement && doc.documentElement.getAttribute
      ? doc.documentElement.getAttribute("data-theme")
      : null;
    if (attr === "dark") return true;
    if (attr === "light") return false;
    try {
      const stored = win.localStorage && win.localStorage.getItem("naru.appearance.theme");
      if (stored === "dark") return true;
      if (stored === "light") return false;
    } catch { /* ignore storage access errors */ }
    return !!(win.matchMedia && win.matchMedia("(prefers-color-scheme: dark)").matches);
  }

  /** @param {any} frameData @param {any} aiState @param {string} query @param {{ isPrivatePane?: boolean }} [opts] */
  function buildCommandPaletteItems(frameData, aiState, query, opts) {
    const hasWindow = Boolean(frameData && frameData.window && typeof frameData.window === "object");
    const w = (hasWindow && frameData.window) || {};
    const isPrivate = Boolean((opts && opts.isPrivatePane) || (hasWindow && w.is_private === true));
    const isAppWindow = Boolean(hasWindow && w.is_app_window === true);
    const tabs = Array.isArray(w.tabs) ? w.tabs : [];
    const bookmarks = hasWindow && !isPrivate && !isAppWindow && Array.isArray(w.bookmarks) ? w.bookmarks : [];
    const closedTabs = hasWindow && !isPrivate && !isAppWindow && Array.isArray(w.closed_tabs) ? w.closed_tabs : [];
    const ws = hasWindow && !isPrivate && !isAppWindow && aiState && aiState.ai && aiState.ai.workspace;
    const chats = ws && Array.isArray(ws.conversations)
      ? ws.conversations.filter((c) => !c.archived)
      : [];

    /** @type {any[]} */
    const items = [];
    for (const tab of tabs) {
      items.push({
        id: "tab-" + tab.id,
        group: "열린 탭",
        title: tab.title || displayAddress(tab.url, ""),
        subtitle: tab.url || "",
        payload: { action: "activate_tab", tab_id: tab.id },
      });
    }
    for (const chat of chats.slice(0, 12)) {
      items.push({
        id: "chat-" + chat.id,
        group: "대화",
        title: chat.title || "새 대화",
        subtitle: "AI 대화 열기",
        commandPayload: { type: "ai_select_conversation", id: chat.id },
        payload: { action: "open_naru_page", page: "conversation.html" },
      });
    }
    for (const bm of bookmarks) {
      items.push({
        id: "bm-" + bm.id,
        group: "북마크",
        title: bm.label || bm.url,
        subtitle: bm.url,
        payload: { action: "create_tab", url: bm.url, activate: true },
      });
    }
    closedTabs.forEach((ct, index) => {
      items.push({
        id: "closed-" + index,
        group: "최근 닫은 탭",
        title: ct.title || ct.url,
        subtitle: ct.url,
        payload: { action: "reopen_closed_index", index },
      });
    });
    if (hasWindow && !isPrivate && !isAppWindow) {
      for (const scr of NARU_SCREENS) {
        items.push({
          id: scr.id,
          group: scr.group,
          title: scr.title,
          subtitle: scr.page,
          payload: { action: "open_naru_page", page: scr.page },
        });
      }
      const catalog = settingsCatalog;
      if (catalog) {
        for (const { id, sectionId, rowId } of SETTINGS_SHORTCUTS) {
          const row = rowId ? catalog.ROW_BY_ID[rowId] : undefined;
          const section = catalog.SECTIONS.find((entry) => entry.id === (row?.sectionId || sectionId));
          if (!section) continue;
          const { href: page } = catalog.resolveRoute(`${section.pageId}/${section.id}`);
          items.push({
            id,
            group: "나루 화면",
            title: row?.label || section.title,
            subtitle: page,
            payload: { action: "open_naru_page", page },
          });
        }
      }
    }
    items.push(
      { id: "cmd-new-tab", group: "명령", title: "새 탭 열기", subtitle: "Ctrl+T", payload: { action: "create_tab", url: "", activate: true } },
    );
    if (hasWindow && !isAppWindow) {
      items.push(
        { id: "cmd-split", group: "명령", title: w.split_tab_id ? "분할 보기 닫기" : "분할 보기 열기", subtitle: "Ctrl+Shift+S", payload: { action: "toggle_split" } },
      );
    }
    items.push(
      { id: "cmd-private", group: "명령", title: "새 비공개 창 열기", subtitle: "Ctrl+Shift+N", payload: { action: "new_private_window" } },
      { id: "cmd-print", group: "명령", title: "현재 페이지 인쇄", subtitle: "Ctrl+P", payload: { action: "print" } },
      { id: "cmd-find", group: "명령", title: "페이지 내 찾기", subtitle: "Ctrl+F", payload: { action: "open_find" } },
    );
    if (hasWindow && !isAppWindow) {
      items.push(
        { id: "cmd-sidebar", group: "명령", title: "사이드바 토글", subtitle: "Ctrl+\\", payload: { action: "toggle_sidebar" } },
      );
      if (!isPrivate) {
        items.push({
          id: "cmd-bookmarks-bar",
          group: "명령",
          title: w.bookmarks_bar_visible ? "북마크 바 숨기기" : "북마크 바 표시",
          subtitle: "Ctrl+Shift+B",
          payload: { action: "set_bookmarks_bar_visible", visible: !w.bookmarks_bar_visible },
        });
      }
    }

    const activeTab = tabs.find((t) => t.id === w.active_tab_id) || tabs[0] || null;
    if (hasWindow && !isAppWindow && (w.readerActive || w.readerEligible)) {
      items.push({
        id: "cmd-reader",
        group: "명령",
        title: w.readerActive ? "리더 모드 끄기" : "리더 모드 켜기",
        subtitle: "읽기 전용 본문 보기",
        apiPath: "/v1/reader-mode",
        apiPayload: { action: w.readerActive ? "exit" : "enter" },
      });
    }
    if (hasWindow && !isPrivate && !isAppWindow) {
      items.push({
        id: "cmd-sidepanel",
        group: "명령",
        title: w.sidepanel_open ? "AI 사이드 패널 닫기" : "AI 사이드 패널 열기",
        subtitle: "Alt+Shift+Y",
        payload: { action: "toggle_sidepanel" },
      });
    }
    if (hasWindow && !isPrivate && !isAppWindow && Number(w.closed_count || 0) > 0) {
      items.push({
        id: "cmd-reopen",
        group: "명령",
        title: "최근 닫은 탭 다시 열기",
        subtitle: "Ctrl+Shift+T",
        payload: { action: "reopen_tab" },
      });
    }
    if (activeTab) {
      items.push(
        {
          id: "cmd-dup-tab",
          group: "명령",
          title: "현재 탭 복제",
          subtitle: activeTab.title || displayAddress(activeTab.url, ""),
          payload: { action: "duplicate_tab", tab_id: activeTab.id },
        },
        {
          id: "cmd-mute-tab",
          group: "명령",
          title: activeTab.muted ? "현재 탭 음소거 해제" : "현재 탭 음소거",
          subtitle: "오디오 제어",
          payload: { action: "mute_tab", tab_id: activeTab.id, muted: !activeTab.muted },
        },
        {
          id: "cmd-pin-tab",
          group: "명령",
          title: activeTab.pinned ? "현재 탭 고정 해제" : "현재 탭 고정",
          subtitle: "탭 고정 전환",
          payload: { action: "pin_tab", tab_id: activeTab.id, pinned: !activeTab.pinned },
        },
      );
    }
    const activeUrl = String((activeTab && activeTab.url) || "");
    const allowDevtools = Boolean(activeTab && !activeUrl.startsWith("chrome://") && !activeUrl.startsWith("chrome-extension://"));
    items.push(
      { id: "cmd-new-win", group: "명령", title: "새 창 열기", subtitle: "Ctrl+N", payload: { action: "new_window" } },
      ...(allowDevtools
        ? [{ id: "cmd-devtools", group: "명령", title: "개발자 도구 토글", subtitle: "F12", payload: { action: "toggle_devtools" } }]
        : []),
      { id: "cmd-zoom-in", group: "명령", title: "화면 확대", subtitle: "Ctrl++", payload: { action: "zoom_in" } },
      { id: "cmd-zoom-out", group: "명령", title: "화면 축소", subtitle: "Ctrl+-", payload: { action: "zoom_out" } },
      { id: "cmd-zoom-reset", group: "명령", title: "화면 크기 초기화", subtitle: "Ctrl+0", payload: { action: "zoom_reset" } },
    );
    if (hasWindow && !isPrivate && !isAppWindow && settingsCatalog) {
      for (const { pages } of settingsCatalog.GROUPS) {
        for (const entry of pages) {
          const page = entry.href || `settings.html#${entry.id}`;
          items.push({
            id: "screen-" + entry.id,
            group: "설정",
            title: entry.label,
            subtitle: page,
            payload: { action: "open_naru_page", page },
          });
        }
      }
    }

    const q = String(query || "").trim().toLowerCase();
    if (!q) return items.slice(0, 18);
    return items.filter((item) =>
      String(item.title || "").toLowerCase().includes(q)
      || String(item.subtitle || "").toLowerCase().includes(q)
      || String(item.group || "").toLowerCase().includes(q)
    ).slice(0, 18);
  }

  /** @param {Document} doc @param {number} [size] */
  function naruLogoSvg(doc, size) {
    const px = String(size || 22);
    const svg = doc.createElementNS(SVG_NS, "svg");
    svg.setAttribute("class", "naru-brand-svg");
    svg.setAttribute("viewBox", "0 0 32 32");
    svg.setAttribute("width", px);
    svg.setAttribute("height", px);
    svg.setAttribute("fill", "none");
    svg.setAttribute("aria-hidden", "true");
    const pillars = doc.createElementNS(SVG_NS, "path");
    pillars.setAttribute("class", "naru-brand-pillar");
    pillars.setAttribute("d", "M5.5 6.5C5.5 5.1 6.6 4 8 4H10.5C11.3 4 12 4.7 12 5.5V26.5C12 27.3 11.3 28 10.5 28H8C6.6 28 5.5 26.9 5.5 25.5V6.5ZM20 5.5C20 4.7 20.7 4 21.5 4H24C25.4 4 26.5 5.1 26.5 6.5V25.5C26.5 26.9 25.4 28 24 28H21.5C20.7 28 20 27.3 20 26.5V5.5Z");
    const wave = doc.createElementNS(SVG_NS, "path");
    wave.setAttribute("class", "naru-brand-wave");
    wave.setAttribute("d", "M7 5.2C7.6 4.4 8.5 4 9.5 4H11.6C12.5 4 13.3 4.5 13.8 5.2L25 23.6C25.8 24.9 25.4 26.6 24.1 27.4C23.6 27.8 23 28 22.4 28H20.4C19.5 28 18.7 27.5 18.2 26.8L7 8.4C6.2 7.1 6.3 6.1 7 5.2Z");
    svg.appendChild(pillars);
    svg.appendChild(wave);
    return svg;
  }

  const exported = Object.freeze({
    SVG_NS,
    DEFAULT_BOOKMARKS,
    loadSettingsCatalog,
    isImeKeyEvent,
    setChildren,
    el,
    frameSvg,
    icon,
    naruLogoSvg,
    safeFaviconSrc,
    displayAddress,
    activeNaruPage,
    securityKind,
    apiCall,
    isDarkActive,
    buildCommandPaletteItems,
  });

  if (typeof globalThis !== "undefined") {
    /** @type {any} */ (globalThis).NaruFrameShellHelpers = exported;
  }
  if (typeof module === "object" && module && module.exports) {
    module.exports = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
