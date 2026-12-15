// Pure overlay, flyout, and row DOM builders extracted from frame-shell.js.
// Zero HTML sinks (uses createElement/createElementNS and textContent exclusively).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const H =
    r.NaruFrameShellHelpers ||
    (typeof require === "function" ? require("./frame-shell-helpers.js") : null);
  if (!H) {
    throw new Error("frame-shell-helpers.js가 먼저 로드되어야 합니다.");
  }

  const { el, icon, displayAddress } = H;

  /** @param {unknown} rawUrl @returns {string} */
  function sanitizeHttpDownloadUrl(rawUrl) {
    if (typeof rawUrl !== "string") return "";
    const trimmed = rawUrl.trim();
    if (
      !trimmed ||
      trimmed.length > 4096 ||
      /[\u0000-\u001F\u007F-\u009F\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/.test(trimmed)
    ) {
      return "";
    }
    try {
      const parsed = new URL(trimmed);
      if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) {
        return "";
      }
      parsed.username = "";
      parsed.password = "";
      return parsed.href;
    } catch {
      return "";
    }
  }

  /** @param {any} w @returns {any[]} */
  function orderedMruTabs(w) {
    const tabs = w && Array.isArray(w.tabs) ? w.tabs : [];
    if (w?.tab_switch_order === "tab_order") return tabs;
    const byId = new Map();
    for (const tab of tabs) {
      if (tab && Number.isInteger(tab.id)) byId.set(tab.id, tab);
    }
    const seen = new Set();
    /** @type {any[]} */
    const ordered = [];
    const mruIds = w && Array.isArray(w.mru_tab_ids) ? w.mru_tab_ids : [];
    for (const id of mruIds) {
      if (byId.has(id) && !seen.has(id)) {
        seen.add(id);
        ordered.push(byId.get(id));
      }
    }
    for (const tab of tabs) {
      if (tab && !seen.has(tab.id)) {
        seen.add(tab.id);
        ordered.push(tab);
      }
    }
    return ordered;
  }

  /** @param {any} dl @param {boolean} isPrivate */
  function describeDownloadToast(dl, isPrivate) {
    const isPaused = dl.state === "paused" || dl.paused === true;
    const isRunning = dl.state === "in_progress" && !isPaused;
    const isComplete = dl.state === "complete";
    const pct = dl.total_bytes > 0
      ? Math.round((dl.received_bytes / dl.total_bytes) * 100) + "%"
      : "";
    const statusText = isPaused
      ? "일시정지"
      : isRunning
        ? (pct ? pct : "다운로드 중")
        : isComplete
          ? "완료"
          : dl.state === "canceled"
            ? "취소됨"
            : "중단됨";
    const isInterrupted = !isRunning && !isPaused && !isComplete &&
      (dl.state === "interrupted" || dl.state === "canceled");
    const durableUrl = !isPrivate && isInterrupted ? sanitizeHttpDownloadUrl(dl.url) : "";
    return {
      isPaused,
      isRunning,
      isComplete,
      statusText,
      durableUrl,
      label: String(dl.file_name || "파일") + " · " + statusText,
    };
  }

  /**
   * @param {Document} doc
   * @param {any[]} mruTabs
   * @param {number} mruIndex
   * @param {number | null | undefined} activeId
   * @param {{ onSelect?: (tab: any) => void }} [callbacks]
   */
  function buildMruItemNodes(doc, mruTabs, mruIndex, activeId, callbacks) {
    if (!Array.isArray(mruTabs) || mruTabs.length === 0) {
      return [
        el(doc, "li", { cls: "frame-mru-item", text: "열린 탭 없음", attrs: { role: "option", "aria-selected": "false" } }),
      ];
    }
    return mruTabs.map((tab, idx) => {
      const isSelected = idx === mruIndex;
      const isActive = tab.id === activeId;
      const isSleeping = Boolean(tab.sleeping);
      const label = String(tab.title || displayAddress(tab.url || "", "") || "탭");
      /** @type {any[]} */
      const badges = [];
      if (isActive) {
        badges.push(el(doc, "span", { cls: "frame-mru-badge frame-mru-badge--active", text: "현재" }));
      }
      if (isSleeping) {
        badges.push(el(doc, "span", { cls: "frame-mru-badge frame-mru-badge--sleep", text: "절전", attrs: { "data-role": "frame-mru-sleep-badge" } }));
      }
      const btn = el(doc, "button", {
        cls: "frame-mru-btn",
        attrs: { type: "button", title: String(tab.url || label), "data-role": "frame-mru-tab-btn", "data-tab-id": String(tab.id) },
      }, [el(doc, "span", { text: label }), ...badges]);
      if (callbacks && typeof callbacks.onSelect === "function") {
        const onSelect = callbacks.onSelect;
        btn.addEventListener("click", () => onSelect(tab));
      }
      return el(doc, "li", {
        cls: "frame-mru-item" + (isSelected ? " is-selected" : "") + (isActive ? " is-active" : ""),
        attrs: {
          role: "option",
          "aria-selected": String(isSelected),
          "data-role": "frame-mru-item",
          "data-tab-id": String(tab.id),
        },
      }, [btn]);
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} downloads
   * @param {boolean} isPrivate
   * @param {{ onControl?: (id: number, op: string) => void, onDurable?: (url: string) => void }} [callbacks]
   */
  function buildDownloadFlyoutNodes(doc, downloads, isPrivate, callbacks) {
    if (!Array.isArray(downloads) || downloads.length === 0) return [];
    return downloads.slice().reverse().map((dl) => {
      const paused = dl.state === "paused" || dl.paused === true;
      const running = dl.state === "in_progress" && !paused;
      const done = dl.state === "complete";
      const stText = paused ? "일시정지" : running ? "진행 중" : done ? "완료" : "중단됨";
      /** @type {any[]} */
      const rowBtns = [];
      if (running) {
        const pBtn = el(doc, "button", { cls: "frame-mini-btn", text: "일시정지", attrs: { type: "button" } });
        if (callbacks && typeof callbacks.onControl === "function") {
          const onControl = callbacks.onControl;
          pBtn.addEventListener("click", () => onControl(dl.id, "pause"));
        }
        rowBtns.push(pBtn);
      } else if (paused) {
        const rBtn = el(doc, "button", { cls: "frame-mini-btn", text: "재개", attrs: { type: "button" } });
        if (callbacks && typeof callbacks.onControl === "function") {
          const onControl = callbacks.onControl;
          rBtn.addEventListener("click", () => onControl(dl.id, "resume"));
        }
        rowBtns.push(rBtn);
      }
      if (done && dl.can_open_folder) {
        const fBtn = el(doc, "button", { cls: "frame-mini-btn", text: "폴더", attrs: { type: "button" } });
        if (callbacks && typeof callbacks.onControl === "function") {
          const onControl = callbacks.onControl;
          fBtn.addEventListener("click", () => onControl(dl.id, "open_folder"));
        }
        rowBtns.push(fBtn);
      }
      const isInterrupted = !running && !paused && !done &&
        (dl.state === "interrupted" || dl.state === "canceled");
      const durableUrl = !isPrivate && isInterrupted ? sanitizeHttpDownloadUrl(dl.url) : "";
      if (durableUrl) {
        const dBtn = el(doc, "button", {
          cls: "frame-mini-btn",
          text: "백그라운드 재시도",
          attrs: { type: "button", "data-role": "frame-download-durable" },
        });
        if (callbacks && typeof callbacks.onDurable === "function") {
          const onDurable = callbacks.onDurable;
          dBtn.addEventListener("click", () => onDurable(durableUrl));
        }
        rowBtns.push(dBtn);
      }
      return el(doc, "div", { cls: "frame-flyout-row" }, [
        el(doc, "span", { cls: "frame-flyout-label", text: `${String(dl.file_name || "파일")} · ${stText}` }),
        ...rowBtns,
      ]);
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} bookmarks
   * @param {{ onNavigate?: (url: string) => void }} [callbacks]
   */
  function buildBookmarkBarNodes(doc, bookmarks, callbacks) {
    if (!Array.isArray(bookmarks)) return [];
    return bookmarks.slice(0, 16).map((bm) => {
      const chip = el(doc, "button", {
        cls: "frame-bookmark-bar-item",
        text: String(bm.label || bm.title || bm.url || "북마크").slice(0, 24),
        attrs: { type: "button", title: String(bm.url || "") },
      });
      if (callbacks && typeof callbacks.onNavigate === "function") {
        const onNavigate = callbacks.onNavigate;
        chip.addEventListener("click", () => onNavigate(bm.url));
      }
      return chip;
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} bookmarks
   * @param {boolean} editBookmarks
   * @param {{ onNavigate?: (url: string) => void, onRemove?: (id: string) => any }} [callbacks]
   */
  function buildBookmarkTileNodes(doc, bookmarks, editBookmarks, callbacks) {
    if (!Array.isArray(bookmarks)) return [];
    return bookmarks.slice(0, 12).map((bm) => {
      const label = bm.label || bm.title || bm.url;
      const glyph = Array.from(String(label).trim())[0]?.toUpperCase() || "B";
      const btn = el(doc, "button", {
        cls: "frame-tile",
        attrs: { type: "button", title: label + " — " + bm.url },
      }, [
        el(doc, "span", { cls: "frame-tile-glyph", text: glyph }),
        el(doc, "span", { cls: "frame-tile-label", text: label }),
      ]);
      if (callbacks && typeof callbacks.onNavigate === "function") {
        const onNavigate = callbacks.onNavigate;
        btn.addEventListener("click", () => onNavigate(bm.url));
      }
      const removeBtn = el(doc, "button", {
        cls: "frame-tile-remove",
        text: "×",
        attrs: { type: "button", "aria-label": label + " 북마크 삭제", "data-role": "frame-bookmark-remove" },
      });
      removeBtn.hidden = !editBookmarks;
      removeBtn.addEventListener("click", (/** @type {any} */ event) => {
        if (event && typeof event.stopPropagation === "function") event.stopPropagation();
        if (callbacks && typeof callbacks.onRemove === "function") {
          return callbacks.onRemove(bm.id);
        }
      });
      return el(doc, "div", { cls: "frame-tile-wrap" }, [btn, removeBtn]);
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} mediaTabs
   * @param {{ onToggleMute?: (tab: any) => void }} [callbacks]
   */
  function buildMediaHubNodes(doc, mediaTabs, callbacks) {
    if (!Array.isArray(mediaTabs) || mediaTabs.length === 0) return [];
    return mediaTabs.map((t) => {
      const muteBtn = el(doc, "button", {
        cls: "frame-mini-btn",
        text: t.muted ? "음소거 해제" : "음소거",
        attrs: { type: "button", "data-role": "frame-media-mute-btn" },
      });
      if (callbacks && typeof callbacks.onToggleMute === "function") {
        const onToggleMute = callbacks.onToggleMute;
        muteBtn.addEventListener("click", () => onToggleMute(t));
      }
      return el(doc, "div", { cls: "frame-flyout-row" }, [
        el(doc, "span", { cls: "frame-flyout-label", text: `${String(t.title || t.url || "탭")} · ${t.muted ? "음소거됨" : "재생 중"}` }),
        muteBtn,
      ]);
    });
  }

  /**
   * @param {Document} doc
   * @param {any} sp
   * @param {{ onSetPermission?: (origin: string, permKey: string, nextDec: string) => void }} [callbacks]
   */
  function buildSitePermChips(doc, sp, callbacks) {
    if (!sp || !sp.origin || !sp.persistable) {
      return [
        el(doc, "span", { cls: "frame-inline-msg", text: "영구 사이트 권한은 공개 웹(http/https) 출처에만 저장됩니다." }),
      ];
    }
    const labels = [
      ["notifications", "알림"],
      ["camera", "카메라"],
      ["microphone", "마이크"],
      ["geolocation", "위치"],
      ["clipboard", "클립보드"],
    ];
    const rules = sp.rules || {};
    return labels.map(([permKey, label]) => {
      const cur = rules[permKey] || "ask";
      const decLabel = cur === "allow" ? "허용" : cur === "block" ? "차단" : "묻기";
      const nextDec = cur === "ask" ? "allow" : cur === "allow" ? "block" : "ask";
      const btn = el(doc, "button", {
        cls: "frame-inline-btn" + (cur === "allow" ? " frame-inline-btn--ok" : cur === "block" ? " frame-inline-btn--danger" : ""),
        text: label + ":" + decLabel,
        attrs: { type: "button", "data-role": "frame-siteperm-chip", "data-perm": permKey },
      });
      if (callbacks && typeof callbacks.onSetPermission === "function") {
        const onSetPermission = callbacks.onSetPermission;
        btn.addEventListener("click", () => onSetPermission(sp.origin, permKey, nextDec));
      }
      return btn;
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} engines
   * @param {string} activeId
   * @param {boolean} isPriv
   * @param {{ onSelectEngine?: (engineId: string) => void }} [callbacks]
   */
  function buildEngineChoiceChips(doc, engines, activeId, isPriv, callbacks) {
    return engines.map((eng) => {
      const btn = el(doc, "button", {
        cls: "frame-inline-btn" + (eng.id === activeId ? " frame-inline-btn--ok" : ""),
        text: String(eng.name || eng.id),
        attrs: { type: "button", "data-role": "frame-engine-choice", "data-engine": eng.id },
      });
      btn.disabled = isPriv;
      if (callbacks && typeof callbacks.onSelectEngine === "function") {
        const onSelectEngine = callbacks.onSelectEngine;
        btn.addEventListener("click", () => onSelectEngine(eng.id));
      }
      return btn;
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} pinnedExts
   * @param {{ onOpenExtension?: (extId: string) => void }} [callbacks]
   */
  function buildPinnedExtensionNodes(doc, pinnedExts, callbacks) {
    return pinnedExts.map((ext) => {
      const b = el(doc, "button", {
        cls: "frame-pill-btn",
        attrs: {
          type: "button",
          title: String(ext.title || ext.name || ext.id),
          "data-role": "frame-ext-btn",
          "data-ext-id": String(ext.id),
        },
      }, [el(doc, "span", { text: String(ext.name || ext.id).slice(0, 12) })]);
      if (callbacks && typeof callbacks.onOpenExtension === "function") {
        const onOpenExtension = callbacks.onOpenExtension;
        b.addEventListener("click", () => onOpenExtension(ext.id));
      }
      return b;
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} closedTabs
   * @param {{ onReopen?: (index: number) => void }} [callbacks]
   */
  function buildClosedTabNodes(doc, closedTabs, callbacks) {
    return closedTabs.map((ct, index) => {
      const itemBtn = el(doc, "button", {
        cls: "frame-item-btn",
        attrs: { type: "button", title: (ct.title || ct.url) + "\n다시 열기", "data-role": "frame-reopen-closed" },
      }, [el(doc, "span", { cls: "frame-item-label", text: ct.title || ct.url })]);
      if (callbacks && typeof callbacks.onReopen === "function") {
        const onReopen = callbacks.onReopen;
        itemBtn.addEventListener("click", () => onReopen(index));
      }
      return el(doc, "li", { cls: "frame-item-row" }, [itemBtn]);
    });
  }

  /**
   * @param {Document} doc
   * @param {any[]} visibleChats
   * @param {string | null | undefined} activeChatId
   * @param {{ onSelectChat?: (chat: any) => Promise<void> | void }} [callbacks]
   */
  function buildChatItemNodes(doc, visibleChats, activeChatId, callbacks) {
    return visibleChats.map((chat) => {
      const isCurrent = chat.id === activeChatId;
      const btn = el(doc, "button", {
        cls: "frame-item-btn",
        attrs: {
          type: "button",
          title: chat.title || "새 대화",
          ...(isCurrent ? { "aria-current": "true" } : {}),
        },
      }, [
        icon(doc, isCurrent ? "sparkle" : "text", 14),
        el(doc, "span", { cls: "frame-item-label", text: chat.title || "새 대화" }),
      ]);
      if (callbacks && typeof callbacks.onSelectChat === "function") {
        const onSelectChat = callbacks.onSelectChat;
        btn.addEventListener("click", () => onSelectChat(chat));
      }
      return el(doc, "li", { cls: "frame-item-row" + (isCurrent ? " is-active" : "") }, [btn]);
    });
  }

  /**
   * @param {any} chosen
   * @param {boolean} isSelected
   */
  function formatSuggestPreview(chosen, isSelected) {
    const kindLabel = chosen.kind === "Tab"
      ? "열린 탭"
      : chosen.kind === "Bookmark"
        ? "북마크"
        : chosen.kind === "History"
          ? "기록"
          : chosen.kind === "Closed"
            ? "최근 탭"
            : chosen.kind === "Navigate"
              ? "이동"
              : "검색";
    return (isSelected ? "선택됨 · " : "추천 · ") + kindLabel + " · " + String(chosen.title || chosen.url || "");
  }

  /**
   * @param {Document} doc
   * @param {any[]} suggestItems
   * @param {number} suggestIndex
   */
  function buildSuggestItemNodes(doc, suggestItems, suggestIndex) {
    return suggestItems.map((item, idx) => el(doc, "li", {
      cls: idx === suggestIndex ? "is-selected" : "",
      text: String(item.kind || "") + ": " + String(item.title || item.url || ""),
      attrs: { role: "option", "aria-selected": String(idx === suggestIndex) },
    }));
  }

  /**
   * @param {Document} doc
   * @param {any[]} paletteItems
   * @param {number} paletteIndex
   */
  function buildPaletteItemNodes(doc, paletteItems, paletteIndex) {
    return paletteItems.map((item, idx) => el(doc, "li", {
      cls: idx === paletteIndex ? "is-selected" : "",
      text: item.group + ": " + item.title,
      attrs: { "data-selected": String(idx === paletteIndex), "data-cmd-id": item.id },
    }));
  }

  const exported = Object.freeze({
    sanitizeHttpDownloadUrl,
    orderedMruTabs,
    describeDownloadToast,
    buildMruItemNodes,
    buildDownloadFlyoutNodes,
    buildBookmarkBarNodes,
    buildBookmarkTileNodes,
    buildMediaHubNodes,
    buildSitePermChips,
    buildEngineChoiceChips,
    buildPinnedExtensionNodes,
    buildClosedTabNodes,
    buildChatItemNodes,
    formatSuggestPreview,
    buildSuggestItemNodes,
    buildPaletteItemNodes,
  });

  if (typeof globalThis !== "undefined") {
    /** @type {any} */ (globalThis).NaruFrameOverlays = exported;
  }
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
