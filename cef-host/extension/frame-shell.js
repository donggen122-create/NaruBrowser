// Custom CEF Views frame chrome controller (frame-shell.html?pane=sidebar|topbar).
// Communicates strictly with https://naru-api.localhost/v1/frame and /v1/state.
// Builds all DOM via createElement/createElementNS and textContent (zero HTML sinks).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const H =
    r.NaruFrameShellHelpers ||
    (typeof require === "function" ? require("./frame-shell-helpers.js") : null);
  if (!H) {
    throw new Error("frame-shell-helpers.js가 먼저 로드되어야 합니다.");
  }

  const O =
    r.NaruFrameOverlays ||
    (typeof require === "function" ? require("./frame-shell-overlays.js") : null);
  if (!O) {
    throw new Error("frame-shell-overlays.js가 먼저 로드되어야 합니다.");
  }

  const {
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
  } = H;

  const {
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
  } = O;

  const DURABLE_HANDOFF_KEY_PREFIX = "naru_pending_durable_url:";
  const DURABLE_HANDOFF_PAGE = "settings.html#general";

  // Match the active player's canonical site and path, never the page title or query.
  /** @param {string} address */
  function isNetflixWatch(address) {
    return /^https:\/\/(?:www\.)?netflix\.com\/(?:[a-z]{2}(?:-[a-z]{2})?\/)?watch\/[0-9]+\/?(?:[?#]|$)/i.test(address);
  }

  /** @param {Document} doc @param {any} win @param {number | undefined} winId @param {boolean} [isPrivatePane] */
  function createTopbar(doc, win, winId, isPrivatePane) {
    const postAction = (/** @type {any} */ payload) => apiCall("POST", "/v1/frame", { window_id: winId, ...payload });
    let lastFocusSeq = 0;
    let lastPaletteSeq = 0;
    let lastFindSeq = 0;
    let lastOverlayCloseSeq = 0;
    /** @type {number | null} */
    let lastPermId = null;
    /** @type {number | null} */
    let lastDialogId = null;
    /** @type {number | null} */
    let lastAuthId = null;
    let lastExtSig = "";
    let lastFindLiveSig = "";
    let lastZoomWheelMs = 0;
    let lastSwipeWheelMs = 0;
    /** @type {string | null} */
    let lastDragSig = null;
    /** @type {any} */
    let resizeDragTimer = null;
    let currentUrl = "";
    let currentTitle = "";
    /** @type {any} */
    let latestFrame = null;
    /** @type {any} */
    let latestAiState = null;
    let paletteOpen = false;
    let paletteIndex = 0;
    /** @type {any} */
    let paletteOpenedByTrigger = null;
    let paletteOpenedFromHost = false;
    /** @type {any[]} */
    let paletteItems = [];
    let sitePermOpen = false;
    let engineBarOpen = false;
    let bookmarkPopoverOpen = false;
    let bmTitleComposing = false;
    let downloadFlyoutOpen = false;
    let mediaHubOpen = false;
    let overflowOpen = false;
    let mruOpen = false;
    let mruIndex = 0;
    /** @type {any[]} */
    let mruTabs = [];
    /** @type {any} */
    let mruOpenedByTrigger = null;
    /** @type {any[]} */
    let suggestItems = [];
    let suggestIndex = -1;
    let suggestSeq = 0;
    let omniboxBlurred = false;
    /** @type {any} */
    let suggestTimer = null;

    const sidebarOpenBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "사이드바 열기", title: "사이드바 열기 (Ctrl+\\)", "data-role": "frame-sidebar-open" },
    }, [icon(doc, "sidebar", 15)]);
    sidebarOpenBtn.hidden = true;

    const backBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "뒤로", title: "뒤로 (Alt+←)", "data-role": "frame-back" },
    }, [icon(doc, "back", 15)]);
    const fwdBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "앞으로", title: "앞으로 (Alt+→)", "data-role": "frame-forward" },
    }, [icon(doc, "forward", 15)]);
    const reloadBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "새로 고침", title: "새로 고침 (Ctrl+R)", "data-role": "frame-reload" },
    }, [icon(doc, "reload", 15)]);
    const splitBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "분할 보기", title: "분할 보기 전환 (Ctrl+Shift+S)", "aria-pressed": "false", "data-role": "frame-split-toggle" },
    }, [icon(doc, "split", 15)]);

    const navGroup = el(doc, "div", { cls: "frame-nav-group" }, [sidebarOpenBtn, backBtn, fwdBtn, reloadBtn]);
    const spacerLeft = el(doc, "div", { cls: "frame-drag-spacer", attrs: { "data-drag": "true" } });

    const secBadge = el(doc, "button", {
      cls: "frame-sec-badge",
      attrs: { type: "button", title: "사이트 권한 설정 보기", "aria-label": "사이트 권한 설정", "aria-expanded": "false", "data-role": "frame-security-badge" },
    }, [icon(doc, "lock", 13)]);
    const engineBtn = el(doc, "button", {
      cls: "frame-engine-btn",
      text: "DuckDuckGo",
      attrs: { type: "button", title: "검색 엔진 선택", "data-role": "frame-engine-btn" },
    });
    const bangBadge = el(doc, "span", {
      cls: "frame-bang-badge",
      attrs: { "data-role": "frame-bang-badge", "aria-live": "polite" },
    });
    bangBadge.hidden = true;
    const omniboxInput = el(doc, "input", {
      cls: "frame-omnibox-input",
      attrs: {
        type: "text",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: "주소 입력 또는 검색...",
        "aria-label": "주소 및 검색창",
        "data-role": "frame-omnibox",
      },
    });
    const suggestPreviewBtn = el(doc, "button", {
      cls: "frame-cmd-preview",
      attrs: { type: "button", "data-role": "frame-suggest-preview" },
    });
    suggestPreviewBtn.hidden = true;
    const suggestList = el(doc, "ul", {
      cls: "frame-cmd-list",
      attrs: { role: "listbox", "data-role": "frame-suggest-list" },
    });
    const bookmarkStarBtn = el(doc, "button", {
      cls: "frame-icon-btn frame-bookmark-star",
      attrs: {
        type: "button",
        "aria-label": "현재 페이지 북마크 추가/수정",
        "aria-pressed": "false",
        "aria-expanded": "false",
        title: "현재 페이지 북마크",
        "data-role": "frame-bookmark-star",
      },
    }, [icon(doc, "star", 13)]);
    bookmarkStarBtn.hidden = Boolean(isPrivatePane);
    const bmPopTitle = el(doc, "input", {
      cls: "frame-inline-input",
      attrs: {
        type: "text",
        maxlength: "40",
        autocomplete: "off",
        placeholder: "북마크 이름",
        "aria-label": "북마크 이름",
        "data-role": "frame-bookmark-popover-title",
      },
    });
    const bmPopSaveBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--ok",
      text: "저장",
      attrs: { type: "button", "data-role": "frame-bookmark-popover-save" },
    });
    const bmPopRemoveBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--danger",
      text: "삭제",
      attrs: { type: "button", "data-role": "frame-bookmark-popover-remove" },
    });
    bmPopRemoveBtn.hidden = true;
    const bmPopCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "북마크 팝오버 닫기", "data-role": "frame-bookmark-popover-close" },
    }, [icon(doc, "win-close", 12)]);
    const bookmarkPopover = el(doc, "div", {
      cls: "frame-bookmark-popover",
      attrs: { role: "dialog", "aria-label": "북마크 추가", "data-role": "frame-bookmark-popover" },
    }, [bmPopTitle, bmPopSaveBtn, bmPopRemoveBtn, bmPopCloseBtn]);
    bookmarkPopover.hidden = true;
    const kbdBtn = el(doc, "button", {
      cls: "frame-omnibox-kbd",
      text: "Ctrl K",
      attrs: { type: "button", title: "명령 팔레트 열기 (Ctrl+K)", "data-role": "frame-cmd-trigger" },
    });
    const omniboxForm = el(doc, "form", { cls: "frame-omnibox-form" }, [
      secBadge, engineBtn, bangBadge, omniboxInput, suggestPreviewBtn, bookmarkStarBtn, kbdBtn, suggestList,
    ]);

    function updateBangBadge(/** @type {string} */ rawInput) {
      const text = String(rawInput || "").trimStart();
      if (!text.startsWith("!") || text.startsWith("!!")) {
        bangBadge.textContent = "";
        bangBadge.hidden = true;
        return;
      }
      const match = /^!([a-zA-Z0-9_-]{1,24})\s+/.exec(text);
      if (!match) {
        bangBadge.textContent = "";
        bangBadge.hidden = true;
        return;
      }
      const kw = match[1].toLowerCase();
      const catalog = Array.isArray(latestFrame && latestFrame.bangEngines) ? latestFrame.bangEngines : [];
      const hit = catalog.find(
        (/** @type {any} */ entry) => entry && typeof entry.keyword === "string" && entry.keyword.toLowerCase() === kw
      );
      if (hit) {
        bangBadge.textContent = String(hit.name || hit.keyword) + " 검색";
        bangBadge.hidden = false;
      } else {
        bangBadge.textContent = "";
        bangBadge.hidden = true;
      }
    }

    // Inline permission prompt banner (inside 40 DIP bar)
    const permSummary = el(doc, "span", {
      cls: "frame-inline-msg",
      attrs: { id: "frame-perm-desc", tabindex: "0", "data-role": "frame-perm-text" },
    });
    const permAllowAlwaysBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--ok",
      text: "항상 허용",
      attrs: { type: "button", "data-role": "frame-perm-allow-always" },
    });
    const permAllowOnceBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "이번만 허용",
      attrs: { type: "button", "data-role": "frame-perm-allow-once" },
    });
    const permDenyBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--danger",
      text: "차단",
      attrs: { type: "button", "data-role": "frame-perm-deny" },
    });
    const permBar = el(doc, "div", {
      cls: "frame-inline-bar",
      attrs: { role: "alertdialog", "aria-label": "사이트 권한 요청", "aria-describedby": "frame-perm-desc", "data-role": "frame-permission-bar" },
    }, [icon(doc, "shield", 13), permSummary, permAllowAlwaysBtn, permAllowOnceBtn, permDenyBtn]);
    permBar.hidden = true;

    // Inline JS dialog banner (alert / confirm / prompt / beforeunload)
    const dialogOriginBadge = el(doc, "span", {
      cls: "frame-inline-tag",
      attrs: { id: "frame-dialog-origin", tabindex: "0", "data-role": "frame-dialog-origin" },
    });
    const dialogKindBadge = el(doc, "span", {
      cls: "frame-inline-tag",
      text: "알림",
      attrs: { id: "frame-dialog-title" },
    });
    const dialogMsg = el(doc, "span", {
      cls: "frame-inline-msg",
      attrs: { id: "frame-dialog-desc", "data-role": "frame-dialog-text" },
    });
    const dialogPromptInput = el(doc, "input", {
      cls: "frame-inline-input",
      attrs: { type: "text", autocomplete: "off", spellcheck: "false", "aria-label": "대화상자 입력", "data-role": "frame-dialog-input" },
    });
    dialogPromptInput.hidden = true;
    const dialogOkBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--ok",
      text: "확인",
      attrs: { type: "button", "data-role": "frame-dialog-ok" },
    });
    const dialogCancelBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "취소",
      attrs: { type: "button", "data-role": "frame-dialog-cancel" },
    });
    const dialogBar = el(doc, "div", {
      cls: "frame-inline-bar",
      attrs: {
        role: "alertdialog",
        "aria-labelledby": "frame-dialog-title",
        "aria-describedby": "frame-dialog-origin frame-dialog-desc",
        "data-role": "frame-dialog-bar",
      },
    }, [dialogOriginBadge, dialogKindBadge, dialogMsg, dialogPromptInput, dialogOkBtn, dialogCancelBtn]);
    dialogBar.hidden = true;

    // Inline HTTP Basic/Digest auth prompt banner
    const authOriginBadge = el(doc, "span", {
      cls: "frame-inline-tag",
      attrs: { id: "frame-auth-origin", tabindex: "0", "data-role": "frame-auth-origin" },
    });
    const authRealmText = el(doc, "span", {
      cls: "frame-inline-msg",
      attrs: { id: "frame-auth-realm", "data-role": "frame-auth-realm" },
    });
    const authUserInput = el(doc, "input", {
      cls: "frame-inline-input",
      attrs: { type: "text", autocomplete: "off", spellcheck: "false", placeholder: "사용자 이름", "aria-label": "인증 사용자 이름", "data-role": "frame-auth-user" },
    });
    const authPassInput = el(doc, "input", {
      cls: "frame-inline-input",
      attrs: { type: "password", autocomplete: "off", spellcheck: "false", placeholder: "비밀번호", "aria-label": "인증 비밀번호", "data-role": "frame-auth-pass" },
    });
    const authSubmitBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--ok",
      text: "로그인",
      attrs: { type: "button", "data-role": "frame-auth-submit" },
    });
    const authCancelBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "취소",
      attrs: { type: "button", "data-role": "frame-auth-cancel" },
    });
    const authBar = el(doc, "div", {
      cls: "frame-inline-bar",
      attrs: {
        role: "alertdialog",
        "aria-label": "HTTP 인증 요청",
        "aria-describedby": "frame-auth-origin frame-auth-realm",
        "data-role": "frame-auth-bar",
      },
    }, [icon(doc, "key", 13), authOriginBadge, authRealmText, authUserInput, authPassInput, authSubmitBtn, authCancelBtn]);
    authBar.hidden = true;

    // Site permission quick toggles (triggered from lock icon in omnibox)
    const sitePermOriginEl = el(doc, "span", { cls: "frame-inline-tag", attrs: { "data-role": "frame-siteperm-origin" } });
    const sitePermChips = el(doc, "div", { cls: "frame-inline-chips", attrs: { "data-role": "frame-siteperm-chips" } });
    const sitePermCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "사이트 권한 닫기", "data-role": "frame-siteperm-close" },
    }, [icon(doc, "win-close", 12)]);
    const sitePermBar = el(doc, "div", {
      cls: "frame-inline-bar",
      attrs: { role: "dialog", "data-role": "frame-siteperm-bar" },
    }, [icon(doc, "lock", 13), sitePermOriginEl, sitePermChips, sitePermCloseBtn]);
    sitePermBar.hidden = true;

    // Inline search engine selector bar
    const engineChipsWrap = el(doc, "div", { cls: "frame-inline-chips", attrs: { "data-role": "frame-engine-chips" } });
    const engineBarCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "검색 엔진 닫기", "data-role": "frame-engine-close" },
    }, [icon(doc, "win-close", 12)]);
    const engineBar = el(doc, "div", {
      cls: "frame-inline-bar",
      attrs: { role: "dialog", "data-role": "frame-engine-bar" },
    }, [el(doc, "span", { cls: "frame-inline-tag", text: "검색 엔진" }), engineChipsWrap, engineBarCloseBtn]);
    engineBar.hidden = true;

    // Ctrl+K inline command palette (fits cleanly inside the 40 DIP bar without clipping)
    const cmdInput = el(doc, "input", {
      cls: "frame-cmd-input",
      attrs: {
        type: "text",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: "명령, 탭, 대화, 북마크, 화면 검색...",
        "aria-label": "통합 명령 팔레트",
        "aria-describedby": "frame-cmd-preview frame-cmd-counter",
        "data-role": "command-palette-input",
      },
    });
    const cmdPreview = el(doc, "button", {
      cls: "frame-cmd-preview",
      attrs: { type: "button", id: "frame-cmd-preview", "data-role": "command-palette-preview" },
    });
    const cmdCounter = el(doc, "span", { cls: "frame-cmd-counter", text: "0/0", attrs: { id: "frame-cmd-counter" } });
    const cmdLive = el(doc, "span", {
      cls: "ui-sr-only",
      attrs: { id: "frame-cmd-live", role: "status", "aria-live": "polite", "aria-atomic": "true", "data-role": "command-palette-live" },
    });
    const cmdCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "명령 팔레트 닫기", "data-role": "command-palette-close" },
    }, [icon(doc, "win-close", 12)]);
    const cmdList = el(doc, "ul", { cls: "frame-cmd-list", attrs: { "aria-hidden": "true", "data-role": "command-palette-list" } });
    const cmdBar = el(doc, "div", { cls: "frame-cmd-bar", attrs: { "data-role": "command-palette" } }, [
      icon(doc, "search", 13), cmdInput, cmdPreview, cmdCounter, cmdCloseBtn, cmdList,
    ]);
    cmdBar.hidden = true;

    // Inline find bar (Ctrl+F)
    const findInput = el(doc, "input", {
      cls: "frame-find-input",
      attrs: { type: "search", autocomplete: "off", placeholder: "페이지 내 찾기...", "aria-label": "페이지 내 찾기", "data-role": "find-input" },
    });
    const findCount = el(doc, "span", { cls: "frame-find-count", text: "0/0", attrs: { "data-role": "find-count" } });
    const findLive = el(doc, "span", {
      cls: "ui-sr-only",
      attrs: { role: "status", "aria-live": "polite", "aria-atomic": "true", "data-role": "find-live" },
    });
    const findPrevBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "이전 일치", title: "이전 일치 (Shift+F3)", "data-role": "find-prev" },
    }, [icon(doc, "up", 12)]);
    const findNextBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "다음 일치", title: "다음 일치 (F3)", "data-role": "find-next" },
    }, [icon(doc, "down", 12)]);
    const findCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "찾기 닫기", title: "닫기 (Esc)", "data-role": "find-close" },
    }, [icon(doc, "win-close", 12)]);
    const findBar = el(doc, "div", { cls: "frame-find-bar", attrs: { "data-role": "find-bar" } }, [
      icon(doc, "find", 13), findInput, findCount, findLive, findPrevBtn, findNextBtn, findCloseBtn,
    ]);
    findBar.hidden = true;

    const spacerRight = el(doc, "div", { cls: "frame-drag-spacer", attrs: { "data-drag": "true" } });

    // Split controls (visible only when split view is active)
    const splitRatioBtn = el(doc, "button", {
      cls: "frame-zoom-btn",
      text: "50:50",
      attrs: { type: "button", title: "분할 비율 전환 (50:50 / 65:35 / 35:65)", "data-role": "frame-split-ratio" },
    });
    const swapSplitBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "분할 좌우 전환", title: "분할 창 바꾸기", "data-role": "frame-split-swap" },
    }, [icon(doc, "swap", 12)]);
    const closeSplitBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "분할 보기 닫기", title: "분할 보기 닫기", "data-role": "frame-split-close" },
    }, [icon(doc, "win-close", 12)]);
    const splitControls = el(doc, "div", { cls: "frame-split-controls", attrs: { "data-role": "frame-split-controls" } }, [
      splitRatioBtn, swapSplitBtn, closeSplitBtn,
    ]);
    splitControls.hidden = true;

    // Zoom pill (visible when zoom != 100%)
    const zoomResetBtn = el(doc, "button", {
      cls: "frame-zoom-btn",
      text: "100%",
      attrs: { type: "button", title: "확대/축소 초기화 (Ctrl+0)", "data-role": "frame-zoom-reset" },
    });
    const zoomWrap = el(doc, "div", { cls: "frame-zoom-wrap", attrs: { "data-role": "frame-zoom" } }, [zoomResetBtn]);
    zoomWrap.hidden = true;

    // Download toast (visible when downloads exist in normal window)
    const downloadName = el(doc, "span", { cls: "frame-download-name" });
    const downloadPauseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "다운로드 일시정지", title: "일시정지", "data-role": "frame-download-pause" },
    }, [icon(doc, "pause", 11)]);
    const downloadResumeBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "다운로드 재개", title: "재개", "data-role": "frame-download-resume" },
    }, [icon(doc, "play", 11)]);
    const downloadCancelBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "다운로드 취소", title: "취소", "data-role": "frame-download-cancel" },
    }, [icon(doc, "win-close", 11)]);
    const downloadFolderBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "폴더에서 보기", title: "폴더에서 보기", "data-role": "frame-download-folder" },
    }, [icon(doc, "folder", 11)]);
    const downloadDurableBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "백그라운드 재시도",
      attrs: { type: "button", title: "중단된 다운로드를 백그라운드(BITS)로 재시도", "data-role": "frame-download-durable" },
    });
    downloadDurableBtn.hidden = true;
    const downloadDismiss = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "다운로드 알림 닫기", "data-role": "frame-download-dismiss" },
    }, [icon(doc, "win-close", 11)]);
    const downloadToast = el(doc, "div", {
      cls: "frame-download-toast",
      attrs: { role: "status", "data-role": "frame-download-toast" },
    }, [downloadName, downloadPauseBtn, downloadResumeBtn, downloadCancelBtn, downloadFolderBtn, downloadDurableBtn, downloadDismiss]);
    downloadToast.hidden = true;

    const privateBadge = el(doc, "span", {
      cls: "frame-private-badge",
      attrs: { "data-role": "frame-private-badge" },
    }, [icon(doc, "shield", 12), el(doc, "span", { text: "비공개" })]);
    privateBadge.hidden = true;

    const vaultLabel = el(doc, "span", { cls: "ui-sr-only", text: "Vault" });
    const vaultBtn = el(doc, "button", {
      cls: "frame-pill-btn frame-pill-btn--vault-locked",
      attrs: { type: "button", title: "나루 Vault 보안 센터 열기", "data-role": "frame-vault-status" },
    }, [icon(doc, "key", 14), vaultLabel]);
    const vaultSuggestSaveBtn = el(doc, "button", {
      cls: "frame-pill-btn",
      attrs: { type: "button", title: "현재 사이트 로그인 정보 저장 제안", "data-role": "frame-vault-suggest-save" },
    }, [icon(doc, "key", 12), el(doc, "span", { text: "저장 제안" })]);
    vaultSuggestSaveBtn.hidden = true;

    const vaultSaveBarText = el(doc, "span", {
      cls: "frame-vault-save-text",
      attrs: { "data-role": "frame-vault-save-text" },
    });
    const vaultSaveOpenBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--primary",
      text: "Vault 보안 창에서 저장",
      attrs: { type: "button", "data-role": "frame-vault-save-open" },
    });
    const vaultSaveDismissBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "로그인 저장 제안 닫기", "data-role": "frame-vault-save-dismiss" },
    }, [icon(doc, "win-close", 11)]);
    const vaultSaveBar = el(doc, "div", {
      cls: "frame-vault-save-bar",
      attrs: { role: "status", "aria-live": "polite", "data-role": "frame-vault-save-bar" },
    }, [vaultSaveBarText, vaultSaveOpenBtn, vaultSaveDismissBtn]);
    vaultSaveBar.hidden = true;

    const askBtn = el(doc, "button", {
      cls: "frame-pill-btn frame-pill-btn--ask",
      attrs: { type: "button", "aria-pressed": "false", title: "나루 AI 옆 패널 열기/닫기 (Alt+Shift+Y)", "data-role": "frame-ask-naru" },
    }, [icon(doc, "sparkle", 13), el(doc, "span", { cls: "frame-ask-label", text: "나루 AI" })]);

    const extBar = el(doc, "div", {
      cls: "frame-nav-group",
      attrs: { "data-role": "frame-pinned-extensions" },
    });
    const extBadgeCount = el(doc, "span", { text: "0" });
    const extBadge = el(doc, "span", {
      cls: "frame-pill-btn frame-ext-badge",
      attrs: { "data-role": "frame-ext-badge", title: "고정된 확장 프로그램 수" },
    }, [icon(doc, "plug", 12), extBadgeCount]);
    extBadge.hidden = true;

    const mediaWindowBtn = el(doc, "button", {
      cls: "frame-pill-btn",
      attrs: { type: "button", "data-role": "frame-open-media",
        "aria-label": "현재 페이지를 영상 창에서 열기",
        title: "영상이나 DRM 재생이 안 될 때 현재 페이지를 WebView2에서 엽니다. 로그인이 별도로 필요할 수 있습니다." },
    }, [icon(doc, "video", 14), el(doc, "span", { text: "영상 창" })]);
    mediaWindowBtn.hidden = true;
    const inlineLabel = "이 탭에서 영상 모드 켜기";
    const inlineHint = "현재 탭 안에서 WebView2로 다시 엽니다. 사이트에 별도로 로그인해야 할 수 있습니다.";
    const inlineMediaBtn = el(doc, "button", {
      cls: "frame-pill-btn",
      attrs: { type: "button", "data-role": "frame-inline-media", "aria-label": inlineLabel, title: inlineHint },
    }, [icon(doc, "video", 14), el(doc, "span", { text: "탭 영상 모드" })]);
    inlineMediaBtn.hidden = true;
    const inlineBadge = el(doc, "span", {
      cls: "frame-pill-btn frame-watch-btn frame-inline-badge",
      attrs: { "data-role": "frame-inline-badge", role: "status", "aria-label": "이 탭에서 영상 모드 사용 중",
        title: "이 탭은 WebView2를 사용합니다. 일반 탭과 사이트 로그인이 분리됩니다." },
    }, [icon(doc, "video", 14), el(doc, "span", { text: "영상 모드" })]);
    inlineBadge.hidden = true;
    // Permission requests occupy the omnibox, including the overflow toolbar.
    // Keep the player shortcut outside that slot, without dismissing the request.
    const watchBtn = el(doc, "button", {
      cls: "frame-pill-btn frame-watch-btn",
      attrs: { type: "button", "data-role": "frame-watch-media",
        "aria-label": "넷플릭스를 이 탭에서 영상 모드로 열기", title: inlineHint },
    }, [icon(doc, "video", 14), el(doc, "span", { text: "이 탭에서 재생" })]);
    watchBtn.hidden = true;
    /** @param {"window" | "inline" | "watch"} mode */
    function openMedia(mode) {
      const w = latestFrame?.window;
      const btn = mode === "window" ? mediaWindowBtn : inlineMediaBtn;
      if (isPrivatePane || btn.hidden || btn.disabled || !w?.mediaWindowSupported || w.inlineMediaActive ||
          w.is_private || w.is_app_window || !Number.isInteger(w.active_tab_id)) return;
      if (mode === "watch" && (watchBtn.hidden || !isNetflixWatch(currentUrl))) return;
      overflowOpen = false;
      updateCenterVisibility();
      if (mode !== "watch") overflowBtn.focus?.();
      void postAction({ action: mode === "window" ? "open_media_window" : "use_tab_media", tab_id: w.active_tab_id });
    }
    mediaWindowBtn.addEventListener("click", () => openMedia("window"));
    inlineMediaBtn.addEventListener("click", () => openMedia("inline"));
    watchBtn.addEventListener("click", () => openMedia("watch"));

    const mediaHubBtn = el(doc, "button", {
      cls: "frame-pill-btn frame-media-hub-btn",
      attrs: { type: "button", "aria-expanded": "false", title: "재생 중이거나 음소거된 탭 관리", "data-role": "frame-media-hub-btn" },
    }, [icon(doc, "volume", 12), el(doc, "span", { text: "미디어" })]);
    mediaHubBtn.hidden = true;
    const mediaHubList = el(doc, "div", { cls: "frame-flyout-list" });
    const mediaHubCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "미디어 목록 닫기", "data-role": "frame-media-hub-close" },
    }, [icon(doc, "win-close", 11)]);
    const mediaHub = el(doc, "div", {
      cls: "frame-media-hub frame-flyout-popover",
      attrs: { role: "dialog", "aria-label": "미디어 탭 목록", "data-role": "frame-media-hub" },
    }, [mediaHubList, mediaHubCloseBtn]);
    mediaHub.hidden = true;

    const downloadFlyoutBtn = el(doc, "button", {
      cls: "frame-pill-btn frame-download-flyout-btn",
      attrs: { type: "button", "aria-expanded": "false", title: "다운로드 목록 보기", "data-role": "frame-download-flyout-btn" },
    }, [icon(doc, "download", 12), el(doc, "span", { text: "다운로드" })]);
    downloadFlyoutBtn.hidden = true;
    const downloadFlyoutList = el(doc, "div", { cls: "frame-flyout-list" });
    const downloadFlyoutDismissAll = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "완료 항목 지우기",
      attrs: { type: "button", "data-role": "frame-download-flyout-clear" },
    });
    const downloadFlyoutCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "다운로드 목록 닫기", "data-role": "frame-download-flyout-close" },
    }, [icon(doc, "win-close", 11)]);
    const downloadFlyout = el(doc, "div", {
      cls: "frame-download-flyout frame-flyout-popover",
      attrs: { role: "dialog", "aria-label": "다운로드 목록", "data-role": "frame-download-flyout" },
    }, [downloadFlyoutList, downloadFlyoutDismissAll, downloadFlyoutCloseBtn]);
    downloadFlyout.hidden = true;

    const bookmarkBar = el(doc, "div", {
      cls: "frame-bookmark-bar",
      attrs: { role: "toolbar", "aria-label": "북마크 바", "data-role": "frame-bookmark-bar" },
    });
    bookmarkBar.hidden = true;
    const adblockLabel = el(doc, "span", { text: "차단 0" });
    const adblockBadge = el(doc, "button", {
      cls: "frame-pill-btn frame-pill-btn--shield",
      attrs: { type: "button", title: "네이티브 광고·추적 차단 설정", "data-role": "frame-adblock-badge" },
    }, [icon(doc, "shield", 12), adblockLabel]);
    const readerBtn = el(doc, "button", {
      cls: "frame-pill-btn",
      attrs: {
        type: "button",
        "aria-pressed": "false",
        "aria-label": "리더 모드 전환",
        title: "리더 모드 (본문 읽기 보기)",
        "data-role": "frame-reader-toggle",
      },
    }, [icon(doc, "text", 12), el(doc, "span", { text: "리더" })]);
    readerBtn.disabled = true;
    const devtoolsBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "개발자 도구 열기/닫기", title: "개발자 도구 (Ctrl+Shift+I)", "data-role": "frame-devtools-toggle" },
    }, [icon(doc, "terminal", 14)]);
    const profileBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "프로필 전환", title: "프로필 관리 / 빠른 전환", "data-role": "frame-profile-switcher" },
    }, [icon(doc, "globe", 14)]);

    const overflowBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "도구 더보기", "aria-expanded": "false", title: "브라우저 도구 더보기", "data-role": "frame-overflow-btn" },
    }, [icon(doc, "dots", 14)]);
    const overflowCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "도구 더보기 닫기", "data-role": "frame-overflow-close" },
    }, [icon(doc, "win-close", 11)]);
    const mruBtn = el(doc, "button", {
      cls: "frame-pill-btn",
      text: "최근 탭",
      attrs: { type: "button", "aria-expanded": "false", title: "최근 탭 전환 (MRU)", "data-role": "frame-mru-btn" },
    });
    const mruTag = el(doc, "span", { cls: "frame-inline-tag", text: "최근 탭" });
    const mruList = el(doc, "ul", {
      cls: "frame-mru-list",
      attrs: { role: "listbox", "aria-label": "최근 사용한 탭 목록", "data-role": "frame-mru-list" },
    });
    const mruCloseBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      attrs: { type: "button", "aria-label": "최근 탭 전환기 닫기", "data-role": "frame-mru-close" },
    }, [icon(doc, "win-close", 12)]);
    const mruBar = el(doc, "div", {
      cls: "frame-inline-bar frame-mru-bar",
      attrs: {
        role: "dialog",
        "aria-label": "최근 탭 전환 (MRU)",
        tabindex: "-1",
        "data-role": "frame-mru-switcher",
      },
    }, [mruTag, mruList, mruCloseBtn]);
    mruBar.hidden = true;

    const overflowBar = el(doc, "div", {
      cls: "frame-overflow-bar",
      attrs: { role: "toolbar", "aria-label": "브라우저 보조 도구", "data-role": "frame-overflow-bar" },
    }, [splitBtn, readerBtn, inlineMediaBtn, mediaWindowBtn, extBadge, mediaHubBtn, downloadFlyoutBtn, mruBtn, devtoolsBtn, profileBtn, vaultSuggestSaveBtn, overflowCloseBtn]);
    overflowBar.hidden = true;

    const centerSlot = el(doc, "div", { cls: "frame-center-slot" }, [
      omniboxForm, cmdBar, mruBar, findBar, permBar, dialogBar, authBar, sitePermBar, engineBar,
      bookmarkPopover, downloadFlyout, mediaHub, overflowBar,
    ]);

    const minBtn = el(doc, "button", {
      cls: "frame-win-btn",
      attrs: { type: "button", "aria-label": "최소화", title: "최소화", "data-role": "frame-minimize" },
    }, [icon(doc, "win-min", 13)]);
    const maxBtn = el(doc, "button", {
      cls: "frame-win-btn",
      attrs: { type: "button", "aria-label": "최대화", title: "최대화", "data-role": "frame-maximize" },
    }, [icon(doc, "win-max", 13)]);
    const closeBtn = el(doc, "button", {
      cls: "frame-win-btn frame-win-btn--close",
      attrs: { type: "button", "aria-label": "창 닫기", title: "닫기", "data-role": "frame-close" },
    }, [icon(doc, "win-close", 13)]);
    const winControls = el(doc, "div", { cls: "frame-win-controls" }, [minBtn, maxBtn, closeBtn]);
    const rightGroup = el(doc, "div", { cls: "frame-right-group" }, [
      splitControls, zoomWrap, downloadToast, privateBadge, vaultSaveBar, extBar, watchBtn, inlineBadge, adblockBadge, vaultBtn, overflowBtn, askBtn, winControls,
    ]);
    const loadBar = el(doc, "div", { cls: "frame-load-bar", attrs: { "aria-hidden": "true", "data-role": "frame-load-bar" } });
    const topbarRow = el(doc, "div", { cls: "frame-topbar-row" }, [
      navGroup, spacerLeft, centerSlot, spacerRight, rightGroup,
    ]);
    const bar = el(doc, "header", { cls: "frame-topbar", attrs: { "data-role": "frame-topbar" } }, [
      topbarRow, bookmarkBar, cmdLive, loadBar,
    ]);

    function updateCenterVisibility() {
      const w = latestFrame && latestFrame.window;
      const permOpen = !!(w && w.pending_permission);
      const dialogOpen = !permOpen && !!(w && w.pending_dialog);
      const authOpen = !permOpen && !dialogOpen && !!(w && w.pending_auth);
      const findOpen = !permOpen && !dialogOpen && !authOpen && !!(w && w.find && w.find.open);
      const palOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && paletteOpen;
      const mruSwitcherOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && mruOpen;
      const spOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && !mruSwitcherOpen && sitePermOpen;
      const engOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && !mruSwitcherOpen && !spOpen && engineBarOpen;
      const bmPopOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && !mruSwitcherOpen && !spOpen && !engOpen &&
        bookmarkPopoverOpen && !!w && !w.is_private && !w.is_app_window && Boolean(currentUrl);
      const dlAvailable = !!(w && !w.is_private && !w.is_app_window && Array.isArray(w.downloads) && w.downloads.length > 0);
      const dlOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && !mruSwitcherOpen && !spOpen && !engOpen && !bmPopOpen &&
        downloadFlyoutOpen && dlAvailable;
      const mediaAvailable = !!(w && !w.is_app_window && Array.isArray(w.tabs) && w.tabs.some((t) => Boolean(t && (t.audible || t.muted))));
      const medOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && !mruSwitcherOpen && !spOpen && !engOpen && !bmPopOpen && !dlOpen &&
        mediaHubOpen && mediaAvailable;
      const ovOpen = !permOpen && !dialogOpen && !authOpen && !findOpen && !palOpen && !mruSwitcherOpen && !spOpen && !engOpen && !bmPopOpen && !dlOpen && !medOpen &&
        overflowOpen;
      permBar.hidden = !permOpen;
      dialogBar.hidden = !dialogOpen;
      authBar.hidden = !authOpen;
      findBar.hidden = !findOpen;
      cmdBar.hidden = !palOpen;
      mruBar.hidden = !mruSwitcherOpen;
      sitePermBar.hidden = !spOpen;
      engineBar.hidden = !engOpen;
      bookmarkPopover.hidden = !bmPopOpen;
      downloadFlyout.hidden = !dlOpen;
      mediaHub.hidden = !medOpen;
      overflowBar.hidden = !ovOpen;
      omniboxForm.hidden = permOpen || dialogOpen || authOpen || findOpen || palOpen || mruSwitcherOpen || spOpen || engOpen || bmPopOpen || dlOpen || medOpen || ovOpen;
      mruBtn.setAttribute("aria-expanded", String(mruSwitcherOpen));
      secBadge.setAttribute("aria-expanded", String(spOpen));
      bookmarkStarBtn.setAttribute("aria-expanded", String(bmPopOpen));
      downloadFlyoutBtn.setAttribute("aria-expanded", String(dlOpen));
      mediaHubBtn.setAttribute("aria-expanded", String(medOpen));
      overflowBtn.setAttribute("aria-expanded", String(ovOpen));
    }

    function renderSuggestUi() {
      if (suggestItems.length === 0) {
        suggestIndex = -1;
        suggestPreviewBtn.hidden = true;
        suggestPreviewBtn.removeAttribute?.("data-selected");
        setChildren(suggestList, []);
        return;
      }
      if (suggestIndex >= suggestItems.length) suggestIndex = 0;
      const chosenIdx = suggestIndex >= 0 ? suggestIndex : 0;
      const chosen = suggestItems[chosenIdx];
      const isSelected = suggestIndex >= 0;
      suggestPreviewBtn.textContent = formatSuggestPreview(chosen, isSelected);
      if (isSelected) suggestPreviewBtn.setAttribute("data-selected", "true");
      else suggestPreviewBtn.removeAttribute?.("data-selected");
      suggestPreviewBtn.hidden = false;
      setChildren(suggestList, buildSuggestItemNodes(doc, suggestItems, suggestIndex));
    }

    function clearSuggestState() {
      if (suggestTimer && typeof win.clearTimeout === "function") {
        win.clearTimeout(suggestTimer);
        suggestTimer = 0;
      }
      suggestSeq += 1;
      suggestItems = [];
      renderSuggestUi();
    }

    async function fetchOmniboxSuggestions(/** @type {string} */ qText) {
      const seq = ++suggestSeq;
      const trimmed = String(qText || "").trim();
      if (!trimmed) {
        suggestItems = [];
        renderSuggestUi();
        return;
      }
      const res = await apiCall("GET", "/v1/frame-suggest?q=" + encodeURIComponent(trimmed)).catch(() => null);
      if (seq !== suggestSeq || omniboxBlurred || omniboxForm.hidden) return;
      if (res && res.ok && res.json && Array.isArray(res.json.suggestions)) {
        suggestItems = res.json.suggestions;
        suggestIndex = -1;
      } else {
        suggestItems = [];
      }
      renderSuggestUi();
    }

    function acceptSuggestionItem(/** @type {any} */ item) {
      if (!item) return;
      omniboxBlurred = true;
      clearSuggestState();
      if (typeof omniboxInput.blur === "function") omniboxInput.blur();
      if (item.kind === "Tab" && Number.isInteger(item.tab_id)) {
        void postAction({ action: "activate_tab", tab_id: item.tab_id });
      } else if (item.url) {
        void postAction({ action: "navigate", url: item.url });
      } else if (item.query) {
        void postAction({ action: "navigate", url: item.query });
      }
    }

    function renderSitePermBar() {
      const w = latestFrame && latestFrame.window;
      const sp = w && w.site_permissions;
      if (!sp || !sp.origin || !sp.persistable) {
        sitePermOriginEl.textContent = (w && w.is_private)
          ? "비공개 / 내부 페이지"
          : "내부 또는 로컬 페이지";
        setChildren(sitePermChips, buildSitePermChips(doc, sp));
        return;
      }
      sitePermOriginEl.textContent = String(sp.origin).replace(/^https?:\/\//, "");
      const chips = buildSitePermChips(doc, sp, {
        onSetPermission: (origin, permission, decision) => {
          void postAction({ action: "set_site_permission", origin, permission, decision });
        },
      });
      setChildren(sitePermChips, chips);
    }

    function renderEngineBar() {
      const w = latestFrame && latestFrame.window;
      const isPriv = !!(w && w.is_private);
      const engines = Array.isArray(latestFrame && latestFrame.search_engines)
        ? latestFrame.search_engines
        : [{ id: "duckduckgo", name: "DuckDuckGo" }, { id: "google", name: "Google" }, { id: "naver", name: "네이버" }];
      const activeId = (latestFrame && latestFrame.search_engine) || "duckduckgo";
      const chips = buildEngineChoiceChips(doc, engines, activeId, isPriv, {
        onSelectEngine: (engine_id) => {
          engineBarOpen = false;
          updateCenterVisibility();
          if (!isPriv) {
            void postAction({ action: "set_search_engine", engine_id });
          }
        },
      });
      setChildren(engineChipsWrap, chips);
    }

    function renderMruSwitcher() {
      const w = latestFrame && latestFrame.window;
      const selectedId = mruTabs[mruIndex]?.id;
      mruTabs = orderedMruTabs(w);
      if (mruTabs.length === 0) {
        mruIndex = 0;
        setChildren(mruList, buildMruItemNodes(doc, [], 0, null));
        return;
      }
      const selectedIndex = mruTabs.findIndex((tab) => tab.id === selectedId);
      if (selectedIndex >= 0) mruIndex = selectedIndex;
      if (mruIndex >= mruTabs.length) mruIndex = 0;
      if (mruIndex < 0) mruIndex = mruTabs.length - 1;
      const activeId = w && w.active_tab_id;
      const nodes = buildMruItemNodes(doc, mruTabs, mruIndex, activeId, {
        onSelect: (tab) => {
          closeMruSwitcher({ restoreFocus: false });
          void postAction({ action: "activate_tab", tab_id: tab.id });
        },
      });
      setChildren(mruList, nodes);
    }

    function openMruSwitcher(/** @type {{ trigger?: any }} */ opts = {}) {
      closeAllTopbarFlyouts();
      mruOpenedByTrigger = opts.trigger || null;
      mruOpen = true;
      const w = latestFrame && latestFrame.window;
      mruTabs = orderedMruTabs(w);
      const activeIndex = mruTabs.findIndex((tab) => tab.id === w?.active_tab_id);
      mruIndex = mruTabs.length > 0 ? (activeIndex + 1) % mruTabs.length : 0;
      renderMruSwitcher();
      updateCenterVisibility();
      mruBar.focus?.();
    }

    function closeMruSwitcher(/** @type {{ restoreFocus?: boolean }} */ opts = {}) {
      if (!mruOpen) return;
      const trigger = mruOpenedByTrigger;
      mruOpen = false;
      mruOpenedByTrigger = null;
      updateCenterVisibility();
      if (opts && opts.restoreFocus && trigger && typeof trigger.focus === "function") {
        trigger.focus();
      }
    }

    function renderPaletteResults() {
      const baseItems = buildCommandPaletteItems(latestFrame, latestAiState, cmdInput.value, { isPrivatePane });
      const w = latestFrame && latestFrame.window;
      const hasTabs = Boolean(w && Array.isArray(w.tabs) && w.tabs.length > 0);
      const useTabOrder = w?.tab_switch_order === "tab_order";
      const q = String(cmdInput.value || "").trim().toLowerCase();
      const mruCmd = {
        id: "cmd-mru-switcher",
        group: "명령",
        title: useTabOrder ? "탭 순서로 전환" : "최근 탭 전환 (MRU)",
        subtitle: useTabOrder ? "사이드바의 탭 순서 사용" : "최근 사용한 탭 순서로 전환",
        localAction: "open_mru_switcher",
      };
      const matchesMru = !q
        || mruCmd.title.toLowerCase().includes(q)
        || mruCmd.subtitle.toLowerCase().includes(q)
        || mruCmd.group.toLowerCase().includes(q);
      if (hasTabs && matchesMru && !baseItems.some((item) => item && item.id === mruCmd.id)) {
        const merged = baseItems.slice();
        const cmdIdx = merged.findIndex((item) => item && item.group === "명령");
        if (cmdIdx >= 0) merged.splice(cmdIdx, 0, mruCmd);
        else merged.push(mruCmd);
        paletteItems = merged.slice(0, 18);
      } else {
        paletteItems = baseItems;
      }
      if (paletteItems.length === 0) {
        paletteIndex = 0;
        cmdPreview.textContent = "일치 항목 없음";
        cmdPreview.disabled = true;
        cmdCounter.textContent = "0/0";
        cmdLive.textContent = "명령 팔레트 일치 항목 없음";
        setChildren(cmdList, []);
        return;
      }
      if (paletteIndex >= paletteItems.length) paletteIndex = 0;
      if (paletteIndex < 0) paletteIndex = paletteItems.length - 1;
      const chosen = paletteItems[paletteIndex];
      cmdPreview.textContent = chosen.group + " · " + chosen.title;
      cmdPreview.disabled = false;
      cmdCounter.textContent = String(paletteIndex + 1) + "/" + String(paletteItems.length);
      cmdLive.textContent = `${paletteIndex + 1}/${paletteItems.length} ${chosen.group}: ${chosen.title}`;
      setChildren(cmdList, buildPaletteItemNodes(doc, paletteItems, paletteIndex));
    }

    async function runPaletteItem(/** @type {any} */ item) {
      if (!item) return;
      const trigger = paletteOpenedByTrigger;
      paletteOpen = false;
      paletteOpenedByTrigger = null;
      paletteOpenedFromHost = false;
      updateCenterVisibility();
      if (item.localAction === "open_mru_switcher") {
        openMruSwitcher({ trigger });
        return;
      }
      const checkReply = (res) => Boolean(res && res.ok !== false && (!res.json || res.json.ok !== false));
      let failedMsg = "";
      if (item.commandPayload) {
        const res = await apiCall("POST", "/v1/command", item.commandPayload).catch(() => null);
        if (!checkReply(res)) failedMsg = String((res && res.json && res.json.error) || "명령을 전달하지 못했습니다.");
      }
      if (!failedMsg && item.apiPath) {
        const res = await apiCall("POST", item.apiPath, item.apiPayload).catch(() => null);
        if (!checkReply(res)) failedMsg = String((res && res.json && res.json.error) || "요청을 실행하지 못했습니다.");
      }
      if (!failedMsg && item.payload) {
        const res = await postAction(item.payload).catch(() => null);
        if (!checkReply(res)) failedMsg = String((res && res.json && res.json.error) || "창 동작을 실행하지 못했습니다.");
      }
      if (failedMsg) {
        cmdLive.textContent = failedMsg;
      }
    }

    function openPalette(/** @type {{ trigger?: any, fromHost?: boolean }} */ opts = {}) {
      closeAllTopbarFlyouts();
      paletteOpenedByTrigger = opts.trigger || null;
      paletteOpenedFromHost = Boolean(opts.fromHost);
      paletteOpen = true;
      paletteIndex = 0;
      cmdInput.value = "";
      renderPaletteResults();
      updateCenterVisibility();
      cmdInput.focus();
      void loadSettingsCatalog().then(() => {
        if (paletteOpen) renderPaletteResults();
      }).catch(() => {});
      const isPrivate = Boolean(isPrivatePane || (latestFrame && latestFrame.window && latestFrame.window.is_private === true));
      if (!isPrivate) {
        void apiCall("GET", "/v1/state?since=0").then((res) => {
          if (res && res.ok && res.json && res.json.ai) {
            latestAiState = res.json;
            if (paletteOpen) renderPaletteResults();
          }
        }).catch(() => {});
      }
    }

    function closePalette(/** @type {{ restoreFocus?: boolean }} */ opts = {}) {
      if (!paletteOpen) return;
      const trigger = paletteOpenedByTrigger;
      const fromHost = paletteOpenedFromHost;
      paletteOpen = false;
      paletteOpenedByTrigger = null;
      paletteOpenedFromHost = false;
      updateCenterVisibility();
      if (opts && opts.restoreFocus) {
        if (trigger && typeof trigger.focus === "function") {
          trigger.focus();
        } else if (fromHost) {
          void postAction({ action: "focus_content" });
        }
      }
    }

    sidebarOpenBtn.addEventListener("click", () => { void postAction({ action: "set_sidebar_collapsed", collapsed: false }); });
    backBtn.addEventListener("click", () => { void postAction({ action: "back" }); });
    fwdBtn.addEventListener("click", () => { void postAction({ action: "forward" }); });
    reloadBtn.addEventListener("click", () => { void postAction({ action: "reload" }); });
    splitBtn.addEventListener("click", () => { void postAction({ action: "toggle_split" }); });
    splitRatioBtn.addEventListener("click", () => {
      const cur = (latestFrame && latestFrame.window && latestFrame.window.split_ratio) || 50;
      const next = cur === 50 ? 65 : cur === 65 ? 35 : 50;
      void postAction({ action: "set_pane_widths", split_ratio: next });
    });
    swapSplitBtn.addEventListener("click", () => { void postAction({ action: "swap_split" }); });
    closeSplitBtn.addEventListener("click", () => { void postAction({ action: "close_split" }); });
    zoomResetBtn.addEventListener("click", () => { void postAction({ action: "zoom_reset" }); });
    downloadPauseBtn.addEventListener("click", () => {
      const dls = (latestFrame && latestFrame.window && latestFrame.window.downloads) || [];
      const latest = dls[dls.length - 1];
      if (latest) void postAction({ action: "download_control", id: latest.id, op: "pause" });
    });
    downloadResumeBtn.addEventListener("click", () => {
      const dls = (latestFrame && latestFrame.window && latestFrame.window.downloads) || [];
      const latest = dls[dls.length - 1];
      if (latest) void postAction({ action: "download_control", id: latest.id, op: "resume" });
    });
    downloadCancelBtn.addEventListener("click", () => {
      const dls = (latestFrame && latestFrame.window && latestFrame.window.downloads) || [];
      const latest = dls[dls.length - 1];
      if (latest) void postAction({ action: "download_control", id: latest.id, op: "cancel" });
    });
    let durableHandoffInFlight = false;
    async function triggerDurableDownloadHandoff(/** @type {unknown} */ rawUrl) {
      const w = latestFrame && latestFrame.window;
      if (durableHandoffInFlight || isPrivatePane || !w || w.is_private || w.is_app_window
          || !Number.isSafeInteger(w.window_id) || w.window_id <= 0 || winId !== w.window_id) return;
      const safeUrl = sanitizeHttpDownloadUrl(rawUrl);
      if (!safeUrl || safeUrl.length > 2048) return;
      const chromeApi = win.chrome || (typeof chrome !== "undefined" ? chrome : null);
      const storageSession = chromeApi?.storage?.session;
      if (typeof storageSession?.set !== "function" || typeof chromeApi?.runtime?.getURL !== "function") return;

      durableHandoffInFlight = true;
      try {
        // The frame bridge acknowledges scheduling, and CEF frame IDs are separate
        // from Chromium tab IDs. Correlate the navigation in the owning frame.
        const token = win.crypto.randomUUID();
        const page = `${DURABLE_HANDOFF_PAGE}&download-handoff=${token}`;
        const destination = chromeApi.runtime.getURL(page);
        const opened = await postAction({ action: "open_naru_page", page });
        if (!opened?.ok || opened.json?.ok !== true) return;

        for (let attempt = 0; attempt < 20; attempt++) {
          if (attempt > 0) await new Promise((resolve) => win.setTimeout(resolve, 50));
          const snapshot = await apiCall("GET", "/v1/frame?pane=sidebar");
          const current = snapshot?.json?.window;
          if (!snapshot?.ok || !current || current.window_id !== winId || current.is_private
              || current.is_app_window || !Array.isArray(current.tabs)) return;
          const destinations = current.tabs.filter((/** @type {any} */ tab) => tab.url === destination);
          const [target] = destinations;
          if (destinations.length !== 1 || target.id !== current.active_tab_id
              || !Number.isSafeInteger(target.id) || target.id <= 0 || target.sleeping) continue;

          await storageSession.set({
            [DURABLE_HANDOFF_KEY_PREFIX + token]: { url: safeUrl, targetTabId: target.id, windowId: winId },
          });
          downloadFlyoutOpen = false;
          updateCenterVisibility();
          return;
        }
      } catch { /* A failed or unconfirmed navigation leaves no draft. */ }
      finally {
        durableHandoffInFlight = false;
      }
    }

    downloadFolderBtn.addEventListener("click", () => {
      const dls = (latestFrame && latestFrame.window && latestFrame.window.downloads) || [];
      const latest = dls[dls.length - 1];
      if (latest) void postAction({ action: "download_control", id: latest.id, op: "open_folder" });
    });
    downloadDurableBtn.addEventListener("click", () => {
      const dls = (latestFrame && latestFrame.window && latestFrame.window.downloads) || [];
      const latest = dls[dls.length - 1];
      if (latest) void triggerDurableDownloadHandoff(latest.url);
    });
    downloadDismiss.addEventListener("click", () => { void postAction({ action: "dismiss_downloads" }); });
    vaultBtn.addEventListener("click", () => { void postAction({ action: "open_naru_page", page: "vault.html" }); });
    vaultSuggestSaveBtn.addEventListener("click", () => { void postAction({ action: "suggest_login_save" }); });
    vaultSaveOpenBtn.addEventListener("click", () => { void postAction({ action: "open_vault_save_prompt" }); });
    vaultSaveDismissBtn.addEventListener("click", () => { void postAction({ action: "dismiss_login_prompt" }); });
    askBtn.addEventListener("click", () => { void postAction({ action: "toggle_sidepanel" }); });
    minBtn.addEventListener("click", () => { void postAction({ action: "minimize" }); });
    maxBtn.addEventListener("click", () => { void postAction({ action: "maximize_toggle" }); });
    closeBtn.addEventListener("click", () => { void postAction({ action: "close_window" }); });
    secBadge.addEventListener("click", () => {
      const next = !sitePermOpen;
      closeAllTopbarFlyouts();
      sitePermOpen = next;
      if (sitePermOpen) renderSitePermBar();
      updateCenterVisibility();
    });
    sitePermCloseBtn.addEventListener("click", () => {
      sitePermOpen = false;
      updateCenterVisibility();
      secBadge.focus?.();
    });
    engineBtn.addEventListener("click", () => {
      const next = !engineBarOpen;
      closeAllTopbarFlyouts();
      engineBarOpen = next;
      if (engineBarOpen) renderEngineBar();
      updateCenterVisibility();
    });
    engineBarCloseBtn.addEventListener("click", () => {
      engineBarOpen = false;
      updateCenterVisibility();
      engineBtn.focus?.();
    });
    suggestPreviewBtn.addEventListener("mousedown", (/** @type {any} */ ev) => {
      if (ev && typeof ev.preventDefault === "function") ev.preventDefault();
    });
    suggestPreviewBtn.addEventListener("click", () => {
      const idx = suggestIndex >= 0 ? suggestIndex : 0;
      acceptSuggestionItem(suggestItems[idx]);
    });
    permAllowAlwaysBtn.addEventListener("click", () => {
      const perm = latestFrame && latestFrame.window && latestFrame.window.pending_permission;
      if (perm) void postAction({ action: "resolve_permission", prompt_id: perm.id, allow: true, persist: true });
    });
    permAllowOnceBtn.addEventListener("click", () => {
      const perm = latestFrame && latestFrame.window && latestFrame.window.pending_permission;
      if (perm) void postAction({ action: "resolve_permission", prompt_id: perm.id, allow: true, persist: false });
    });
    permDenyBtn.addEventListener("click", () => {
      const perm = latestFrame && latestFrame.window && latestFrame.window.pending_permission;
      if (perm) void postAction({ action: "resolve_permission", prompt_id: perm.id, allow: false, persist: Boolean(perm.can_persist) });
    });
    let imeComposing = false;
    const bindImeInput = (/** @type {any} */ input) => {
      if (!input || typeof input.addEventListener !== "function") return;
      input.addEventListener("compositionstart", () => { imeComposing = true; });
      input.addEventListener("compositionend", () => { imeComposing = false; });
    };
    const isImeEvent = (/** @type {any} */ ev) => isImeKeyEvent(ev, imeComposing);
    bindImeInput(dialogPromptInput);
    bindImeInput(authUserInput);
    bindImeInput(authPassInput);
    bindImeInput(cmdInput);
    bindImeInput(findInput);
    bindImeInput(omniboxInput);

    const submitDialog = (/** @type {boolean} */ accept) => {
      const dlg = latestFrame && latestFrame.window && latestFrame.window.pending_dialog;
      if (!dlg) return;
      const acceptResolved = dlg.dialog_type === "alert" ? true : accept;
      void postAction({
        action: "resolve_dialog",
        dialog_id: dlg.id,
        accept: acceptResolved,
        prompt_text: dlg.dialog_type === "prompt" ? dialogPromptInput.value : undefined,
      });
    };
    dialogOkBtn.addEventListener("click", () => submitDialog(true));
    dialogCancelBtn.addEventListener("click", () => submitDialog(false));
    dialogPromptInput.addEventListener("keydown", (/** @type {any} */ ev) => {
      if (isImeEvent(ev)) return;
      if (ev.key === "Enter") {
        ev.preventDefault();
        submitDialog(true);
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        submitDialog(false);
      }
    });
    const submitAuth = (/** @type {boolean} */ submit) => {
      const auth = latestFrame && latestFrame.window && latestFrame.window.pending_auth;
      if (!auth) return;
      const username = submit ? String(authUserInput.value || "") : "";
      const password = submit ? String(authPassInput.value || "") : "";
      authUserInput.value = "";
      authPassInput.value = "";
      void postAction({
        action: "resolve_auth",
        auth_id: auth.id,
        submit,
        username,
        password,
      });
    };
    authSubmitBtn.addEventListener("click", () => submitAuth(true));
    authCancelBtn.addEventListener("click", () => submitAuth(false));
    const onAuthKey = (/** @type {any} */ ev) => {
      if (isImeEvent(ev)) return;
      if (ev.key === "Enter") {
        ev.preventDefault();
        submitAuth(true);
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        submitAuth(false);
      }
    };
    authUserInput.addEventListener("keydown", onAuthKey);
    authPassInput.addEventListener("keydown", onAuthKey);
    adblockBadge.addEventListener("click", () => {
      void postAction({ action: "open_naru_page", page: "settings.html#permissions" });
    });
    let readerBusy = false;
    readerBtn.addEventListener("click", async () => {
      if (readerBusy) return;
      readerBusy = true;
      try {
        const active = Boolean(latestFrame && latestFrame.window && latestFrame.window.readerActive);
        await apiCall("POST", "/v1/reader-mode", { action: active ? "exit" : "enter" }).catch(() => null);
      } finally {
        readerBusy = false;
      }
    });
    devtoolsBtn.addEventListener("click", () => {
      void postAction({ action: "toggle_devtools" });
    });
    profileBtn.addEventListener("click", () => {
      void postAction({ action: "open_naru_page", page: "profiles.html" });
    });
    if (typeof win.addEventListener === "function") {
      win.addEventListener("wheel", (/** @type {any} */ ev) => {
        if (!ev || typeof ev.deltaY !== "number") return;
        const now = Date.now();
        if (ev.ctrlKey) {
          if (typeof ev.preventDefault === "function") ev.preventDefault();
          if (now - lastZoomWheelMs < 180) return;
          lastZoomWheelMs = now;
          if (ev.deltaY < 0) void postAction({ action: "zoom_in" });
          else if (ev.deltaY > 0) void postAction({ action: "zoom_out" });
          return;
        }
        const dx = typeof ev.deltaX === "number" ? ev.deltaX : 0;
        if (Math.abs(dx) >= 48 && Math.abs(dx) > Math.abs(ev.deltaY) * 2) {
          if (now - lastSwipeWheelMs < 450) return;
          lastSwipeWheelMs = now;
          if (dx < 0) void postAction({ action: "back" });
          else void postAction({ action: "forward" });
        }
      }, { passive: false });
    }
    kbdBtn.addEventListener("click", () => openPalette({ trigger: kbdBtn }));
    cmdCloseBtn.addEventListener("click", () => closePalette({ restoreFocus: true }));
    cmdPreview.addEventListener("click", () => runPaletteItem(paletteItems[paletteIndex]));

    function findActiveBookmark(w) {
      if (!w || w.is_private) return null;
      const list = Array.isArray(w.bookmarks) ? w.bookmarks : [];
      return list.find((bm) => bm && bm.url === currentUrl) || null;
    }

    function syncBookmarkPopoverUi() {
      const w = latestFrame && latestFrame.window;
      const existing = findActiveBookmark(w);
      updateCenterVisibility();
      bmPopRemoveBtn.hidden = !existing;
    }

    function closeAllTopbarFlyouts() {
      bookmarkPopoverOpen = false;
      downloadFlyoutOpen = false;
      mediaHubOpen = false;
      overflowOpen = false;
      mruOpen = false;
      sitePermOpen = false;
      engineBarOpen = false;
      updateCenterVisibility();
    }

    bookmarkStarBtn.addEventListener("click", () => {
      const w = latestFrame && latestFrame.window;
      if (!w || w.is_private || w.is_app_window || !currentUrl) return;
      const next = !bookmarkPopoverOpen;
      closeAllTopbarFlyouts();
      bookmarkPopoverOpen = next;
      if (bookmarkPopoverOpen) {
        const existing = findActiveBookmark(w);
        bmPopTitle.value = existing ? String(existing.label || existing.title || "") : (currentTitle || currentUrl).slice(0, 40);
        syncBookmarkPopoverUi();
        bmPopTitle.focus?.();
      } else {
        syncBookmarkPopoverUi();
      }
    });
    bmPopCloseBtn.addEventListener("click", () => {
      bookmarkPopoverOpen = false;
      syncBookmarkPopoverUi();
      bookmarkStarBtn.focus?.();
    });
    bmPopTitle.addEventListener?.("compositionstart", () => { bmTitleComposing = true; });
    bmPopTitle.addEventListener?.("compositionend", () => { bmTitleComposing = false; });
    const submitBookmarkSave = () => {
      const w = latestFrame && latestFrame.window;
      if (!w || w.is_private || w.is_app_window || !currentUrl) return;
      const label = String(bmPopTitle.value || currentTitle || currentUrl).trim().slice(0, 40) || "북마크";
      bookmarkPopoverOpen = false;
      syncBookmarkPopoverUi();
      void postAction({ action: "add_bookmark", label, url: currentUrl });
    };
    bmPopSaveBtn.addEventListener("click", submitBookmarkSave);
    bmPopTitle.addEventListener?.("keydown", (/** @type {any} */ ev) => {
      if (!ev) return;
      if (isImeKeyEvent(ev, bmTitleComposing)) return;
      if (ev.key === "Enter") {
        ev.preventDefault?.();
        submitBookmarkSave();
      } else if (ev.key === "Escape") {
        ev.preventDefault?.();
        bookmarkPopoverOpen = false;
        syncBookmarkPopoverUi();
        bookmarkStarBtn.focus?.();
      }
    });
    bmPopRemoveBtn.addEventListener("click", () => {
      const existing = findActiveBookmark(latestFrame && latestFrame.window);
      bookmarkPopoverOpen = false;
      syncBookmarkPopoverUi();
      if (existing && existing.id) {
        void postAction({ action: "remove_bookmark", id: existing.id });
      }
    });
    downloadFlyoutBtn.addEventListener("click", () => {
      const w = latestFrame && latestFrame.window;
      if (!w || w.is_private) return;
      const next = !downloadFlyoutOpen;
      closeAllTopbarFlyouts();
      downloadFlyoutOpen = next;
      updateCenterVisibility();
    });
    downloadFlyoutCloseBtn.addEventListener("click", () => {
      downloadFlyoutOpen = false;
      updateCenterVisibility();
      downloadFlyoutBtn.focus?.();
    });
    downloadFlyoutDismissAll.addEventListener("click", () => {
      downloadFlyoutOpen = false;
      updateCenterVisibility();
      void postAction({ action: "dismiss_downloads" });
    });
    mediaHubBtn.addEventListener("click", () => {
      const next = !mediaHubOpen;
      closeAllTopbarFlyouts();
      mediaHubOpen = next;
      updateCenterVisibility();
    });
    mediaHubCloseBtn.addEventListener("click", () => {
      mediaHubOpen = false;
      updateCenterVisibility();
      mediaHubBtn.focus?.();
    });
    mruBtn.addEventListener("click", () => {
      const next = !mruOpen;
      if (next) openMruSwitcher({ trigger: mruBtn });
      else closeMruSwitcher({ restoreFocus: true });
    });
    mruCloseBtn.addEventListener("click", () => {
      closeMruSwitcher({ restoreFocus: true });
    });
    mruBar.addEventListener("keydown", (/** @type {any} */ ev) => {
      if (!ev || isImeEvent(ev)) return;
      if (ev.key === "ArrowDown") {
        ev.preventDefault?.();
        if (mruTabs.length > 0) {
          mruIndex = (mruIndex + 1) % mruTabs.length;
          renderMruSwitcher();
        }
      } else if (ev.key === "ArrowUp") {
        ev.preventDefault?.();
        if (mruTabs.length > 0) {
          mruIndex = (mruIndex - 1 + mruTabs.length) % mruTabs.length;
          renderMruSwitcher();
        }
      } else if (ev.key === "Enter") {
        ev.preventDefault?.();
        const chosen = mruTabs[mruIndex];
        if (chosen && Number.isInteger(chosen.id)) {
          closeMruSwitcher({ restoreFocus: false });
          void postAction({ action: "activate_tab", tab_id: chosen.id });
        }
      } else if (ev.key === "Escape") {
        ev.preventDefault?.();
        closeMruSwitcher({ restoreFocus: true });
      }
    });
    overflowBtn.addEventListener("click", () => {
      const next = !overflowOpen;
      closeAllTopbarFlyouts();
      overflowOpen = next;
      updateCenterVisibility();
    });
    overflowCloseBtn.addEventListener("click", () => {
      overflowOpen = false;
      updateCenterVisibility();
      overflowBtn.focus?.();
    });
    doc.addEventListener?.("keydown", (/** @type {any} */ ev) => {
      if (!ev || isImeKeyEvent(ev, false)) return;
      if (ev.key === "Escape" && !paletteOpen) {
        if (mruOpen) {
          ev.preventDefault?.();
          closeMruSwitcher({ restoreFocus: true });
          return;
        }
        const returnTrigger = overflowOpen
          ? overflowBtn
          : bookmarkPopoverOpen
            ? bookmarkStarBtn
            : downloadFlyoutOpen
              ? downloadFlyoutBtn
              : mediaHubOpen
                ? mediaHubBtn
                : sitePermOpen
                  ? secBadge
                  : engineBarOpen
                    ? engineBtn
                    : null;
        if (returnTrigger) {
          ev.preventDefault?.();
          closeAllTopbarFlyouts();
          returnTrigger.focus?.();
          return;
        }
      }
      if (ev.ctrlKey && ev.shiftKey && !ev.altKey && String(ev.key || "").toLowerCase() === "b") {
        const w = latestFrame && latestFrame.window;
        if (!w || w.is_private || w.is_app_window) return;
        ev.preventDefault?.();
        void postAction({ action: "set_bookmarks_bar_visible", visible: !w.bookmarks_bar_visible });
      }
    });

    cmdInput.addEventListener("input", () => {
      paletteIndex = 0;
      renderPaletteResults();
    });
    cmdInput.addEventListener("keydown", (/** @type {any} */ event) => {
      if (isImeEvent(event)) return;
      if (event.key === "ArrowDown") {
        event.preventDefault();
        if (paletteItems.length > 0) {
          paletteIndex = (paletteIndex + 1) % paletteItems.length;
          renderPaletteResults();
        }
      } else if (event.key === "ArrowUp") {
        event.preventDefault();
        if (paletteItems.length > 0) {
          paletteIndex = (paletteIndex - 1 + paletteItems.length) % paletteItems.length;
          renderPaletteResults();
        }
      } else if (event.key === "Enter") {
        event.preventDefault();
        return runPaletteItem(paletteItems[paletteIndex]);
      } else if (event.key === "Escape") {
        event.preventDefault();
        closePalette({ restoreFocus: true });
      }
    });

    findInput.addEventListener("compositionend", () => {
      imeComposing = false;
      void postAction({ action: "find", query: findInput.value, forward: true, match_case: false, find_next: false });
    });
    findInput.addEventListener("input", (/** @type {any} */ event) => {
      if (imeComposing || (event && event.isComposing === true)) return;
      void postAction({ action: "find", query: findInput.value, forward: true, match_case: false, find_next: false });
    });
    findInput.addEventListener("keydown", (/** @type {any} */ event) => {
      if (isImeEvent(event)) return;
      if (event.key === "Enter") {
        event.preventDefault();
        void postAction({ action: "find", query: findInput.value, forward: !event.shiftKey, match_case: false, find_next: true });
      } else if (event.key === "Escape") {
        event.preventDefault();
        void postAction({ action: "stop_find" });
      }
    });
    findNextBtn.addEventListener("click", () => {
      void postAction({ action: "find", query: findInput.value, forward: true, match_case: false, find_next: true });
    });
    findPrevBtn.addEventListener("click", () => {
      void postAction({ action: "find", query: findInput.value, forward: false, match_case: false, find_next: true });
    });
    findCloseBtn.addEventListener("click", () => {
      void postAction({ action: "stop_find" });
    });

    spacerLeft.addEventListener("dblclick", () => { void postAction({ action: "maximize_toggle" }); });
    spacerRight.addEventListener("dblclick", () => { void postAction({ action: "maximize_toggle" }); });

    omniboxInput.addEventListener("focus", () => {
      omniboxBlurred = false;
      if (currentUrl && !currentUrl.startsWith("chrome-extension://") && currentUrl !== "about:blank") {
        omniboxInput.value = currentUrl;
      } else {
        omniboxInput.value = "";
      }
      updateBangBadge(omniboxInput.value);
      if (typeof omniboxInput.select === "function") omniboxInput.select();
    });
    omniboxInput.addEventListener("blur", () => {
      omniboxBlurred = true;
      clearSuggestState();
      updateBangBadge("");
      omniboxInput.value = displayAddress(currentUrl, currentTitle);
    });
    omniboxInput.addEventListener("input", () => {
      omniboxBlurred = false;
      const q = omniboxInput.value;
      updateBangBadge(q);
      if (suggestTimer && typeof win.clearTimeout === "function") {
        win.clearTimeout(suggestTimer);
      }
      if (!q.trim()) {
        clearSuggestState();
        return;
      }
      if (typeof win.clearTimeout === "function" && typeof win.setTimeout === "function") {
        suggestTimer = win.setTimeout(() => { void fetchOmniboxSuggestions(omniboxInput.value); }, 90);
      } else {
        return fetchOmniboxSuggestions(q);
      }
    });
    omniboxInput.addEventListener("keydown", (/** @type {any} */ event) => {
      if (isImeEvent(event)) return;
      if (event.key === "Escape") {
        omniboxBlurred = true;
        clearSuggestState();
        updateBangBadge("");
        omniboxInput.value = displayAddress(currentUrl, currentTitle);
        if (typeof omniboxInput.blur === "function") omniboxInput.blur();
      } else if (event.key === "ArrowDown" && suggestItems.length > 0) {
        event.preventDefault();
        suggestIndex = (suggestIndex + 1) % suggestItems.length;
        renderSuggestUi();
      } else if (event.key === "ArrowUp" && suggestItems.length > 0) {
        event.preventDefault();
        suggestIndex = suggestIndex <= 0 ? suggestItems.length - 1 : suggestIndex - 1;
        renderSuggestUi();
      }
    });
    omniboxForm.addEventListener("submit", (event) => {
      event.preventDefault();
      if (isImeEvent(event)) return;
      if (suggestIndex >= 0 && suggestItems[suggestIndex]) {
        acceptSuggestionItem(suggestItems[suggestIndex]);
        return;
      }
      const raw = omniboxInput.value.trim();
      if (!raw) return;
      omniboxBlurred = true;
      clearSuggestState();
      updateBangBadge("");
      if (typeof omniboxInput.blur === "function") omniboxInput.blur();
      void postAction({ action: "navigate", url: raw });
    });

    function syncDragRegions() {
      const regions = [];
      let measurable = false;
      for (const spacer of [spacerLeft, spacerRight]) {
        if (typeof spacer.getBoundingClientRect !== "function") continue;
        measurable = true;
        const rect = spacer.getBoundingClientRect();
        if (rect.width > 4 && rect.height > 4) {
          regions.push({
            x: Math.round(rect.left),
            y: Math.round(rect.top),
            width: Math.round(rect.width),
            height: Math.round(rect.height),
          });
        }
      }
      if (!measurable) return;
      const sig = JSON.stringify(regions);
      if (sig !== lastDragSig) {
        lastDragSig = sig;
        void postAction({ action: "set_drag_regions", regions });
      }
    }

    function scheduleResizeDragSync() {
      if (typeof win.setTimeout !== "function") {
        syncDragRegions();
        return;
      }
      if (resizeDragTimer !== null && typeof win.clearTimeout === "function") {
        win.clearTimeout(resizeDragTimer);
      }
      resizeDragTimer = win.setTimeout(() => {
        resizeDragTimer = null;
        syncDragRegions();
      }, 80);
    }

    function clearResizeDragTimer() {
      if (resizeDragTimer !== null && typeof win.clearTimeout === "function") {
        win.clearTimeout(resizeDragTimer);
        resizeDragTimer = null;
      }
    }

    win.addEventListener("resize", scheduleResizeDragSync);
    if (typeof win.addEventListener === "function") {
      win.addEventListener("pagehide", clearResizeDragTimer);
      win.addEventListener("beforeunload", clearResizeDragTimer);
    }
    win.setTimeout(syncDragRegions, 120);

    /** @param {any} data */
    function render(data) {
      latestFrame = data;
      const w = data && data.window;
      if (!w) return;
      const isPrivate = w.is_private === true;
      bar.className = "frame-topbar" + (isPrivate ? " is-private" : "");
      sidebarOpenBtn.hidden = !w.sidebar_collapsed;
      const useTabOrder = w.tab_switch_order === "tab_order";
      const switcherLabel = useTabOrder ? "탭 순서로 전환" : "최근 탭 전환 (MRU)";
      mruBtn.textContent = mruTag.textContent = useTabOrder ? "탭 전환" : "최근 탭";
      mruBtn.title = switcherLabel;
      mruBar.setAttribute("aria-label", switcherLabel);
      mruList.setAttribute("aria-label", useTabOrder ? "탭 순서 목록" : "최근 사용한 탭 목록");
      mruCloseBtn.setAttribute("aria-label", switcherLabel + " 닫기");

      const active = Array.isArray(w.tabs)
        ? w.tabs.find((t) => t.id === w.active_tab_id) || w.tabs[0]
        : null;
      backBtn.disabled = !(active && active.can_go_back);
      fwdBtn.disabled = !(active && active.can_go_forward);
      currentUrl = (active && active.url) || "";
      currentTitle = (active && active.title) || "";

      loadBar.className = "frame-load-bar" + (active && active.loading ? " is-loading" : "");

      const sec = securityKind(currentUrl);
      const secStateLabel = sec === "https"
        ? "안전한 연결 (HTTPS)"
        : sec === "http"
          ? "안전하지 않은 연결 (HTTP)"
          : sec === "naru"
            ? "나루 내부 페이지"
            : "로컬 또는 빈 페이지";
      secBadge.className = "frame-sec-badge frame-sec-badge--" + sec;
      secBadge.setAttribute("aria-label", "사이트 권한 설정 · " + secStateLabel);
      secBadge.setAttribute("title", "사이트 권한 설정 · " + secStateLabel);
      setChildren(secBadge, [icon(doc, sec === "http" ? "warn" : "lock", 13)]);

      if (doc.activeElement !== omniboxInput) {
        omniboxInput.value = displayAddress(currentUrl, currentTitle);
        updateBangBadge("");
      } else {
        updateBangBadge(omniboxInput.value);
      }

      const splitActive = Number.isInteger(w.split_tab_id);
      splitBtn.setAttribute("aria-pressed", splitActive ? "true" : "false");
      splitControls.hidden = !splitActive;
      const ratio = Number.isInteger(w.split_ratio) ? w.split_ratio : 50;
      splitRatioBtn.textContent = String(ratio) + ":" + String(100 - ratio);

      // Search engine indicator button
      const enginesList = Array.isArray(data && data.search_engines) ? data.search_engines : [];
      const activeEng = (data && data.search_engine) || "duckduckgo";
      const engInfo = enginesList.find((/** @type {any} */ e) => e.id === activeEng);
      engineBtn.textContent = (engInfo && engInfo.name) || activeEng;

      const reportedZoom = active?.zoom_percent;
      const zoomPct = Number.isFinite(reportedZoom) && reportedZoom > 0 ? Math.round(reportedZoom) : null;
      zoomWrap.hidden = zoomPct === null || zoomPct === 100;
      zoomResetBtn.textContent = zoomPct === null ? "" : `${zoomPct}%`;

      // Download toast (never in private window)
      const downloads = !isPrivate && Array.isArray(w.downloads) ? w.downloads : [];
      if (downloads.length > 0) {
        const latestDl = downloads[downloads.length - 1];
        const dlInfo = describeDownloadToast(latestDl, isPrivate);
        downloadToast.className = "frame-download-toast" + ((dlInfo.isRunning || dlInfo.isPaused) ? " is-active" : "");
        downloadName.textContent = dlInfo.label;
        downloadPauseBtn.hidden = !dlInfo.isRunning;
        downloadResumeBtn.hidden = !dlInfo.isPaused;
        downloadCancelBtn.hidden = !(dlInfo.isRunning || dlInfo.isPaused);
        downloadFolderBtn.hidden = !(dlInfo.isComplete && latestDl.can_open_folder === true);
        downloadDurableBtn.hidden = !dlInfo.durableUrl;
        downloadToast.hidden = false;
      } else {
        downloadToast.hidden = true;
      }

      // Permission & Dialog banners sync: compute visibility BEFORE consuming new request IDs
      // so lower-priority queued banners still receive initial focus when their bar becomes visible.
      const perm = w.pending_permission;
      if (perm) {
        const labelStr = Array.isArray(perm.labels) ? perm.labels.join(", ") : "권한";
        const msg = String(perm.display_origin || perm.origin || "사이트") + " · " + labelStr + " 권한 요청";
        permSummary.textContent = msg;
        permSummary.setAttribute("title", msg);
        permAllowAlwaysBtn.hidden = !perm.can_persist;
      } else {
        lastPermId = null;
      }
      const dlg = w.pending_dialog;
      if (dlg) {
        const originLabel = String(dlg.display_origin || dlg.origin || "사이트");
        dialogOriginBadge.textContent = originLabel;
        dialogKindBadge.textContent = dlg.dialog_type === "prompt"
          ? "입력"
          : dlg.dialog_type === "confirm"
            ? "확인"
            : dlg.dialog_type === "beforeunload"
              ? "페이지 나가기"
              : "알림";
        const msgText = String(dlg.message || originLabel || "대화상자");
        dialogMsg.textContent = msgText;
        dialogMsg.setAttribute("title", originLabel + "\n" + msgText);
        dialogPromptInput.hidden = dlg.dialog_type !== "prompt";
        dialogCancelBtn.hidden = dlg.dialog_type === "alert";
      } else {
        lastDialogId = null;
      }
      const authReq = w.pending_auth;
      if (authReq) {
        const originLabel = String(authReq.display_origin || authReq.origin || authReq.host || "서버");
        authOriginBadge.textContent = originLabel;
        authRealmText.textContent = authReq.realm ? String(authReq.realm) : "인증 필요";
      } else if (lastAuthId !== null) {
        lastAuthId = null;
        authUserInput.value = "";
        authPassInput.value = "";
      }
      if (sitePermOpen) renderSitePermBar();
      if (engineBarOpen) renderEngineBar();

      // App window & Private badge hide Ask Naru / Vault / Chrome-pane chrome cleanly
      const isAppWindow = Boolean(w.is_app_window);
      bar.setAttribute("data-app-window", isAppWindow ? "1" : "0");
      sidebarOpenBtn.hidden = isAppWindow || !w.sidebar_collapsed;
      splitBtn.hidden = isAppWindow;
      privateBadge.hidden = !isPrivate;
      vaultBtn.hidden = isPrivate || isAppWindow;
      const canSuggestSave = !isPrivate && !isAppWindow && /^https?:\/\//i.test(String(currentUrl || ""));
      vaultSuggestSaveBtn.hidden = !canSuggestSave;
      const saveHint = !isPrivate && !isAppWindow ? w.login_save_hint : null;
      if (saveHint && typeof saveHint.origin === "string" && saveHint.origin) {
        const modeText = saveHint.mode === "replace" ? "비밀번호 업데이트 제안" : "새 로그인 저장 제안";
        const userPart = saveHint.username_label ? ` (${String(saveHint.username_label)})` : "";
        vaultSaveBarText.textContent = `${String(saveHint.origin)}${userPart} · ${modeText}`;
        vaultSaveBar.hidden = false;
      } else {
        vaultSaveBarText.textContent = "";
        vaultSaveBar.hidden = true;
      }
      askBtn.hidden = isPrivate || isAppWindow;
      profileBtn.hidden = isAppWindow;
      adblockBadge.hidden = isAppWindow;
      const readerActive = Boolean(w.readerActive);
      const readerEligible = Boolean(w.readerEligible);
      readerBtn.hidden = isAppWindow;
      readerBtn.disabled = !readerEligible && !readerActive;
      readerBtn.setAttribute("aria-pressed", readerActive ? "true" : "false");
      const mediaAvailable = !isPrivatePane && !isPrivate && !isAppWindow && !!w.mediaWindowSupported;
      mediaWindowBtn.hidden = !mediaAvailable || !!w.inlineMediaActive;
      mediaWindowBtn.disabled = readerActive || !/^https?:\/\//i.test(currentUrl) || !!active?.sleeping ||
        !Number.isInteger(w.active_tab_id) || active?.id !== w.active_tab_id;
      inlineBadge.hidden = !mediaAvailable || !w.inlineMediaActive || mediaWindowBtn.disabled;
      inlineMediaBtn.hidden = mediaWindowBtn.hidden || typeof w.inlineMediaActive !== "boolean";
      inlineMediaBtn.disabled = mediaWindowBtn.disabled;
      watchBtn.hidden = inlineMediaBtn.hidden || inlineMediaBtn.disabled || !!w.pending_dialog ||
        !!w.pending_auth || !isNetflixWatch(currentUrl);
      extBar.hidden = isPrivate || isAppWindow;
      bookmarkStarBtn.hidden = isPrivate || isAppWindow || !currentUrl;
      const activeBm = findActiveBookmark(w);
      bookmarkStarBtn.setAttribute("aria-pressed", activeBm ? "true" : "false");
      syncBookmarkPopoverUi();

      const showBookmarkBar = !isPrivate && !isAppWindow && w.bookmarks_bar_visible === true;
      bookmarkBar.hidden = !showBookmarkBar;
      if (showBookmarkBar) {
        const bms = Array.isArray(w.bookmarks) ? w.bookmarks : [];
        setChildren(bookmarkBar, buildBookmarkBarNodes(doc, bms, {
          onNavigate: (url) => { void postAction({ action: "navigate", url }); },
        }));
      } else {
        setChildren(bookmarkBar, []);
      }

      downloadFlyoutBtn.hidden = isPrivate || isAppWindow || downloads.length === 0;
      if (downloadFlyoutBtn.hidden && downloadFlyoutOpen) {
        downloadFlyoutOpen = false;
      }
      if (downloads.length > 0 && !isPrivate && !isAppWindow) {
        setChildren(downloadFlyoutList, buildDownloadFlyoutNodes(doc, downloads, isPrivate, {
          onControl: (id, op) => { void postAction({ action: "download_control", id, op }); },
          onDurable: (url) => { void triggerDurableDownloadHandoff(url); },
        }));
      } else {
        setChildren(downloadFlyoutList, []);
      }

      const tabsList = Array.isArray(w.tabs) ? w.tabs : [];
      const mediaTabs = tabsList.filter((/** @type {any} */ t) => Boolean(t && (t.audible || t.muted)));
      mediaHubBtn.hidden = isAppWindow || mediaTabs.length === 0;
      if (mediaHubBtn.hidden && mediaHubOpen) {
        mediaHubOpen = false;
      }
      if (mediaTabs.length > 0 && !isAppWindow) {
        setChildren(mediaHubList, buildMediaHubNodes(doc, mediaTabs, {
          onToggleMute: (t) => { void postAction({ action: "mute_tab", tab_id: t.id, muted: !t.muted }); },
        }));
      } else {
        setChildren(mediaHubList, []);
      }

      askBtn.setAttribute("aria-pressed", w.sidepanel_open ? "true" : "false");

      const adb = (data && data.adblock) || { enabled: false, blocked_total: 0 };
      adblockLabel.textContent = adb.enabled ? ("차단 " + String(Number(adb.blocked_total || 0))) : "차단 꺼짐";

      const pinnedExts = (!isPrivate && !isAppWindow && data && Array.isArray(data.pinned_extensions))
        ? data.pinned_extensions
        : [];
      extBadgeCount.textContent = `확장 ${pinnedExts.length}`;
      extBadge.hidden = isPrivate || isAppWindow || pinnedExts.length === 0;
      const extSig = JSON.stringify(pinnedExts.map((/** @type {any} */ x) => [x.id, x.name, x.popup_url]));
      if (extSig !== lastExtSig) {
        lastExtSig = extSig;
        setChildren(extBar, buildPinnedExtensionNodes(doc, pinnedExts, {
          onOpenExtension: (extension_id) => { void postAction({ action: "open_extension_popup", extension_id }); },
        }));
      }

      const vault = (data && data.vault) || {};
      if (vault.enrolled && !vault.locked) {
        vaultBtn.className = "frame-pill-btn frame-pill-btn--vault-ok";
        vaultLabel.textContent = "Vault 잠금 해제";
      } else if (vault.enrolled && vault.locked) {
        vaultBtn.className = "frame-pill-btn frame-pill-btn--vault-locked";
        vaultLabel.textContent = "Vault 잠김";
      } else {
        vaultBtn.className = "frame-pill-btn frame-pill-btn--vault-locked";
        vaultLabel.textContent = "Vault";
      }

      // Find bar sync
      const f = w.find || {};
      if (f.open) {
        findCount.textContent = String(f.active_ordinal || 0) + "/" + String(f.count || 0);
        const fQuery = typeof f.query === "string" ? f.query : "";
        const fSig = `${fQuery}\u0000${Number(f.active_ordinal || 0)}\u0000${Number(f.count || 0)}`;
        if (fSig !== lastFindLiveSig) {
          lastFindLiveSig = fSig;
          findLive.textContent = !fQuery.trim()
            ? ""
            : Number(f.count || 0) > 0
              ? `${Number(f.count)}개 중 ${Number(f.active_ordinal || 0)}번째 일치`
              : "일치 항목 없음";
        }
        if (doc.activeElement !== findInput && typeof f.query === "string" && findInput.value !== f.query) {
          findInput.value = f.query;
        }
        if (typeof f.focus_seq === "number" && f.focus_seq > lastFindSeq) {
          lastFindSeq = f.focus_seq;
          paletteOpen = false;
          paletteOpenedByTrigger = null;
          paletteOpenedFromHost = false;
          updateCenterVisibility();
          findInput.focus();
          if (typeof findInput.select === "function") findInput.select();
        }
      } else {
        lastFindLiveSig = "";
        findLive.textContent = "";
      }
      updateCenterVisibility();
      let pendingInlineFocus = null;
      if (perm && !permBar.hidden && perm.id !== lastPermId) {
        lastPermId = perm.id;
        pendingInlineFocus = permDenyBtn;
      } else if (dlg && !dialogBar.hidden && dlg.id !== lastDialogId) {
        lastDialogId = dlg.id;
        if (dlg.dialog_type === "prompt") {
          dialogPromptInput.value = String(dlg.default_prompt || "");
          pendingInlineFocus = dialogPromptInput;
        } else if (dlg.dialog_type === "confirm" || dlg.dialog_type === "beforeunload") {
          pendingInlineFocus = dialogCancelBtn;
        } else {
          pendingInlineFocus = dialogOkBtn;
        }
      } else if (authReq && !authBar.hidden && authReq.id !== lastAuthId) {
        lastAuthId = authReq.id;
        authUserInput.value = "";
        authPassInput.value = "";
        pendingInlineFocus = authUserInput;
      }
      if (pendingInlineFocus && typeof pendingInlineFocus.focus === "function") {
        pendingInlineFocus.focus();
      }

      if (typeof w.overlay_close_seq === "number" && w.overlay_close_seq > lastOverlayCloseSeq) {
        lastOverlayCloseSeq = w.overlay_close_seq;
        closePalette({ restoreFocus: false });
        closeAllTopbarFlyouts();
      }
      if (typeof w.command_palette_seq === "number" && w.command_palette_seq > lastPaletteSeq) {
        lastPaletteSeq = w.command_palette_seq;
        if (!(w.find && w.find.open)) openPalette({ fromHost: true });
      } else if (typeof w.omnibox_focus_seq === "number" && w.omnibox_focus_seq > lastFocusSeq) {
        lastFocusSeq = w.omnibox_focus_seq;
        paletteOpen = false;
        paletteOpenedByTrigger = null;
        paletteOpenedFromHost = false;
        updateCenterVisibility();
        omniboxInput.focus();
      } else if (paletteOpen) {
        renderPaletteResults();
      }
      if (mruOpen) {
        renderMruSwitcher();
      }

      setChildren(maxBtn, [icon(doc, w.maximized ? "win-restore" : "win-max", 13)]);
      maxBtn.setAttribute("aria-label", w.maximized ? "이전 크기로 복원" : "최대화");
      syncDragRegions();
    }

    /** @param {any} state */
    function renderAiState(state) {
      latestAiState = state;
      if (paletteOpen) renderPaletteResults();
    }

    return { el: bar, render, renderAiState, openPalette, closePalette, openMruSwitcher, closeMruSwitcher };
  }

  /** @param {Document} doc @param {any} win @param {number | undefined} winId @param {{ onAiStateDemand?: (needed: boolean) => void }} [opts] */
  function createSidebar(doc, win, winId, opts = {}) {
    const postAction = (/** @type {any} */ payload) => apiCall("POST", "/v1/frame", { window_id: winId, ...payload });
    let searchQuery = "";
    let editBookmarks = false;
    let closedOpen = false;
    let workspacesOpen = false;
    /** @type {any[]} */
    let workspaceSessions = [];
    /** @type {{ action: "replace" | "delete", session: any, returnFocusEl: any } | null} */
    let pendingWsConfirm = null;
    /** @type {string | null} */
    let editingWsId = null;
    let wsRenameComposing = false;
    /** @type {string | null} */
    let pendingWsRenameFocusId = null;
    /** @type {string | null} */
    let editingGroupId = null;
    let groupRenameComposing = false;
    let groupRenameBusy = false;
    /** @type {string | null} */
    let pendingGroupRenameFocusId = null;
    /** @type {{ id: string, value: string } | null} */
    let groupRenameDraft = null;
    let groupRenameError = "";
    /** @type {{ closedTabId: number, index: number } | null} */
    let pendingTabFocusRestore = null;
    /** @type {number | null} */
    let openMenuTabId = null;
    /** @type {{ x: number, y: number } | null} */
    let openMenuAnchor = null;
    let openMenuGroupOpen = false;
    /** @type {number | null} */
    let editingTabId = null;
    let tabRenameComposing = false;
    let tabRenameBusy = false;
    /** @type {{ id: number, value: string } | null} */
    let tabRenameDraft = null;
    let tabRenameError = "";
    /** @type {number | null} */
    let pendingTabRenameFocusId = null;
    let draggedTabId = null;
    let pendingTabRender = false;
    /** @type {any} */
    let latestState = null;
    /** @type {any} */
    let latestFrame = null;

    const avatar = el(doc, "span", { cls: "frame-avatar" }, [naruLogoSvg(doc, 22)]);
    const sideBrandTitle = el(doc, "span", { cls: "frame-brand-title", text: "나루" });
    const profileName = el(doc, "span", { cls: "frame-profile-name", text: "나루 워크스페이스" });
    const widthDecBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      text: "-",
      attrs: { type: "button", "aria-label": "사이드바 좁게", title: "사이드바 너비 줄이기", "data-role": "frame-sidebar-narrow" },
    });
    const widthIncBtn = el(doc, "button", {
      cls: "frame-mini-btn",
      text: "+",
      attrs: { type: "button", "aria-label": "사이드바 넓게", title: "사이드바 너비 늘리기", "data-role": "frame-sidebar-wide" },
    });
    const widthControls = el(doc, "div", { cls: "frame-side-widths" }, [widthDecBtn, widthIncBtn]);
    const sideProfileBtn = el(doc, "button", {
      cls: "frame-profile-btn",
      attrs: {
        type: "button",
        "aria-expanded": "false",
        "aria-label": "프로필 및 워크스페이스 메뉴",
        title: "프로필 · 워크스페이스 · 메뉴",
        "data-role": "frame-profile-btn",
      },
    }, [avatar, sideBrandTitle, icon(doc, "down", 12)]);
    const searchBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "검색", title: "탭 및 대화 검색", "data-role": "frame-side-search-toggle" },
    }, [icon(doc, "search", 15)]);
    const collapseBtn = el(doc, "button", {
      cls: "frame-icon-btn",
      attrs: { type: "button", "aria-label": "사이드바 접기", title: "사이드바 접기 (Ctrl+\\)", "data-role": "frame-sidebar-collapse" },
    }, [icon(doc, "sidebar", 15)]);
    const head = el(doc, "div", { cls: "frame-side-head" }, [
      sideProfileBtn,
      el(doc, "div", { cls: "frame-side-head-end" }, [searchBtn, collapseBtn]),
    ]);

    const sideAlertCard = el(doc, "div", {
      cls: "frame-side-alert",
      attrs: { role: "status", "data-role": "frame-side-alert" },
    });
    sideAlertCard.hidden = true;

    const searchInput = el(doc, "input", {
      cls: "frame-side-search-input",
      attrs: { type: "search", placeholder: "대화 · 탭 필터...", "aria-label": "대화 및 탭 필터", "data-role": "frame-side-search" },
    });
    const searchWrap = el(doc, "div", { cls: "frame-side-search" }, [icon(doc, "search", 13), searchInput]);
    searchWrap.hidden = true;

    let sideMode = "tabs";
    /** @type {boolean | null} */
    let lastWantsAiState = null;
    const syncAiStateDemand = () => {
      const w = latestFrame && latestFrame.window;
      const wants = (!w || (!w.is_private && !w.is_app_window)) && (sideMode === "chats" || !searchWrap.hidden);
      if (wants !== lastWantsAiState) {
        lastWantsAiState = wants;
        if (typeof opts.onAiStateDemand === "function") opts.onAiStateDemand(wants);
      }
    };
    const tabCount = el(doc, "span", {
      cls: "frame-mode-count", text: "0", attrs: { "data-role": "frame-tab-count" },
    });
    const modeTabsBtn = el(doc, "button", {
      cls: "frame-side-mode-btn is-active",
      attrs: { type: "button", role: "tab", "aria-selected": "true", "aria-controls": "sidebar-open-tabs", "data-role": "frame-side-mode-tabs" },
    }, [icon(doc, "tab", 14), el(doc, "span", { text: "열린 탭" }), tabCount]);
    const modeChatsBtn = el(doc, "button", {
      cls: "frame-side-mode-btn",
      attrs: { type: "button", role: "tab", "aria-selected": "false", "aria-controls": "sidebar-recent-chats", "data-role": "frame-side-mode-chats" },
    }, [icon(doc, "chat", 13), el(doc, "span", { text: "대화" })]);
    const sideModeBar = el(doc, "div", {
      cls: "frame-side-mode",
      attrs: { role: "tablist", "aria-label": "사이드바 보기 전환", "data-role": "frame-side-mode" },
    }, [modeTabsBtn, modeChatsBtn]);
    for (const button of [modeTabsBtn, modeChatsBtn]) {
      button.addEventListener("keydown", (event) => {
        if (isImeKeyEvent(event) || event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
        let target;
        if (event.key === "Home") target = modeTabsBtn;
        else if (event.key === "End") target = modeChatsBtn;
        else if (event.key === "ArrowLeft" || event.key === "ArrowRight") target = button === modeTabsBtn ? modeChatsBtn : modeTabsBtn;
        else return;
        event.preventDefault();
        target.focus();
        return target.click();
      });
    }
    modeTabsBtn.addEventListener("click", () => {
      if (sideMode === "tabs") return;
      sideMode = "tabs";
      syncAiStateDemand();
      renderLists({ forceTabs: true });
    });
    modeChatsBtn.addEventListener("click", () => {
      if (sideMode === "chats") return;
      sideMode = "chats";
      syncAiStateDemand();
      renderLists({ forceTabs: true });
    });

    const privateNotice = el(doc, "p", {
      cls: "frame-private-notice",
      text: "비공개 창에서 브라우징 중입니다. 방문 기록, 쿠키, 열린 탭 및 다운로드가 저장되지 않습니다.",
      attrs: { "data-role": "frame-private-notice" },
    });
    privateNotice.hidden = true;

    searchBtn.addEventListener("click", () => {
      searchWrap.hidden = !searchWrap.hidden;
      syncAiStateDemand();
      if (!searchWrap.hidden) {
        searchInput.focus();
      } else {
        searchQuery = "";
        searchInput.value = "";
        renderLists();
      }
    });
    searchInput.addEventListener("input", () => {
      searchQuery = searchInput.value.trim().toLowerCase();
      renderLists();
    });
    collapseBtn.addEventListener("click", () => {
      void postAction({ action: "set_sidebar_collapsed", collapsed: true });
    });
    const stepSidebarWidth = (/** @type {number} */ delta) => {
      const w = latestFrame && latestFrame.window;
      const cur = (w && Number.isInteger(w.sidebar_width)) ? w.sidebar_width : 256;
      const next = Math.max(160, Math.min(480, cur + delta));
      void postAction({ action: "set_pane_widths", sidebar_width: next });
    };
    widthDecBtn.addEventListener("click", () => stepSidebarWidth(-24));
    widthIncBtn.addEventListener("click", () => stepSidebarWidth(24));

    // Bookmarks pill list + inline editor inside collapsible disclosure
    const addBmBtn = el(doc, "button", {
      cls: "frame-section-link",
      text: "+ 추가",
      attrs: { type: "button", title: "현재 탭을 북마크 타일에 추가", "data-role": "frame-bookmark-add" },
    });
    const editBmBtn = el(doc, "button", {
      cls: "frame-section-link",
      text: "편집",
      attrs: { type: "button", title: "북마크 타일 삭제 모드 전환", "data-role": "frame-bookmark-edit" },
    });
    const bookmarkGrid = el(doc, "div", { cls: "frame-bookmark-grid", attrs: { "data-role": "frame-bookmarks" } });
    const bookmarkDisclosure = el(doc, "details", {
      cls: "frame-disclosure",
      attrs: { "data-role": "frame-bookmarks-disclosure" },
    }, [
      el(doc, "summary", { cls: "frame-section-head" }, [
        el(doc, "span", { text: "북마크" }),
        el(doc, "span", { cls: "frame-section-actions" }, [addBmBtn, editBmBtn]),
      ]),
      bookmarkGrid,
    ]);
    const bookmarkSection = el(doc, "section", { cls: "frame-section", attrs: { "data-role": "frame-bookmarks-section" } }, [
      bookmarkDisclosure,
    ]);

    const pinnedGrid = el(doc, "div", {
      cls: "frame-pinned-grid",
      attrs: { "data-role": "frame-pinned-tabs" },
    });
    const pinnedCount = el(doc, "span", { cls: "frame-mode-count", attrs: { "data-role": "frame-pinned-count" } });
    const pinnedDisclosure = el(doc, "details", {
      cls: "frame-disclosure frame-pinned-disclosure", attrs: { "data-role": "frame-pinned-disclosure" },
    }, [
      el(doc, "summary", { cls: "frame-section-head" }, [
        icon(doc, "pin", 13), el(doc, "span", { text: "고정 탭" }), pinnedCount, icon(doc, "down", 12),
      ]),
      pinnedGrid,
    ]);
    pinnedDisclosure.open = true;
    const pinnedRenameHost = el(doc, "div", {
      cls: "frame-pinned-rename-wrap",
      attrs: { "data-role": "frame-pinned-rename-wrap" },
    });
    pinnedRenameHost.hidden = true;
    const pinnedSection = el(doc, "section", {
      cls: "frame-section frame-pinned-section",
      attrs: { "data-role": "frame-pinned-section" },
    }, [pinnedDisclosure, pinnedRenameHost]);
    pinnedSection.hidden = true;

    addBmBtn.addEventListener("click", (ev) => {
      if (ev && typeof ev.preventDefault === "function") ev.preventDefault();
      if (ev && typeof ev.stopPropagation === "function") ev.stopPropagation();
      const w = latestFrame && latestFrame.window;
      if (bookmarkSection.hidden || !w) return;
      const tabs = Array.isArray(w.tabs) ? w.tabs : [];
      const active = tabs.find((t) => t.id === w.active_tab_id) || tabs[0];
      if (!active || !active.url) return;
      bookmarkDisclosure.open = true;
      const label = (active.title || active.url.replace(/^https?:\/\/(www\.)?/, "").split("/")[0] || "북마크").slice(0, 18);
      void postAction({ action: "add_bookmark", label, url: active.url });
    });
    editBmBtn.addEventListener("click", (ev) => {
      if (ev && typeof ev.preventDefault === "function") ev.preventDefault();
      if (ev && typeof ev.stopPropagation === "function") ev.stopPropagation();
      bookmarkDisclosure.open = true;
      editBookmarks = !editBookmarks;
      editBmBtn.textContent = editBookmarks ? "완료" : "편집";
      renderBookmarks();
    });

    function renderBookmarks() {
      const w = latestFrame && latestFrame.window;
      bookmarkSection.hidden = !w || w.is_private === true || w.sidebar_bookmarks === false;
      if (bookmarkSection.hidden) {
        setChildren(bookmarkGrid, []);
        return;
      }
      const list = Array.isArray(w.bookmarks) ? w.bookmarks : DEFAULT_BOOKMARKS;
      editBmBtn.hidden = list.length === 0 && !editBookmarks;
      setChildren(bookmarkGrid, buildBookmarkTileNodes(doc, list, editBookmarks, {
        onNavigate: (url) => {
          const curWin = latestFrame && latestFrame.window;
          const curTabs = Array.isArray(curWin && curWin.tabs) ? curWin.tabs : [];
          const active = curTabs.find((t) => t.id === curWin.active_tab_id);
          if (active && active.pinned === true) {
            void postAction({ action: "create_tab", url, activate: true });
          } else {
            void postAction({ action: "navigate", url });
          }
        },
        onRemove: (id) => postAction({ action: "remove_bookmark", id }),
      }));
    }
    renderBookmarks();

    // Workspace sessions section (normal window only)
    const wsToggleBtn = el(doc, "button", {
      cls: "frame-section-link",
      text: "열기",
      attrs: { type: "button", "aria-expanded": "false", "data-role": "frame-workspaces-toggle" },
    });
    const wsNameInput = el(doc, "input", {
      cls: "frame-side-search-input",
      attrs: {
        type: "text",
        placeholder: "세션 이름...",
        "aria-label": "워크스페이스 세션 이름",
        "data-role": "frame-workspace-name",
      },
    });
    let wsComposing = false;
    wsNameInput.addEventListener("compositionstart", () => { wsComposing = true; });
    wsNameInput.addEventListener("compositionend", () => { wsComposing = false; });
    const wsSaveBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "저장",
      attrs: { type: "button", "data-role": "frame-workspace-save" },
    });
    const wsSaveRow = el(doc, "div", { cls: "frame-side-search" }, [wsNameInput, wsSaveBtn]);
    const wsStatusEl = el(doc, "p", {
      cls: "frame-private-notice",
      attrs: { role: "status", "aria-live": "polite", "data-role": "frame-workspace-status" },
    });
    wsStatusEl.hidden = true;
    const wsConfirmTitle = el(doc, "strong", { cls: "frame-ws-confirm-title", attrs: { "data-role": "frame-workspace-confirm-title" } });
    const wsConfirmMeta = el(doc, "p", { cls: "frame-ws-confirm-meta", attrs: { "data-role": "frame-workspace-confirm-meta" } });
    const wsConfirmCancelBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "취소",
      attrs: { type: "button", "data-role": "frame-workspace-confirm-cancel" },
    });
    const wsConfirmOkBtn = el(doc, "button", {
      cls: "frame-inline-btn frame-inline-btn--danger",
      text: "확인",
      attrs: { type: "button", "data-role": "frame-workspace-confirm-ok" },
    });
    const wsConfirmPanel = el(doc, "div", {
      cls: "frame-ws-confirm",
      attrs: { role: "region", "aria-label": "워크스페이스 세션 작업 확인", "data-role": "frame-workspace-confirm" },
    }, [wsConfirmTitle, wsConfirmMeta, el(doc, "div", { cls: "frame-ws-confirm-actions" }, [wsConfirmCancelBtn, wsConfirmOkBtn])]);
    wsConfirmPanel.hidden = true;
    const wsListEl = el(doc, "ul", {
      cls: "frame-list",
      attrs: { "data-role": "frame-workspaces-list" },
    });
    const wsE2eeSyncBtn = el(doc, "button", {
      cls: "frame-inline-btn",
      text: "E2EE 동기화 관리",
      attrs: { type: "button", "data-role": "frame-ws-e2ee-sync" },
    });
    wsE2eeSyncBtn.addEventListener("click", () => {
      const w = latestFrame && latestFrame.window;
      if (w && w.is_private === true) return;
      void postAction({ action: "open_naru_page", page: "vault.html#vault-sync-container" });
    });
    const wsE2eeSyncRow = el(doc, "div", { cls: "frame-ws-sync-row" }, [wsE2eeSyncBtn]);
    const wsPanel = el(doc, "div", { attrs: { "data-role": "frame-workspaces-panel" } }, [
      wsSaveRow, wsStatusEl, wsConfirmPanel, wsListEl, wsE2eeSyncRow,
    ]);
    wsPanel.hidden = true;
    const workspaceSection = el(doc, "section", {
      cls: "frame-section",
      attrs: { "data-role": "frame-workspaces-section" },
    }, [
      el(doc, "div", { cls: "frame-section-head" }, [
        el(doc, "span", { text: "워크스페이스" }),
        wsToggleBtn,
      ]),
      wsPanel,
    ]);

    let wsBusy = false;
    let wsReqSeq = 0;
    function setWsStatus(/** @type {string} */ msg) {
      wsStatusEl.textContent = msg;
      wsStatusEl.hidden = !msg;
    }
    function closeWsConfirm(restoreFocus = false) {
      const target = restoreFocus && pendingWsConfirm ? pendingWsConfirm.returnFocusEl : null;
      pendingWsConfirm = null;
      wsConfirmPanel.hidden = true;
      if (target && typeof target.focus === "function") target.focus();
    }
    function openWsConfirm(/** @type {"replace" | "delete"} */ action, /** @type {any} */ ws, /** @type {any} */ triggerEl) {
      if (editingWsId !== null) {
        editingWsId = null;
        wsRenameComposing = false;
        renderWorkspaceList();
      }
      pendingWsConfirm = { action, session: ws, returnFocusEl: triggerEl };
      const wsName = String(ws.name || ws.id || "세션");
      const tabCountNum = Number(ws.tab_count || 0);
      const groupCountNum = Number(ws.group_count || 0);
      wsConfirmTitle.textContent = action === "replace"
        ? `이 창의 탭을 '${wsName}' 세션으로 교체할까요?`
        : `'${wsName}' 세션을 삭제할까요?`;
      wsConfirmMeta.textContent = action === "replace"
        ? `대상: ${wsName} · ${tabCountNum}개 탭 · ${groupCountNum}개 그룹 (현재 열린 탭을 대체합니다)`
        : `대상: ${wsName} · ${tabCountNum}개 탭 · ${groupCountNum}개 그룹 (저장된 세션을 영구 삭제합니다)`;
      wsConfirmOkBtn.textContent = action === "replace" ? "이 창의 탭 교체" : "세션 삭제";
      wsConfirmPanel.hidden = false;
      if (typeof wsConfirmCancelBtn.focus === "function") wsConfirmCancelBtn.focus();
    }
    wsConfirmCancelBtn.addEventListener("click", () => {
      if (wsBusy) return;
      closeWsConfirm(true);
    });
    wsConfirmPanel.addEventListener("keydown", (/** @type {any} */ ev) => {
      if (ev && ev.key === "Escape") {
        if (typeof ev.preventDefault === "function") ev.preventDefault();
        if (typeof ev.stopPropagation === "function") ev.stopPropagation();
        if (!wsBusy) closeWsConfirm(true);
      }
    });
    wsConfirmOkBtn.addEventListener("click", async () => {
      if (wsBusy || !pendingWsConfirm) return;
      const { action, session } = pendingWsConfirm;
      const wsName = String(session.name || session.id || "세션");
      wsBusy = true;
      wsReqSeq += 1;
      try {
        if (action === "replace") {
          const res = await apiCall("POST", "/v1/workspace-sessions", { action: "restore", id: session.id, mode: "replace" }).catch(() => null);
          if (res && res.ok && res.json && res.json.ok !== false) {
            closeWsConfirm(false);
            if (res.json.status === "pending_beforeunload") {
              setWsStatus(`열린 페이지의 닫기 확인이 완료되면 '${wsName}' 세션으로 교체합니다.`);
            } else {
              setWsStatus(`이 창의 탭을 '${wsName}' 세션으로 교체했습니다.`);
            }
          } else {
            setWsStatus(String((res && res.json && res.json.error) || "세션으로 창의 탭을 교체하지 못했습니다."));
          }
        } else if (action === "delete") {
          const res = await apiCall("POST", "/v1/workspace-sessions", { action: "delete", id: session.id }).catch(() => null);
          if (res && res.ok && res.json && Array.isArray(res.json.sessions)) {
            workspaceSessions = res.json.sessions;
            if (editingWsId === String(session.id)) editingWsId = null;
            closeWsConfirm(false);
            setWsStatus(`'${wsName}' 세션을 삭제했습니다.`);
            renderWorkspaceList();
          } else {
            setWsStatus(String((res && res.json && res.json.error) || "세션을 삭제하지 못했습니다."));
          }
        }
      } finally {
        wsBusy = false;
      }
    });

    function renderWorkspaceList() {
      /** @type {any} */
      let focusRenameInput = null;
      /** @type {any} */
      let focusRenameBtn = null;
      const nodes = workspaceSessions.map((ws) => {
        const wsId = String(ws.id);
        const wsName = String(ws.name || ws.id || "세션");
        if (editingWsId === wsId) {
          wsRenameComposing = false;
          const renameInput = el(doc, "input", {
            cls: "frame-inline-input",
            attrs: {
              type: "text",
              "aria-label": "새 워크스페이스 세션 이름",
              maxlength: "48",
              "data-role": "frame-workspace-rename-input",
              "data-ws-id": wsId,
            },
          });
          renameInput.value = wsName;
          renameInput.addEventListener("compositionstart", () => { wsRenameComposing = true; });
          renameInput.addEventListener("compositionend", () => { wsRenameComposing = false; });

          const saveRenameBtn = el(doc, "button", {
            cls: "frame-inline-btn",
            text: "저장",
            attrs: { type: "button", "data-role": "frame-workspace-rename-save", "data-ws-id": wsId },
          });
          const cancelRenameBtn = el(doc, "button", {
            cls: "frame-inline-btn",
            text: "취소",
            attrs: { type: "button", "data-role": "frame-workspace-rename-cancel", "data-ws-id": wsId },
          });

          const cancelRename = () => {
            if (wsBusy) return;
            wsRenameComposing = false;
            editingWsId = null;
            pendingWsRenameFocusId = wsId;
            renderWorkspaceList();
          };
          const submitRename = async () => {
            if (wsBusy) return;
            const nextName = String(renameInput.value || "").trim();
            if (!nextName) {
              setWsStatus("세션 이름을 입력해 주세요.");
              if (typeof renameInput.focus === "function") renameInput.focus();
              return;
            }
            wsBusy = true;
            wsReqSeq += 1;
            renameInput.disabled = true;
            saveRenameBtn.disabled = true;
            cancelRenameBtn.disabled = true;
            try {
              const res = await apiCall("POST", "/v1/workspace-sessions", {
                action: "rename",
                id: ws.id,
                name: nextName,
              }).catch(() => null);
              if (res && res.ok && res.json && Array.isArray(res.json.sessions)) {
                workspaceSessions = res.json.sessions;
                wsRenameComposing = false;
                editingWsId = null;
                pendingWsRenameFocusId = wsId;
                setWsStatus(`'${nextName}'(으)로 세션 이름을 변경했습니다.`);
                renderWorkspaceList();
              } else {
                setWsStatus(String((res && res.json && res.json.error) || "세션 이름을 변경하지 못했습니다."));
              }
            } finally {
              wsBusy = false;
              renameInput.disabled = false;
              saveRenameBtn.disabled = false;
              cancelRenameBtn.disabled = false;
            }
          };
          renameInput.addEventListener("keydown", (/** @type {any} */ ev) => {
            if (isImeKeyEvent(ev, wsRenameComposing)) return;
            if (ev && ev.key === "Enter") {
              if (typeof ev.preventDefault === "function") ev.preventDefault();
              return submitRename();
            } else if (ev && ev.key === "Escape") {
              if (typeof ev.preventDefault === "function") ev.preventDefault();
              if (typeof ev.stopPropagation === "function") ev.stopPropagation();
              cancelRename();
            }
          });
          saveRenameBtn.addEventListener("click", () => submitRename());
          cancelRenameBtn.addEventListener("click", () => cancelRename());
          focusRenameInput = renameInput;
          return el(doc, "li", { cls: "frame-item-row" }, [
            el(doc, "div", { cls: "frame-ws-rename-row" }, [
              renameInput,
              el(doc, "div", { cls: "frame-ws-rename-actions" }, [saveRenameBtn, cancelRenameBtn]),
            ]),
          ]);
        }

        const nameSpan = el(doc, "span", {
          cls: "frame-item-label",
          text: wsName,
        });
        const countBadge = el(doc, "span", {
          cls: "frame-tab-badge",
          text: String(Number(ws.tab_count || 0)) + "탭",
        });
        const renameBtn = el(doc, "button", {
          cls: "frame-menu-chip",
          text: "이름",
          attrs: { type: "button", title: "세션 이름 변경", "aria-label": `${wsName} 이름 변경`, "data-role": "frame-workspace-rename", "data-ws-id": wsId },
        });
        if (pendingWsRenameFocusId === wsId) focusRenameBtn = renameBtn;
        const replaceBtn = el(doc, "button", {
          cls: "frame-menu-chip",
          text: "교체",
          attrs: { type: "button", title: "이 창의 탭을 교체", "aria-label": `${wsName} — 이 창의 탭을 교체`, "data-role": "frame-workspace-replace", "data-ws-id": wsId },
        });
        const appendBtn = el(doc, "button", {
          cls: "frame-menu-chip",
          text: "추가",
          attrs: { type: "button", title: "이 창에 탭 추가", "aria-label": `${wsName} — 이 창에 탭 추가`, "data-role": "frame-workspace-append", "data-ws-id": wsId },
        });
        const delBtn = el(doc, "button", {
          cls: "frame-menu-chip",
          text: "삭제",
          attrs: { type: "button", title: "세션 삭제", "aria-label": `${wsName} 세션 삭제`, "data-role": "frame-workspace-delete", "data-ws-id": wsId },
        });
        renameBtn.addEventListener("click", () => {
          if (wsBusy) return;
          closeWsConfirm(false);
          editingWsId = wsId;
          renderWorkspaceList();
        });
        replaceBtn.addEventListener("click", () => {
          if (wsBusy) return;
          openWsConfirm("replace", ws, replaceBtn);
        });
        appendBtn.addEventListener("click", async () => {
          if (wsBusy) return;
          wsBusy = true;
          try {
            const res = await apiCall("POST", "/v1/workspace-sessions", { action: "restore", id: ws.id, mode: "append" }).catch(() => null);
            if (res && res.ok && res.json && res.json.ok !== false) {
              setWsStatus(`이 창에 '${wsName}' 탭을 추가했습니다.`);
            } else {
              setWsStatus(String((res && res.json && res.json.error) || "이 창에 탭을 추가하지 못했습니다."));
            }
          } finally {
            wsBusy = false;
          }
        });
        delBtn.addEventListener("click", () => {
          if (wsBusy) return;
          openWsConfirm("delete", ws, delBtn);
        });
        return el(doc, "li", { cls: "frame-item-row" }, [
          nameSpan, countBadge, renameBtn, replaceBtn, appendBtn, delBtn,
        ]);
      });
      setChildren(wsListEl, nodes);
      if (focusRenameInput) {
        if (typeof focusRenameInput.focus === "function") focusRenameInput.focus();
        if (typeof focusRenameInput.select === "function") focusRenameInput.select();
      } else if (pendingWsRenameFocusId !== null) {
        if (focusRenameBtn && typeof focusRenameBtn.focus === "function") focusRenameBtn.focus();
        pendingWsRenameFocusId = null;
      }
    }

    async function refreshWorkspaceSessions() {
      const seq = ++wsReqSeq;
      const res = await apiCall("GET", "/v1/workspace-sessions").catch(() => null);
      if (seq !== wsReqSeq || !workspacesOpen || editingWsId !== null || wsBusy) return;
      if (res && res.ok && res.json && Array.isArray(res.json.sessions)) {
        workspaceSessions = res.json.sessions;
        setWsStatus("");
        renderWorkspaceList();
      } else {
        setWsStatus(String((res && res.json && res.json.error) || "워크스페이스 세션 목록을 불러오지 못했습니다."));
      }
    }

    wsToggleBtn.addEventListener("click", () => {
      if (wsBusy) return;
      workspacesOpen = !workspacesOpen;
      wsReqSeq += 1;
      wsPanel.hidden = !workspacesOpen;
      wsToggleBtn.textContent = workspacesOpen ? "닫기" : "열기";
      wsToggleBtn.setAttribute("aria-expanded", String(workspacesOpen));
      if (!workspacesOpen) {
        editingWsId = null;
        pendingWsRenameFocusId = null;
        wsRenameComposing = false;
        closeWsConfirm(false);
      } else {
        void refreshWorkspaceSessions();
      }
    });
    async function saveCurrentWorkspaceSession() {
      if (wsBusy) return;
      const name = String(wsNameInput.value || "").trim();
      if (!name) {
        setWsStatus("세션 이름을 입력해 주세요.");
        return;
      }
      wsBusy = true;
      try {
        const res = await apiCall("POST", "/v1/workspace-sessions", { action: "save_current", name }).catch(() => null);
        if (res && res.ok && res.json && Array.isArray(res.json.sessions)) {
          wsNameInput.value = "";
          workspaceSessions = res.json.sessions;
          setWsStatus(`'${name}' 세션을 저장했습니다.`);
          renderWorkspaceList();
        } else {
          setWsStatus(String((res && res.json && res.json.error) || "워크스페이스 세션을 저장하지 못했습니다."));
        }
      } finally {
        wsBusy = false;
      }
    }
    wsNameInput.addEventListener("keydown", (/** @type {any} */ ev) => {
      if (isImeKeyEvent(ev, wsComposing)) return;
      if (ev && ev.key === "Enter") {
        if (typeof ev.preventDefault === "function") ev.preventDefault();
        void saveCurrentWorkspaceSession();
      }
    });
    wsSaveBtn.addEventListener("click", () => saveCurrentWorkspaceSession());

    // Conversations section
    const openAllChatsBtn = el(doc, "button", {
      cls: "frame-section-link",
      text: "모두 보기",
      attrs: { type: "button", "data-role": "frame-open-all-chats" },
    });
    openAllChatsBtn.addEventListener("click", () => {
      void postAction({ action: "open_naru_page", page: "settings.html#conversations" });
    });
    const chatErrorEl = el(doc, "p", {
      cls: "frame-inline-error",
      attrs: { role: "alert", "data-role": "frame-chat-error" },
    });
    chatErrorEl.hidden = true;
    const readSidebarFinalConfirm = () => {
      try {
        const value = win && win.localStorage ? win.localStorage.getItem("naru.final-confirm") : null;
        return value === "1" ? true : value === "0" ? false : null;
      } catch {
        return null;
      }
    };
    const runChatCommandAndOpen = async (/** @type {any} */ payload, /** @type {string} */ failMessage) => {
      chatErrorEl.textContent = "";
      chatErrorEl.hidden = true;
      const reply = await apiCall("POST", "/v1/command", payload).catch(() => null);
      if (reply && reply.ok && (!reply.json || reply.json.ok !== false)) {
        await postAction({ action: "open_naru_page", page: "conversation.html" });
      } else {
        chatErrorEl.textContent = String((reply && reply.json && reply.json.error) || failMessage);
        chatErrorEl.hidden = false;
      }
    };
    const newChatBtn = el(doc, "button", {
      cls: "frame-item-btn",
      attrs: { type: "button", "data-role": "frame-new-chat" },
    }, [icon(doc, "plus", 14), el(doc, "span", { cls: "frame-item-label", text: "새 대화" })]);
    newChatBtn.addEventListener("click", () => {
      const fc = readSidebarFinalConfirm();
      return runChatCommandAndOpen(
        { type: "ai_new_conversation", project_id: null, ...(fc !== null ? { final_confirm: fc } : {}) },
        "새 대화를 시작하지 못했습니다."
      );
    });
    const chatList = el(doc, "ul", { cls: "frame-list", attrs: { "data-role": "frame-chats" } });
    const chatSection = el(doc, "section", { cls: "frame-section", attrs: {
      id: "sidebar-recent-chats", role: "tabpanel", "aria-label": "최근 대화", "data-role": "frame-chats-section",
    } }, [
      el(doc, "div", { cls: "frame-section-head frame-create-row" }, [newChatBtn, openAllChatsBtn]),
      chatErrorEl,
      chatList,
    ]);
    chatSection.hidden = true;

    // Tabs section
    const GROUP_COLORS = ["blue", "teal", "green", "amber", "rose", "violet", "slate"];
    const newGroupBtn = el(doc, "button", {
      cls: "frame-section-link",
      text: "+ 그룹",
      attrs: { type: "button", title: "현재 탭으로 새 탭 그룹 만들기", "data-role": "frame-group-create" },
    });
    newGroupBtn.addEventListener("click", () => {
      const w = latestFrame && latestFrame.window;
      const groups = (w && Array.isArray(w.tab_groups)) ? w.tab_groups : [];
      const activeId = w && Number.isInteger(w.active_tab_id) ? [w.active_tab_id] : [];
      const color = GROUP_COLORS[groups.length % GROUP_COLORS.length];
      const title = "그룹 " + String(groups.length + 1);
      void postAction({ action: "create_tab_group", title, color, tab_ids: activeId });
    });
    const newTabBtn = el(doc, "button", {
      cls: "frame-item-btn",
      attrs: { type: "button", "data-role": "frame-new-tab" },
    }, [icon(doc, "plus", 14), el(doc, "span", { cls: "frame-item-label", text: "새 탭" })]);
    newTabBtn.addEventListener("click", () => {
      void postAction({ action: "create_tab", url: "", activate: true });
    });
    const tabList = el(doc, "ul", { cls: "frame-list", attrs: { "data-role": "frame-tabs" } });
    const tabSection = el(doc, "section", { cls: "frame-section", attrs: {
      id: "sidebar-open-tabs", role: "tabpanel", "aria-label": "열린 탭", "data-role": "frame-tabs-section",
    } }, [
      el(doc, "div", { cls: "frame-section-head frame-create-row" }, [newTabBtn, newGroupBtn]),
      tabList,
    ]);

    // Recently closed tabs section
    const closedToggleBtn = el(doc, "button", {
      cls: "frame-section-link",
      text: "펼치기",
      attrs: { type: "button", "data-role": "frame-closed-toggle" },
    });
    const closedCountEl = el(doc, "span", { text: "최근 닫은 탭 (0)" });
    const closedList = el(doc, "ul", { cls: "frame-list frame-closed-list", attrs: { "data-role": "frame-closed-tabs" } });
    closedList.hidden = true;
    const closedSection = el(doc, "section", { cls: "frame-section", attrs: { "data-role": "frame-closed-section" } }, [
      el(doc, "div", { cls: "frame-section-head" }, [closedCountEl, closedToggleBtn]),
      closedList,
    ]);
    closedSection.hidden = true;
    closedToggleBtn.addEventListener("click", () => {
      closedOpen = !closedOpen;
      closedList.hidden = !closedOpen;
      closedToggleBtn.textContent = closedOpen ? "접기" : "펼치기";
    });

    const scroll = el(doc, "div", { cls: "frame-side-scroll" }, [
      sideAlertCard, privateNotice, bookmarkSection, chatSection, tabSection, closedSection,
    ]);
    const ctxMenuPortal = el(doc, "div", {
      cls: "frame-ctx-portal",
      attrs: { "data-role": "frame-ctx-portal" },
    });

    // Bottom 4-icon bar (Vault · 작업 · 루틴 · 설정) inside Profile drawer
    const footItems = [
      { page: "vault.html", label: "Vault", iconName: "key" },
      { page: "tasks.html", label: "작업", iconName: "list" },
      { page: "routines.html", label: "루틴", iconName: "clock" },
      { page: "settings.html", label: "설정", iconName: "gear" },
    ];
    const footButtons = new Map();
    const foot = el(doc, "footer", { cls: "frame-foot", attrs: { "data-role": "frame-foot" } }, footItems.map((item) => {
      const btn = el(doc, "button", {
        cls: "frame-foot-btn",
        attrs: { type: "button", "data-page": item.page },
      }, [icon(doc, item.iconName, 15), el(doc, "span", { text: item.label })]);
      btn.addEventListener("click", () => {
        void postAction({ action: "open_naru_page", page: item.page });
      });
      footButtons.set(item.page, btn);
      return btn;
    }));

    const profileDrawerHead = el(doc, "div", { cls: "frame-profile-drawer-head" }, [
      profileName,
      widthControls,
    ]);
    const profileDrawer = el(doc, "div", {
      cls: "frame-profile-drawer",
      attrs: { role: "region", "aria-label": "프로필 및 관리 메뉴", "data-role": "frame-profile-drawer" },
    }, [profileDrawerHead, workspaceSection, foot]);
    profileDrawer.hidden = true;
    sideProfileBtn.addEventListener("click", () => {
      profileDrawer.hidden = !profileDrawer.hidden;
      sideProfileBtn.setAttribute("aria-expanded", String(!profileDrawer.hidden));
    });

    // Memory Saver compact bar (always reachable at sidebar bottom; never background-polls stats)
    const sweepLabel = el(doc, "span", { text: "탭 절전" });
    const memoryResult = el(doc, "output", {
      cls: "frame-memory-result",
      attrs: { "data-role": "frame-memory-result", "aria-live": "polite" },
    });
    const sleepCountBadge = el(doc, "span", {
      cls: "frame-memory-count",
      text: "0",
      attrs: { "data-role": "frame-memory-sleep-count" },
    });
    const sweepBtn = el(doc, "button", {
      cls: "frame-memory-sweep",
      attrs: {
        type: "button",
        title: "입력 중인 페이지와 재생 중인 탭을 제외하고 백그라운드 탭을 절전합니다.",
        "data-role": "frame-memory-sweep",
      },
    }, [icon(doc, "memory", 14), sweepLabel, sleepCountBadge]);
    const presetBtn = el(doc, "button", {
      cls: "frame-memory-preset-btn",
      text: "메모리",
      attrs: {
        type: "button",
        "aria-expanded": "false",
        "aria-haspopup": "dialog",
        title: "메모리 사용량 확인 및 절전 프리셋 선택",
        "data-role": "frame-memory-preset-btn",
      },
    });
    const memStatsSummary = el(doc, "div", {
      cls: "frame-memory-summary",
      text: "메모리 상태 조회 중...",
      attrs: { "data-role": "frame-memory-summary" },
    });
    const memPresetHint = el(doc, "p", {
      cls: "frame-memory-hint",
      text: "절약 모드의 프로세스 제한은 재시작 시 완전히 적용됩니다.",
    });
    const presetConfigs = [
      { id: "ultra", label: "절약", desc: "활성 탭 2개 · 2분 · 프로세스 절약", sleep_after_secs: 120, max_awake_tabs: 2, ultra_eco_mode: true },
      { id: "balanced", label: "균형", desc: "활성 탭 4개 · 5분 · 기본값", sleep_after_secs: 300, max_awake_tabs: 4, ultra_eco_mode: false },
      { id: "relaxed", label: "여유", desc: "활성 탭 10개 · 15분", sleep_after_secs: 900, max_awake_tabs: 10, ultra_eco_mode: false },
    ];
    const presetButtons = new Map();
    const presetPopover = el(doc, "div", {
      cls: "frame-memory-popover",
      attrs: { role: "dialog", "aria-label": "메모리 절전 프리셋", "data-role": "frame-memory-popover" },
    }, [
      memStatsSummary,
      ...presetConfigs.map((preset) => {
        const b = el(doc, "button", {
          cls: "frame-memory-preset-row",
          attrs: { type: "button", "data-preset": preset.id },
        }, [
          el(doc, "strong", { text: preset.label }),
          el(doc, "span", { text: preset.desc }),
        ]);
        b.addEventListener("click", () => {
          void refreshMemoryStats(preset);
        });
        presetButtons.set(preset.id, b);
        return b;
      }),
      memPresetHint,
    ]);
    presetPopover.hidden = true;
    const memoryBar = el(doc, "div", {
      cls: "frame-memory-bar",
      attrs: { "data-role": "frame-memory-bar" },
    }, [memoryResult, sweepBtn, presetBtn, presetPopover]);

    function syncPresetBadge(cfg) {
      if (!cfg) return;
      let activeId = "balanced";
      let label = "균형";
      if (cfg.enabled === false) {
        activeId = "";
        label = "수동";
      } else if (cfg.ultra_eco_mode) {
        activeId = "ultra";
        label = "절약";
      } else if (Number(cfg.max_awake_tabs) >= 6 || Number(cfg.sleep_after_secs) >= 600) {
        activeId = "relaxed";
        label = "여유";
      }
      presetBtn.textContent = label;
      for (const [id, b] of presetButtons.entries()) {
        b.className = "frame-memory-preset-row" + (id === activeId ? " is-active" : "");
      }
    }

    let memoryRevision = 0;
    async function refreshMemoryStats(preset = null) {
      const revision = ++memoryRevision;
      try {
        const res = preset
          ? await apiCall("POST", "/v1/memory-stats", {
            action: "update", enabled: true,
            sleep_after_secs: preset.sleep_after_secs, max_awake_tabs: preset.max_awake_tabs,
            ultra_eco_mode: preset.ultra_eco_mode,
          })
          : await apiCall("GET", "/v1/memory-stats");
        if (res?.ok && res.json?.ok) {
          const d = res.json;
          if (revision === memoryRevision) {
            const lines = [];
            if (Number.isFinite(d.private_working_set_mb)) lines.push("전용 RAM " + d.private_working_set_mb + " MB");
            if (d.private_mb > 0) lines.push("커밋 " + d.private_mb + " MB");
            lines.push("이 창  ·  활성 " + d.awake_tabs + "개  /  절전 " + d.sleeping_tabs + "개");
            memStatsSummary.textContent = lines.join("\n");
            syncPresetBadge(d.config);
          }
          return d;
        }
      } catch { /* A missing sample must never be interpreted as zero MB. */ }
      if (revision === memoryRevision) memStatsSummary.textContent = preset
        ? "절전 모드를 저장하지 못했습니다." : "메모리 상태를 불러오지 못했습니다.";
      return null;
    }

    let sweepFlashTimer = null;
    sweepBtn.addEventListener("click", async () => {
      if (sweepBtn.disabled || memoryBar.hidden) return;
      if (sweepFlashTimer !== null) win.clearTimeout?.(sweepFlashTimer);
      sweepBtn.disabled = true;
      memoryResult.textContent = "절전할 탭 확인 중…";
      try {
        const before = await refreshMemoryStats();
        const reply = await postAction({ action: "sleep_inactive_tabs" });
        if (!reply?.ok || reply.json?.ok === false) {
          memoryResult.textContent = "절전을 요청하지 못했습니다.";
          return;
        }
        // The action is queued on the UI thread. Sample once after renderer
        // teardown, never poll and never estimate savings from a fixed per-tab cost.
        await new Promise((resolve) => win.setTimeout(resolve, 1200));
        const after = await refreshMemoryStats();
        if (!before || !after) {
          memoryResult.textContent = "절전 결과를 확인할 수 없습니다.";
          return;
        }
        const count = after.sleeping_tabs - before.sleeping_tabs;
        const delta = Math.round(before.private_working_set_mb - after.private_working_set_mb);
        const comparable = Number.isFinite(before.private_working_set_mb)
          && Number.isFinite(after.private_working_set_mb) && before.total_tabs === after.total_tabs;
        memoryResult.textContent = count > 0
          ? count + "개 탭 절전" + (comparable && delta > 0 ? " · RAM " + delta + " MB 감소" : "")
          : "추가로 절전된 탭이 없습니다.";
      } catch {
        memoryResult.textContent = "절전을 요청하지 못했습니다.";
      } finally {
        sweepBtn.disabled = false;
        sweepFlashTimer = win.setTimeout?.(() => {
          sweepFlashTimer = null;
          memoryResult.textContent = "";
        }, 6000) ?? null;
      }
    });

    presetBtn.addEventListener("click", (/** @type {any} */ e) => {
      e?.stopPropagation?.();
      const opening = presetPopover.hidden;
      presetPopover.hidden = !opening;
      presetBtn.setAttribute("aria-expanded", String(opening));
      if (opening) void refreshMemoryStats();
    });
    presetPopover.addEventListener("click", (/** @type {any} */ e) => {
      e?.stopPropagation?.();
    });

    const nav = el(doc, "nav", {
      cls: "frame-sidebar",
      attrs: { "aria-label": "통합 워크스페이스 사이드바", "data-role": "frame-sidebar" },
    }, [head, profileDrawer, searchWrap, pinnedSection, sideModeBar, scroll, memoryBar, ctxMenuPortal]);

    const closeTabMenu = (rerender = true) => {
      if (openMenuTabId === null) return;
      openMenuTabId = null;
      openMenuAnchor = null;
      openMenuGroupOpen = false;
      if (rerender) renderLists({ forceTabs: true });
    };

    if (typeof scroll.addEventListener === "function") {
      scroll.addEventListener("scroll", () => {
        if (openMenuTabId !== null) closeTabMenu(true);
      });
    }

      if (typeof doc.addEventListener === "function") {
      doc.addEventListener("click", () => {
        closeTabMenu(true);
        if (!presetPopover.hidden) {
          presetPopover.hidden = true;
          presetBtn.setAttribute("aria-expanded", "false");
        }
      });
      doc.addEventListener("contextmenu", () => {
        closeTabMenu(true);
      });
      doc.addEventListener("keydown", (/** @type {any} */ event) => {
        if (!event) return;
        if (event.key === "Escape" && !presetPopover.hidden) {
          presetPopover.hidden = true;
          presetBtn.setAttribute("aria-expanded", "false");
          presetBtn.focus?.();
          return;
        }
        if (event.key === "Escape" && !profileDrawer.hidden) {
          profileDrawer.hidden = true;
          sideProfileBtn.setAttribute("aria-expanded", "false");
          sideProfileBtn.focus?.();
          return;
        }
        if (event.key === "Escape" && openMenuTabId !== null) {
          closeTabMenu(true);
        }
      });
    }

    /** @param {{ forceTabs?: boolean }} [opts] */
    function renderLists(opts) {
      const w = latestFrame && latestFrame.window;
      const isPrivate = !!(w && w.is_private === true);
      const isAppWin = !!(w && w.is_app_window === true);

      avatar.className = "frame-avatar" + (isPrivate ? " frame-avatar--private" : "");
      sideBrandTitle.textContent = isPrivate ? "비공개" : "나루";
      profileName.textContent = isPrivate ? "비공개 창" : "나루 워크스페이스";
      privateNotice.hidden = !isPrivate;
      workspaceSection.hidden = isPrivate || isAppWin;
      wsE2eeSyncRow.hidden = isPrivate || isAppWin;
      if (isPrivate || isAppWin) {
        workspaceSessions = [];
        workspacesOpen = false;
        editingWsId = null;
        pendingWsRenameFocusId = null;
        wsRenameComposing = false;
        wsPanel.hidden = true;
        wsToggleBtn.textContent = "열기";
        wsToggleBtn.setAttribute("aria-expanded", "false");
        closeWsConfirm(false);
        setWsStatus("");
        setChildren(wsListEl, []);
      }
      const searching = Boolean(searchQuery);
      const effectiveMode = (isPrivate || isAppWin) ? "tabs" : sideMode;
      sideModeBar.hidden = isPrivate || isAppWin;
      modeTabsBtn.className = "frame-side-mode-btn" + (effectiveMode === "tabs" ? " is-active" : "");
      modeTabsBtn.setAttribute("aria-selected", String(effectiveMode === "tabs"));
      modeTabsBtn.setAttribute("tabindex", effectiveMode === "tabs" ? "0" : "-1");
      modeChatsBtn.className = "frame-side-mode-btn" + (effectiveMode === "chats" ? " is-active" : "");
      modeChatsBtn.setAttribute("aria-selected", String(effectiveMode === "chats"));
      modeChatsBtn.setAttribute("tabindex", effectiveMode === "chats" ? "0" : "-1");
      chatSection.hidden = !w || isPrivate || (!searching && effectiveMode !== "chats");
      tabSection.hidden = !searching && effectiveMode === "chats";
      foot.hidden = isPrivate;
      memoryBar.hidden = isPrivate || isAppWin;
      const perm = w && w.pending_permission;
      const dlg = w && w.pending_dialog;
      if (perm) {
        const labels = Array.isArray(perm.labels) ? perm.labels.join(", ") : "권한";
        sideAlertCard.textContent = String(perm.display_origin || perm.origin || "사이트") + " · " + labels + " 권한 요청 중";
        sideAlertCard.hidden = false;
      } else if (dlg) {
        sideAlertCard.textContent = String(dlg.display_origin || "알림") + ": " + String(dlg.message || "");
        sideAlertCard.hidden = false;
      } else {
        sideAlertCard.hidden = true;
      }
      renderBookmarks();
      if (!bookmarkSection.hidden && effectiveMode === "chats" && !searching) {
        bookmarkSection.hidden = true;
      }

      // Conversations (normal window only)
      if (!chatSection.hidden) {
        const ws = latestState && latestState.ai && latestState.ai.workspace;
        const allChats = Array.isArray(ws && ws.conversations)
          ? ws.conversations.filter((c) => !c.archived)
          : [];
        const activeChatId = ws ? ws.active_id : null;
        const filteredChats = searchQuery
          ? allChats.filter((c) => String(c.title || "").toLowerCase().includes(searchQuery))
          : allChats;
        const recentCount = w.sidebar_recent_chats;
        const visibleChats = filteredChats.slice(0, recentCount === 3 || recentCount === 10 ? recentCount : 5);
        if (visibleChats.length === 0) {
          setChildren(chatList, [el(doc, "li", {
            cls: "frame-empty",
            text: searchQuery ? "일치하는 대화가 없습니다." : "아직 대화가 없습니다.",
            attrs: { "data-role": "frame-chats-empty" },
          })]);
        } else {
          setChildren(chatList, buildChatItemNodes(doc, visibleChats, activeChatId, {
            onSelectChat: (chat) => runChatCommandAndOpen(
              { type: "ai_select_conversation", id: chat.id },
              "대화를 열지 못했습니다."
            ),
          }));
        }
      } else {
        setChildren(chatList, []);
      }

      // Tabs
      const tabs = Array.isArray(w && w.tabs) ? w.tabs : [];
      tabCount.textContent = String(tabs.length);
      const sleepCount = typeof latestFrame?.sleeping_tabs === "number"
        ? latestFrame.sleeping_tabs
        : tabs.filter((t) => Boolean(t && t.sleeping)).length;
      sleepCountBadge.textContent = String(sleepCount);
      sleepCountBadge.setAttribute("aria-label", "절전 중인 탭 " + sleepCount + "개");
      sleepCountBadge.setAttribute("data-active", String(sleepCount > 0));
      if (openMenuTabId !== null && !tabs.some((t) => t.id === openMenuTabId)) {
        openMenuTabId = null;
        openMenuAnchor = null;
        openMenuGroupOpen = false;
      }
      if (editingTabId !== null && !tabs.some((t) => t.id === editingTabId)) {
        editingTabId = null;
        tabRenameComposing = false;
        tabRenameDraft = null;
        tabRenameError = "";
      }
      if (draggedTabId !== null && !tabs.some((t) => t.id === draggedTabId)) {
        draggedTabId = null;
      }

      const tabGroupsNow = Array.isArray(w && w.tab_groups) ? w.tab_groups : [];
      if (editingGroupId !== null && !tabGroupsNow.some((g) => g.id === editingGroupId)) {
        editingGroupId = null;
        groupRenameComposing = false;
        groupRenameDraft = null;
        groupRenameError = "";
      }

      const deferTabs = !(opts && opts.forceTabs)
        && (draggedTabId !== null || openMenuTabId !== null || editingTabId !== null || editingGroupId !== null);
      if (deferTabs) {
        pendingTabRender = true;
      } else {
        pendingTabRender = false;
        const filteredTabs = searchQuery
          ? tabs.filter((t) =>
              String(t.title || "").toLowerCase().includes(searchQuery) ||
              String(t.url || "").toLowerCase().includes(searchQuery))
          : tabs;
        const activeTabId = w ? w.active_tab_id : null;
        const splitTabId = w ? w.split_tab_id : null;
        const activeTab = tabs.find((t) => t.id === activeTabId);
        const currentPage = activeNaruPage(activeTab && activeTab.url);
        for (const [page, btn] of footButtons.entries()) {
          if (page === currentPage) btn.setAttribute("aria-current", "page");
          else btn.removeAttribute("aria-current");
        }

        const tabGroups = Array.isArray(w && w.tab_groups) ? w.tab_groups : [];
        const stopEv = (/** @type {any} */ ev) => {
          if (ev && typeof ev.stopPropagation === "function") ev.stopPropagation();
        };
        const openContextMenuForTab = (/** @type {number} */ targetTabId, /** @type {any} */ event, /** @type {"point" | "button"} */ mode) => {
          if (event && typeof event.preventDefault === "function") event.preventDefault();
          stopEv(event);
          if (mode === "button" && openMenuTabId === targetTabId) {
            closeTabMenu(true);
            return;
          }
          let x = 12;
          let y = 80;
          if (mode === "point" && event && Number.isFinite(event.clientX) && Number.isFinite(event.clientY)) {
            x = Math.round(event.clientX);
            y = Math.round(event.clientY);
          } else if (event && event.currentTarget && typeof event.currentTarget.getBoundingClientRect === "function") {
            const rect = event.currentTarget.getBoundingClientRect();
            x = Math.round(Math.max(8, (rect.right || 220) - 216));
            y = Math.round((rect.bottom || 80) + 4);
          }
          openMenuTabId = targetTabId;
          openMenuAnchor = { x, y };
          openMenuGroupOpen = false;
          renderLists({ forceTabs: true });
        };

        /** @type {any} */
        let focusTabRenameInput = null;
        /** @type {any} */
        let focusAfterTabRename = null;
        const createTabRenameEditor = (/** @type {any} */ tab) => {
          tabRenameComposing = false;
          const tabInput = el(doc, "input", {
            cls: "frame-inline-input",
            attrs: {
              type: "text",
              "aria-label": "새 탭 이름",
              placeholder: "비워두면 페이지 원래 제목 사용",
              maxlength: "80",
              "data-role": "frame-tab-rename-input",
              "data-tab-id": String(tab.id),
            },
          });
          tabInput.value = tabRenameDraft && tabRenameDraft.id === tab.id
            ? tabRenameDraft.value
            : String(tab.title || "");
          tabInput.disabled = tabRenameBusy;
          tabInput.addEventListener("compositionstart", () => { tabRenameComposing = true; });
          tabInput.addEventListener("compositionend", () => { tabRenameComposing = false; });
          tabInput.addEventListener("input", () => {
            tabRenameDraft = { id: tab.id, value: String(tabInput.value || "") };
            if (tabRenameError) tabRenameError = "";
          });
          const saveTabBtn = el(doc, "button", {
            cls: "frame-inline-btn",
            text: "저장",
            attrs: { type: "button", "data-role": "frame-tab-rename-save", "data-tab-id": String(tab.id) },
          });
          saveTabBtn.disabled = tabRenameBusy;
          const cancelTabBtn = el(doc, "button", {
            cls: "frame-inline-btn",
            text: "취소",
            attrs: { type: "button", "data-role": "frame-tab-rename-cancel", "data-tab-id": String(tab.id) },
          });
          cancelTabBtn.disabled = tabRenameBusy;
          const errEl = el(doc, "span", {
            cls: "frame-inline-error",
            text: tabRenameError,
            attrs: { role: "alert", "data-role": "frame-tab-rename-error", "data-tab-id": String(tab.id) },
          });
          errEl.hidden = !tabRenameError;
          const cancelRename = () => {
            if (tabRenameBusy) return;
            tabRenameComposing = false;
            tabRenameDraft = null;
            tabRenameError = "";
            editingTabId = null;
            pendingTabRenameFocusId = tab.id;
            renderLists({ forceTabs: true });
          };
          const submitRename = async () => {
            if (tabRenameBusy) return;
            const nextTitle = String(tabInput.value || "").trim();
            tabRenameComposing = false;
            tabRenameBusy = true;
            tabRenameError = "";
            errEl.textContent = "";
            errEl.hidden = true;
            tabRenameDraft = { id: tab.id, value: nextTitle };
            tabInput.disabled = true;
            saveTabBtn.disabled = true;
            cancelTabBtn.disabled = true;
            let res = null;
            try {
              res = await postAction({ action: "rename_tab", tab_id: tab.id, title: nextTitle }).catch(() => null);
            } finally {
              tabRenameBusy = false;
              tabInput.disabled = false;
              saveTabBtn.disabled = false;
              cancelTabBtn.disabled = false;
            }
            if (res && res.ok && (!res.json || res.json.ok !== false)) {
              tabRenameDraft = null;
              tabRenameError = "";
              editingTabId = null;
              pendingTabRenameFocusId = tab.id;
              if (res.json && res.json.window && latestFrame) {
                latestFrame = { ...latestFrame, window: res.json.window };
              }
              renderLists({ forceTabs: true });
            } else {
              tabRenameError = String((res && res.json && res.json.error) || "탭 이름을 변경하지 못했습니다.");
              errEl.textContent = tabRenameError;
              errEl.hidden = false;
              if (typeof tabInput.focus === "function") tabInput.focus();
            }
          };
          tabInput.addEventListener("keydown", (/** @type {any} */ ev) => {
            if (isImeKeyEvent(ev, tabRenameComposing)) return;
            if (ev && ev.key === "Enter") {
              if (typeof ev.preventDefault === "function") ev.preventDefault();
              return submitRename();
            } else if (ev && ev.key === "Escape") {
              if (typeof ev.preventDefault === "function") ev.preventDefault();
              stopEv(ev);
              cancelRename();
            }
          });
          saveTabBtn.addEventListener("click", () => submitRename());
          cancelTabBtn.addEventListener("click", () => cancelRename());
          focusTabRenameInput = tabInput;
          return el(doc, "div", { cls: "frame-tab-rename-row", attrs: { "data-role": "frame-tab-rename-row" } }, [
            tabInput, saveTabBtn, cancelTabBtn, errEl,
          ]);
        };

        // Keep live pinned tabs identifiable even when several use the same favicon.
        const pinnedTabs = filteredTabs.filter((t) => t.pinned === true);
        const unpinnedTabs = filteredTabs.filter((t) => t.pinned !== true);
        const editingPinnedTab = pinnedTabs.find((t) => t.id === editingTabId) || null;
        if (pinnedTabs.length > 0) {
          pinnedSection.hidden = false;
          pinnedCount.textContent = String(pinnedTabs.length);
          if (editingPinnedTab || searchQuery) pinnedDisclosure.open = true;
          const pinnedNodes = pinnedTabs.map((tab) => {
            const fullIdx = tabs.findIndex((t) => t.id === tab.id);
            const isCurrent = tab.id === activeTabId;
            const isSplit = tab.id === splitTabId;
            const tabTitle = String(tab.title || "새 탭");
            const favSrc = isPrivate ? "" : safeFaviconSrc(tab.favicon_url);
            const glyphChar = Array.from(tabTitle.trim())[0]?.toUpperCase() || "N";
            const glyphEl = el(doc, "span", { cls: "frame-pinned-glyph", text: glyphChar });
            /** @type {any[]} */
            const tileKids = [];
            if (favSrc) {
              const favImg = el(doc, "img", {
                cls: "frame-pinned-favicon",
                attrs: { src: favSrc, alt: "", referrerpolicy: "no-referrer", "data-role": "frame-tab-favicon" },
              });
              glyphEl.hidden = true;
              favImg.addEventListener("error", () => {
                favImg.hidden = true;
                glyphEl.hidden = false;
              });
              tileKids.push(favImg, glyphEl);
            } else {
              tileKids.push(glyphEl);
            }
            tileKids.push(el(doc, "span", { cls: "frame-item-label", text: tabTitle }));
            if (tab.loading || tab.muted || isSplit) {
              const metaKids = [];
              if (tab.loading) metaKids.push(el(doc, "span", { cls: "frame-tab-dot frame-tab-dot--loading" }));
              if (tab.muted) metaKids.push(icon(doc, "mute", 10));
              if (isSplit) metaKids.push(el(doc, "span", { cls: "frame-tab-badge", text: "분할" }));
              tileKids.push(el(doc, "span", { cls: "frame-pinned-meta" }, metaKids));
            }
            const tile = el(doc, "button", {
              cls: "frame-pinned-tile"
                + (isCurrent ? " is-active" : "")
                + (isSplit ? " is-split" : ""),
              attrs: {
                type: "button",
                draggable: "true",
                "aria-label": tabTitle,
                title: tabTitle + (tab.url ? "\n" + tab.url : ""),
                "data-role": "frame-pinned-tab",
                "data-tab-id": String(tab.id),
                "data-pinned-tab-id": String(tab.id),
                ...(isCurrent ? { "aria-current": "true" } : {}),
              },
            }, tileKids);
            if (pendingTabRenameFocusId === tab.id) focusAfterTabRename = tile;
            tile.addEventListener("click", () => {
              closeTabMenu(false);
              void postAction({ action: "activate_tab", tab_id: tab.id });
            });
            tile.addEventListener("contextmenu", (event) => openContextMenuForTab(tab.id, event, "point"));
            tile.addEventListener("dragstart", () => { draggedTabId = tab.id; });
            tile.addEventListener("dragover", (ev) => { ev.preventDefault(); });
            tile.addEventListener("drop", (ev) => {
              ev.preventDefault();
              if (draggedTabId !== null && draggedTabId !== tab.id && fullIdx >= 0) {
                void postAction({ action: "move_tab", tab_id: draggedTabId, to_index: fullIdx });
              }
              draggedTabId = null;
              if (pendingTabRender) renderLists({ forceTabs: true });
            });
            tile.addEventListener("dragend", () => {
              draggedTabId = null;
              if (pendingTabRender) renderLists({ forceTabs: true });
            });
            return tile;
          });
          setChildren(pinnedGrid, pinnedNodes);
          if (editingPinnedTab) {
            pinnedRenameHost.hidden = false;
            setChildren(pinnedRenameHost, [createTabRenameEditor(editingPinnedTab)]);
          } else {
            pinnedRenameHost.hidden = true;
            setChildren(pinnedRenameHost, []);
          }
        } else {
          pinnedSection.hidden = true;
          pinnedRenameHost.hidden = true;
          setChildren(pinnedGrid, []);
          setChildren(pinnedRenameHost, []);
        }

        const buildTabRow = (/** @type {any} */ tab, /** @type {boolean} */ inGroup) => {
          const fullIdx = tabs.findIndex((t) => t.id === tab.id);
          const isCurrent = tab.id === activeTabId;
          const isSplit = tab.id === splitTabId;
          if (editingTabId === tab.id) {
            return el(doc, "li", {
              cls: "frame-item-row"
                + (isCurrent ? " is-active" : "")
                + (isSplit ? " is-split" : "")
                + (inGroup ? " is-grouped" : ""),
              attrs: { "data-tab-id": String(tab.id) },
            }, [createTabRenameEditor(tab)]);
          }
          const favSrc = isPrivate ? "" : safeFaviconSrc(tab.favicon_url);
          const fallbackIcon = el(doc, "span", { cls: "frame-tab-fallback-icon" }, [
            icon(doc, tab.is_naru ? "sparkle" : "globe", 13),
          ]);
          /** @type {any[]} */
          const rowChildren = [];
          if (tab.loading) {
            rowChildren.push(el(doc, "span", { cls: "frame-tab-dot frame-tab-dot--loading" }));
          } else if (favSrc) {
            const favImg = el(doc, "img", {
              cls: "frame-tab-favicon",
              attrs: { src: favSrc, alt: "", referrerpolicy: "no-referrer", "data-role": "frame-tab-favicon" },
            });
            fallbackIcon.hidden = true;
            favImg.addEventListener("error", () => {
              favImg.hidden = true;
              fallbackIcon.hidden = false;
            });
            rowChildren.push(favImg, fallbackIcon);
          } else {
            rowChildren.push(fallbackIcon);
          }
          rowChildren.push(el(doc, "span", { cls: "frame-item-label", text: tab.title || "새 탭" }));
          if (tab.group_id === "naru-agent") {
            rowChildren.push(el(doc, "span", { cls: "frame-tab-badge frame-tab-badge--agent", text: "AI", attrs: { "data-role": "frame-tab-agent" } }));
          }
          if (tab.sleeping) rowChildren.push(el(doc, "span", { cls: "frame-tab-badge", text: "절전", attrs: { "data-role": "frame-tab-sleeping" } }));
          if (tab.muted) rowChildren.push(icon(doc, "mute", 11));
          if (isSplit) rowChildren.push(el(doc, "span", { cls: "frame-tab-badge", text: "분할" }));

          const tabTitle = String(tab.title || "새 탭");
          const btn = el(doc, "button", {
            cls: "frame-item-btn",
            attrs: {
              type: "button",
              title: tabTitle + (tab.url ? "\n" + tab.url : ""),
              ...(isCurrent ? { "aria-current": "true" } : {}),
            },
          }, rowChildren);
          if (pendingTabRenameFocusId === tab.id) focusAfterTabRename = btn;
          btn.addEventListener("click", () => {
            closeTabMenu(false);
            void postAction({ action: "activate_tab", tab_id: tab.id });
          });

          const moreBtn = el(doc, "button", {
            cls: "frame-tab-action-btn",
            attrs: {
              type: "button",
              "aria-label": `${tabTitle} 탭 작업`,
              "aria-haspopup": "menu",
              "aria-expanded": String(openMenuTabId === tab.id),
              title: "탭 관리",
              "data-role": "frame-tab-menu-btn",
            },
          }, [icon(doc, "more", 12)]);
          moreBtn.addEventListener("click", (event) => openContextMenuForTab(tab.id, event, "button"));

          const closeBtn = el(doc, "button", {
            cls: "frame-tab-close",
            attrs: { type: "button", "aria-label": `${tabTitle} 닫기`, title: "탭 닫기", "data-role": "frame-tab-close" },
          }, [icon(doc, "close", 12)]);
          closeBtn.addEventListener("click", (event) => {
            stopEv(event);
            const visibleRows = Array.from(tabList.children).filter((row) => row.getAttribute("data-tab-id") !== null);
            const curIdx = visibleRows.findIndex((row) => row.getAttribute("data-tab-id") === String(tab.id));
            pendingTabFocusRestore = { closedTabId: tab.id, index: curIdx >= 0 ? curIdx : 0 };
            closeTabMenu(false);
            return postAction({ action: "close_tab", tab_id: tab.id });
          });

          const li = el(doc, "li", {
            cls: "frame-item-row"
              + (isCurrent ? " is-active" : "")
              + (isSplit ? " is-split" : "")
              + (inGroup ? " is-grouped" : ""),
            attrs: { draggable: "true", "data-tab-id": String(tab.id) },
          }, [btn, moreBtn, closeBtn]);
          li.addEventListener("contextmenu", (event) => openContextMenuForTab(tab.id, event, "point"));
          li.addEventListener("auxclick", (/** @type {any} */ ev) => {
            if (ev && ev.button === 1 && !tab.pinned) {
              if (typeof ev.preventDefault === "function") ev.preventDefault();
              stopEv(ev);
              closeTabMenu(false);
              void postAction({ action: "close_tab", tab_id: tab.id });
            }
          });
          li.addEventListener("dragstart", () => { draggedTabId = tab.id; });
          li.addEventListener("dragover", (ev) => { ev.preventDefault(); });
          li.addEventListener("drop", (ev) => {
            ev.preventDefault();
            if (draggedTabId !== null && draggedTabId !== tab.id && fullIdx >= 0) {
              void postAction({ action: "move_tab", tab_id: draggedTabId, to_index: fullIdx });
            }
            draggedTabId = null;
            if (pendingTabRender) {
              renderLists({ forceTabs: true });
            }
          });
          li.addEventListener("dragend", () => {
            draggedTabId = null;
            if (pendingTabRender) {
              renderLists({ forceTabs: true });
            }
          });
          return li;
        };

        /** @type {any[]} */
        const tabNodes = [];
        /** @type {any} */
        let focusGroupRenameInput = null;
        /** @type {any} */
        let focusGroupRenameBtn = null;
        if (!searchQuery && tabGroups.length > 0) {
          const groupHeaders = new Map();
          for (const grp of tabGroups) {
            const members = unpinnedTabs.filter((t) => t.group_id === grp.id);
            let header;
            const safeColor = GROUP_COLORS.includes(grp.color) ? grp.color : "slate";
            const grpTitle = String(grp.title || "그룹");
            if (editingGroupId === grp.id) {
              groupRenameComposing = false;
              const groupInput = el(doc, "input", {
                cls: "frame-inline-input",
                attrs: {
                  type: "text",
                  "aria-label": "탭 그룹 이름",
                  maxlength: "40",
                  "data-role": "frame-group-rename-input",
                  "data-group-id": grp.id,
                },
              });
              groupInput.value = groupRenameDraft && groupRenameDraft.id === grp.id
                ? groupRenameDraft.value
                : String(grp.title || "");
              groupInput.disabled = groupRenameBusy;
              groupInput.addEventListener("compositionstart", () => { groupRenameComposing = true; });
              groupInput.addEventListener("compositionend", () => { groupRenameComposing = false; });
              groupInput.addEventListener("input", () => {
                groupRenameDraft = { id: grp.id, value: String(groupInput.value || "") };
                if (groupRenameError) groupRenameError = "";
              });
              const saveGroupBtn = el(doc, "button", {
                cls: "frame-inline-btn",
                text: "저장",
                attrs: { type: "button", "data-role": "frame-group-rename-save", "data-group-id": grp.id },
              });
              saveGroupBtn.disabled = groupRenameBusy;
              const cancelGroupBtn = el(doc, "button", {
                cls: "frame-inline-btn",
                text: "취소",
                attrs: { type: "button", "data-role": "frame-group-rename-cancel", "data-group-id": grp.id },
              });
              cancelGroupBtn.disabled = groupRenameBusy;
              const groupRenameErrEl = el(doc, "span", {
                cls: "frame-inline-error",
                text: groupRenameError,
                attrs: { role: "alert", "data-role": "frame-group-rename-error", "data-group-id": grp.id },
              });
              groupRenameErrEl.hidden = !groupRenameError;
              const submitGroupRename = async () => {
                if (groupRenameBusy) return;
                const nextTitle = String(groupInput.value || "").trim();
                if (!nextTitle) {
                  groupRenameError = "그룹 이름을 입력해 주세요.";
                  groupRenameErrEl.textContent = groupRenameError;
                  groupRenameErrEl.hidden = false;
                  if (typeof groupInput.focus === "function") groupInput.focus();
                  return;
                }
                groupRenameComposing = false;
                groupRenameBusy = true;
                groupRenameError = "";
                groupRenameErrEl.textContent = "";
                groupRenameErrEl.hidden = true;
                groupRenameDraft = { id: grp.id, value: nextTitle };
                groupInput.disabled = true;
                saveGroupBtn.disabled = true;
                cancelGroupBtn.disabled = true;
                let res = null;
                try {
                  res = await postAction({ action: "update_tab_group", group_id: grp.id, title: nextTitle }).catch(() => null);
                } finally {
                  groupRenameBusy = false;
                  groupInput.disabled = false;
                  saveGroupBtn.disabled = false;
                  cancelGroupBtn.disabled = false;
                }
                if (res && res.ok && (!res.json || res.json.ok !== false)) {
                  groupRenameDraft = null;
                  groupRenameError = "";
                  editingGroupId = null;
                  pendingGroupRenameFocusId = grp.id;
                  if (res.json && res.json.window && latestFrame) {
                    latestFrame = { ...latestFrame, window: res.json.window };
                  }
                  renderLists({ forceTabs: true });
                } else {
                  groupRenameError = String((res && res.json && res.json.error) || "그룹 이름을 변경하지 못했습니다.");
                  groupRenameErrEl.textContent = groupRenameError;
                  groupRenameErrEl.hidden = false;
                  if (typeof groupInput.focus === "function") groupInput.focus();
                }
              };
              const cancelGroupRename = () => {
                if (groupRenameBusy) return;
                groupRenameComposing = false;
                groupRenameDraft = null;
                groupRenameError = "";
                editingGroupId = null;
                pendingGroupRenameFocusId = grp.id;
                renderLists({ forceTabs: true });
              };
              groupInput.addEventListener("keydown", (/** @type {any} */ ev) => {
                if (isImeKeyEvent(ev, groupRenameComposing)) return;
                if (ev && ev.key === "Enter") {
                  if (typeof ev.preventDefault === "function") ev.preventDefault();
                  return submitGroupRename();
                } else if (ev && ev.key === "Escape") {
                  if (typeof ev.preventDefault === "function") ev.preventDefault();
                  if (typeof ev.stopPropagation === "function") ev.stopPropagation();
                  cancelGroupRename();
                }
              });
              saveGroupBtn.addEventListener("click", () => submitGroupRename());
              cancelGroupBtn.addEventListener("click", () => cancelGroupRename());
              focusGroupRenameInput = groupInput;
              header = el(doc, "li", {
                cls: "frame-tab-group frame-group--" + safeColor,
                attrs: { "data-role": "frame-tab-group", "data-group-id": grp.id },
              }, [el(doc, "div", { cls: "frame-group-rename-row" }, [groupInput, saveGroupBtn, cancelGroupBtn, groupRenameErrEl])]);
            } else {
              const collapseGroupBtn = el(doc, "button", {
                cls: "frame-group-toggle",
                attrs: { type: "button", "aria-expanded": String(!grp.collapsed), "data-role": "frame-group-collapse" },
              }, [
                el(doc, "span", { text: grp.collapsed ? "▸" : "▾" }),
                el(doc, "span", { cls: "frame-group-title", text: grpTitle + " (" + String(members.length) + ")" }),
              ]);
              collapseGroupBtn.addEventListener("click", () => {
                void postAction({ action: "update_tab_group", group_id: grp.id, collapsed: !grp.collapsed });
              });
              const renameGroupBtn = el(doc, "button", {
                cls: "frame-mini-btn",
                text: "이름",
                attrs: { type: "button", title: "그룹 이름 변경", "aria-label": `${grpTitle} 그룹 이름 변경`, "data-role": "frame-group-rename", "data-group-id": grp.id },
              });
              if (pendingGroupRenameFocusId === grp.id) focusGroupRenameBtn = renameGroupBtn;
              renameGroupBtn.addEventListener("click", () => {
                if (groupRenameBusy) return;
                groupRenameError = "";
                groupRenameDraft = { id: grp.id, value: String(grp.title || "") };
                editingGroupId = grp.id;
                renderLists({ forceTabs: true });
              });
              const colorGroupBtn = el(doc, "button", {
                cls: "frame-mini-btn",
                text: "●",
                attrs: { type: "button", title: "그룹 색상 변경", "data-role": "frame-group-color" },
              });
              colorGroupBtn.addEventListener("click", () => {
                const curIdx = GROUP_COLORS.indexOf(safeColor);
                const nextColor = GROUP_COLORS[(curIdx + 1) % GROUP_COLORS.length];
                void postAction({ action: "update_tab_group", group_id: grp.id, color: nextColor });
              });
              const deleteGroupBtn = el(doc, "button", {
                cls: "frame-mini-btn",
                attrs: { type: "button", title: "그룹 해제", "aria-label": "그룹 해제", "data-role": "frame-group-delete" },
              }, [icon(doc, "win-close", 10)]);
              deleteGroupBtn.addEventListener("click", () => {
                void postAction({ action: "delete_tab_group", group_id: grp.id, close_tabs: false });
              });
              header = el(doc, "li", {
                cls: "frame-tab-group frame-group--" + safeColor,
                attrs: { "data-role": "frame-tab-group", "data-group-id": grp.id },
              }, [collapseGroupBtn, renameGroupBtn, colorGroupBtn, deleteGroupBtn]);
            }
            if (members.length > 0) groupHeaders.set(grp.id, { header, collapsed: grp.collapsed });
            else tabNodes.push(header);
          }
          const renderedGroups = new Set();
          // A group header precedes its first tab. Tab rows follow the host even if members are interleaved.
          for (const tab of unpinnedTabs) {
            const group = groupHeaders.get(tab.group_id);
            if (group && !renderedGroups.has(tab.group_id)) {
              tabNodes.push(group.header);
              renderedGroups.add(tab.group_id);
            }
            if (!group?.collapsed) tabNodes.push(buildTabRow(tab, Boolean(group)));
          }
        } else {
          for (const t of unpinnedTabs) {
            tabNodes.push(buildTabRow(t, false));
          }
        }
        setChildren(tabList, tabNodes);

        // The target title stays separate from the commands, including on a background tab.
        const menuTab = openMenuTabId !== null ? tabs.find((t) => t.id === openMenuTabId) : null;
        if (menuTab) {
          const menuFullIdx = tabs.findIndex((t) => t.id === menuTab.id);
          const menuIsCurrent = menuTab.id === activeTabId;
          const menuIsSplit = menuTab.id === splitTabId;
          const otherUnpinnedCount = tabs.filter((t) => t.id !== menuTab.id && !t.pinned).length;
          const belowUnpinnedCount = menuFullIdx >= 0
            ? tabs.slice(menuFullIdx + 1).filter((t) => !t.pinned).length
            : 0;
          const rawUrl = String(menuTab.url || "").trim();
          const hasUrl = Boolean(rawUrl);

          const targetTitle = String(menuTab.title || "새 탭");
          const quickActions = el(doc, "div", {
            cls: "frame-ctx-quick", attrs: { role: "group", "aria-label": "빠른 작업", "data-role": "frame-tab-quick" },
          });
          /** @type {any[]} */
          const menuItems = [
            el(doc, "div", { cls: "frame-ctx-target", text: targetTitle,
              attrs: { title: targetTitle, "aria-hidden": "true", "data-role": "frame-tab-menu-title" } }),
            quickActions,
          ];
          const addSep = () => {
            menuItems.push(el(doc, "div", { cls: "frame-ctx-sep", attrs: { role: "separator" } }));
          };
          const addAction = (
            /** @type {string} */ label,
            /** @type {string} */ role,
            /** @type {() => any} */ onRun,
            /** @type {{ kbd?: string, disabled?: boolean, danger?: boolean, iconName?: string, quick?: boolean }} */ itemOpts = {},
          ) => {
            /** @type {any[]} */
            const kids = [];
            if (itemOpts.iconName) kids.push(icon(doc, itemOpts.iconName, 13));
            kids.push(el(doc, "span", { cls: "frame-ctx-label", text: label }));
            if (itemOpts.kbd) kids.push(el(doc, "span", { cls: "frame-ctx-kbd", text: itemOpts.kbd }));
            const itemBtn = el(doc, "button", {
              cls: "frame-ctx-item" + (itemOpts.danger ? " frame-ctx-item--danger" : ""),
              attrs: { type: "button", role: "menuitem", "data-role": role },
            }, kids);
            if (itemOpts.disabled) itemBtn.disabled = true;
            itemBtn.addEventListener("click", (ev) => {
              stopEv(ev);
              if (itemBtn.disabled) return;
              return onRun();
            });
            if (itemOpts.quick) quickActions.appendChild(itemBtn);
            else menuItems.push(itemBtn);
            return itemBtn;
          };
          const runAndClose = (/** @type {any} */ payload) => {
            closeTabMenu(false);
            const req = postAction(payload);
            renderLists({ forceTabs: true });
            return req;
          };

          addAction("아래에 새 탭", "tab-op-new-below", () => runAndClose({
            action: "create_tab",
            url: "",
            activate: true,
            after_tab_id: menuTab.id,
          }));
          if (menuIsCurrent && w?.mediaWindowSupported && !w.inlineMediaActive && !isPrivate && !w.is_app_window &&
              !w.readerActive && !menuTab.sleeping && /^https?:\/\//i.test(rawUrl)) {
            if (w.inlineMediaActive === false) {
              const inline = addAction("이 탭에서 영상 모드 켜기", "tab-op-inline-media", () =>
                runAndClose({ action: "use_tab_media", tab_id: menuTab.id }), { iconName: "video" });
              inline.title = "새 창을 열지 않고 이 탭에서 WebView2를 사용합니다. 별도로 로그인해야 할 수 있습니다.";
            }
            const openVideo = addAction("영상 창에서 열기", "tab-op-media", () =>
              runAndClose({ action: "open_media_window", tab_id: menuTab.id }), { iconName: "video" });
            openVideo.title = "현재 페이지를 WebView2에서 엽니다. 로그인이 별도로 필요할 수 있습니다.";
          }
          addAction(
            menuIsSplit
              ? "분할 보기 닫기"
              : menuIsCurrent
                ? "분할 보기 열기"
                : "현재 탭과 분할 보기",
            "tab-op-split",
            () => runAndClose(
              menuIsSplit
                ? { action: "close_split" }
                : menuIsCurrent
                  ? { action: "toggle_split" }
                  : { action: "set_split_tab", tab_id: menuTab.id }
            ),
            { iconName: "split" }
          );
          if (!menuTab.pinned) {
            if (menuTab.group_id) {
              addAction("그룹에서 빼기", "tab-op-ungroup", () => runAndClose({
                action: "assign_tab_group",
                tab_id: menuTab.id,
                group_id: null,
              }));
            } else {
              const grpBtn = addAction(
                openMenuGroupOpen ? "그룹에 탭 추가 ▾" : "그룹에 탭 추가 ▸",
                "tab-op-group-toggle",
                () => {
                  openMenuGroupOpen = !openMenuGroupOpen;
                  renderLists({ forceTabs: true });
                },
                {}
              );
              grpBtn.setAttribute("aria-expanded", String(openMenuGroupOpen));
              if (openMenuGroupOpen) {
                /** @type {any[]} */
                const subKids = [];
                for (const g of tabGroups) {
                  const gColor = GROUP_COLORS.includes(g.color) ? g.color : "slate";
                  const subBtn = el(doc, "button", {
                    cls: "frame-ctx-sub-item",
                    attrs: { type: "button", role: "menuitem", "data-role": "tab-op-group" },
                  }, [
                    el(doc, "span", { cls: "frame-ctx-dot frame-group--" + gColor }),
                    el(doc, "span", { cls: "frame-ctx-label", text: String(g.title || "그룹") }),
                  ]);
                  subBtn.addEventListener("click", (ev) => {
                    stopEv(ev);
                    return runAndClose({ action: "assign_tab_group", tab_id: menuTab.id, group_id: g.id });
                  });
                  subKids.push(subBtn);
                }
                const newGrpSubBtn = el(doc, "button", {
                  cls: "frame-ctx-sub-item",
                  attrs: { type: "button", role: "menuitem", "data-role": "tab-op-new-group" },
                }, [
                  icon(doc, "plus", 12),
                  el(doc, "span", { cls: "frame-ctx-label", text: "새 그룹 만들기" }),
                ]);
                newGrpSubBtn.addEventListener("click", (ev) => {
                  stopEv(ev);
                  const color = GROUP_COLORS[tabGroups.length % GROUP_COLORS.length];
                  const title = "그룹 " + String(tabGroups.length + 1);
                  return runAndClose({ action: "create_tab_group", title, color, tab_ids: [menuTab.id] });
                });
                subKids.push(newGrpSubBtn);
                menuItems.push(el(doc, "div", { cls: "frame-ctx-sub", attrs: { "data-role": "frame-ctx-group-sub" } }, subKids));
              }
            }
          }
          addAction("탭을 새 창으로 이동", "tab-op-detach", () => runAndClose({
            action: "detach_tab",
            tab_id: menuTab.id,
          }), { disabled: tabs.length <= 1 });
          addAction("다른 창으로 합치기", "tab-op-merge", () => runAndClose({
            action: "merge_tab",
            tab_id: menuTab.id,
          }));
          if (menuFullIdx > 0) {
            addAction("위로 이동", "tab-op-up", () => runAndClose({
              action: "move_tab",
              tab_id: menuTab.id,
              to_index: menuFullIdx - 1,
            }));
          }

          addSep();
          addAction("새로고침", "tab-op-reload", () => runAndClose({
            action: "reload_tab",
            tab_id: menuTab.id,
          }), { kbd: "Ctrl+R" });
          addAction("탭 복제", "tab-op-duplicate", () => runAndClose({
            action: "duplicate_tab",
            tab_id: menuTab.id,
          }), { quick: true, iconName: "open-tab" });
          addAction("주소 복사", "tab-op-copy-url", () => {
            try {
              const clip = r.navigator && r.navigator.clipboard;
              if (clip && typeof clip.writeText === "function" && hasUrl) {
                void Promise.resolve(clip.writeText(rawUrl)).catch(() => {});
              }
            } catch { /* clipboard unavailable */ }
            closeTabMenu(true);
          }, { disabled: !hasUrl, quick: true, iconName: "copy" });
          addAction("이름 바꾸기", "tab-op-rename", () => {
            closeTabMenu(false);
            tabRenameError = "";
            tabRenameDraft = { id: menuTab.id, value: String(menuTab.title || "") };
            editingTabId = menuTab.id;
            renderLists({ forceTabs: true });
          });
          addAction(menuTab.pinned ? "고정 해제" : "고정", "tab-op-pin", () => runAndClose({
            action: "pin_tab",
            tab_id: menuTab.id,
            pinned: !menuTab.pinned,
          }), { quick: true, iconName: "pin" });
          addAction(menuTab.muted ? "음소거 해제" : "사이트 음소거", "tab-op-mute", () => runAndClose({
            action: "mute_tab",
            tab_id: menuTab.id,
            muted: !menuTab.muted,
          }));
          if (!menuIsCurrent && !menuTab.pinned) {
            addAction(
              menuTab.sleeping ? "깨우기" : "절전",
              menuTab.sleeping ? "tab-op-wake" : "tab-op-sleep",
              () => runAndClose({
                action: menuTab.sleeping ? "wake_tab" : "sleep_tab",
                tab_id: menuTab.id,
              })
            );
          }

          if (!isPrivate) {
            addSep();
            const bmLabel = (
              String(menuTab.title || "").trim()
              || rawUrl.replace(/^https?:\/\/(www\.)?/, "").split("/")[0]
              || "북마크"
            ).slice(0, 18);
            addAction("북마크에 추가", "tab-op-bookmark", () => runAndClose({
              action: "add_bookmark",
              label: bmLabel,
              url: rawUrl,
            }), { disabled: !hasUrl, iconName: "star" });
          }

          addSep();
          addAction("닫기", "tab-op-close", () => runAndClose({
            action: "close_tab",
            tab_id: menuTab.id,
          }), { kbd: "Ctrl+W", danger: true });
          addAction("다른 탭 닫기", "tab-op-close-others", () => runAndClose({
            action: "close_other_tabs",
            tab_id: menuTab.id,
          }), { disabled: otherUnpinnedCount === 0 });
          addAction("아래 탭 닫기", "tab-op-close-below", () => runAndClose({
            action: "close_tabs_below",
            tab_id: menuTab.id,
          }), { disabled: belowUnpinnedCount === 0 });

          const ctxMenu = el(doc, "div", {
            cls: "frame-ctx-menu",
            attrs: { role: "menu", "aria-label": targetTitle + " 탭 메뉴", "data-role": "frame-tab-menu" },
          }, menuItems);
          ctxMenu.addEventListener("click", stopEv);
          ctxMenu.addEventListener("contextmenu", (ev) => {
            if (ev && typeof ev.preventDefault === "function") ev.preventDefault();
            stopEv(ev);
          });
          setChildren(ctxMenuPortal, [ctxMenu]);
          if (ctxMenu.style) {
            const winW = typeof win.innerWidth === "number" && win.innerWidth > 0 ? win.innerWidth : 272;
            const winH = typeof win.innerHeight === "number" && win.innerHeight > 0 ? win.innerHeight : 760;
            // A bounding rect includes the entry animation's scale. Clamp using the final layout box.
            const menuW = ctxMenu.offsetWidth || Math.min(244, winW - 12);
            const menuH = ctxMenu.offsetHeight || Math.min(420, winH - 12);
            const ax = openMenuAnchor ? openMenuAnchor.x : 12;
            const ay = openMenuAnchor ? openMenuAnchor.y : 80;
            const clampedX = Math.max(6, Math.min(ax, Math.max(6, winW - menuW - 6)));
            const clampedY = Math.max(6, Math.min(ay, Math.max(6, winH - menuH - 6)));
            ctxMenu.style.left = `${clampedX}px`;
            ctxMenu.style.top = `${clampedY}px`;
          }
        } else {
          setChildren(ctxMenuPortal, []);
        }

        if (focusTabRenameInput) {
          if (typeof focusTabRenameInput.focus === "function") focusTabRenameInput.focus();
          if (typeof focusTabRenameInput.select === "function") focusTabRenameInput.select();
        } else if (pendingTabRenameFocusId !== null) {
          if (focusAfterTabRename && typeof focusAfterTabRename.focus === "function") focusAfterTabRename.focus();
          pendingTabRenameFocusId = null;
        }
        if (focusGroupRenameInput) {
          if (typeof focusGroupRenameInput.focus === "function") focusGroupRenameInput.focus();
          if (typeof focusGroupRenameInput.select === "function") focusGroupRenameInput.select();
        } else if (pendingGroupRenameFocusId !== null) {
          if (focusGroupRenameBtn && typeof focusGroupRenameBtn.focus === "function") focusGroupRenameBtn.focus();
          pendingGroupRenameFocusId = null;
        }
        const focusRestore = pendingTabFocusRestore;
        if (focusRestore && !tabs.some((t) => t.id === focusRestore.closedTabId)) {
          const restoreIdx = focusRestore.index;
          pendingTabFocusRestore = null;
          const remainingBtns = Array.from(tabList.children || [])
            .map((li) => Array.from(li.children || []).find((k) => k && k.className && String(k.className).includes("frame-item-btn")))
            .filter(Boolean);
          const nextBtn = remainingBtns.length > 0
            ? remainingBtns[Math.min(restoreIdx, remainingBtns.length - 1)]
            : newTabBtn;
          if (nextBtn && typeof nextBtn.focus === "function") nextBtn.focus();
        }
      }

      // Recently closed tabs (normal window only)
      const closedTabs = !isPrivate && Array.isArray(w && w.closed_tabs) ? w.closed_tabs : [];
      closedSection.hidden = closedTabs.length === 0 || (!searching && effectiveMode === "chats");
      closedCountEl.textContent = "최근 닫은 탭 (" + String(closedTabs.length) + ")";
      if (closedTabs.length > 0) {
        setChildren(closedList, buildClosedTabNodes(doc, closedTabs, {
          onReopen: (index) => { void postAction({ action: "reopen_closed_index", index }); },
        }));
      } else {
        setChildren(closedList, []);
      }

      if (!searching && effectiveMode === "chats") {
        pinnedSection.hidden = true;
        bookmarkSection.hidden = true;
      }
      syncAiStateDemand();
    }

    /** @param {any} data */
    function renderFrame(data) {
      latestFrame = data;
      renderLists();
    }

    /** @param {any} state */
    function renderAiState(state) {
      latestState = state;
      renderLists();
    }

    return { el: nav, renderFrame, renderAiState };
  }

  function aiStateSignature(json) {
    const ws = json && json.ai && json.ai.workspace;
    const convs = Array.isArray(ws && ws.conversations) ? ws.conversations : [];
    const activeId = (ws && ws.active_id) || "";
    const running = Boolean(json && json.ai && json.ai.running);
    const items = convs.map((c) => [c.id, c.title, c.archived ? 1 : 0, c.updated_at || ""]);
    return JSON.stringify([activeId, running, items]);
  }

  function boot() {
    const doc = r.document;
    const win = r.window;
    if (!doc || !win) return;
    const mount = doc.getElementById("frame-root");
    if (!mount) return;
    const params = new URLSearchParams(win.location.search || "");
    const pane = params.get("pane") || "topbar";
    const isPrivatePane = params.get("private") === "1";
    const winIdRaw = Number(params.get("win") || "0");
    const winId = Number.isInteger(winIdRaw) && winIdRaw > 0 ? winIdRaw : undefined;
    const frameQuery = pane === "sidebar" ? "/v1/frame?pane=sidebar" : "/v1/frame";

    const forcePrivateDark = () => {
      if (!isPrivatePane) return;
      if (
        doc.documentElement
        && typeof doc.documentElement.getAttribute === "function"
        && doc.documentElement.getAttribute("data-theme") !== "dark"
      ) {
        doc.documentElement.setAttribute("data-theme", "dark");
      }
      if (typeof doc.querySelector === "function") {
        const darkLink = doc.querySelector("link[data-dark-palette]");
        if (darkLink && darkLink.media !== "all") darkLink.media = "all";
      }
    };
    forcePrivateDark();

    let lastDark = null;
    function syncThemeToHost() {
      if (isPrivatePane) {
        forcePrivateDark();
        return;
      }
      const dark = isDarkActive(doc, win);
      if (dark === lastDark) return;
      lastDark = dark;
      void apiCall("POST", "/v1/frame", { window_id: winId, action: "set_theme", dark }).catch(() => {});
    }
    syncThemeToHost();
    const mql = win.matchMedia && win.matchMedia("(prefers-color-scheme: dark)");
    if (mql && typeof mql.addEventListener === "function") {
      mql.addEventListener("change", syncThemeToHost);
    }
    if (typeof win.addEventListener === "function") {
      win.addEventListener("storage", syncThemeToHost);
      win.addEventListener("pageshow", syncThemeToHost);
    }
    if (!isPrivatePane && typeof MutationObserver === "function") {
      new MutationObserver(syncThemeToHost).observe(doc.documentElement, {
        attributes: true,
        attributeFilter: ["data-theme"],
      });
    }

    let lastRev = 0;
    let lastVaultSig = "";
    let lastAiSig = "";
    let frameInFlight = false;
    let stateInFlight = false;
    let stopped = false;
    /** @type {any} */
    let frameTimer = null;
    /** @type {any} */
    let stateTimer = null;
    /** @type {AbortController | null} */
    let activeFrameAbort = null;

    const buildLongPollUrl = () => {
      if (lastRev <= 0) return frameQuery;
      const sep = frameQuery.includes("?") ? "&" : "?";
      return `${frameQuery}${sep}since=${lastRev}&wait_ms=10000`;
    };
    let activePollResume = null;
    const cleanup = () => {
      stopped = true;
      if (activePollResume && typeof doc.removeEventListener === "function") {
        doc.removeEventListener("visibilitychange", activePollResume);
        activePollResume = null;
      }
      if (activeFrameAbort) {
        try { activeFrameAbort.abort(); } catch {}
        activeFrameAbort = null;
      }
      if (frameTimer !== null && typeof win.clearTimeout === "function") {
        win.clearTimeout(frameTimer);
        frameTimer = null;
      }
      if (stateTimer !== null && typeof win.clearInterval === "function") {
        win.clearInterval(stateTimer);
        stateTimer = null;
      }
    };
    win.addEventListener?.("pagehide", cleanup);
    win.addEventListener?.("beforeunload", cleanup);

    const isDocHidden = () => doc.visibilityState === "hidden";

    if (pane === "sidebar") {
      const pollState = async () => {
        if (stopped || isPrivatePane || stateInFlight || isDocHidden()) return;
        stateInFlight = true;
        try {
          const reply = await apiCall("GET", "/v1/state?since=0");
          if (!stopped && reply && reply.ok && reply.json) {
            const sig = aiStateSignature(reply.json);
            if (sig !== lastAiSig) {
              lastAiSig = sig;
              sidebar.renderAiState(reply.json);
            }
          }
        } catch { /* retry next tick */ }
        finally { stateInFlight = false; }
      };
      const setAiStatePolling = (/** @type {boolean} */ active) => {
        if (!active || isPrivatePane || stopped) {
          if (stateTimer !== null && typeof win.clearInterval === "function") {
            win.clearInterval(stateTimer);
            stateTimer = null;
          }
          return;
        }
        void pollState();
        if (stateTimer === null && typeof win.setInterval === "function") {
          stateTimer = win.setInterval(pollState, 2500);
        }
      };
      const sidebar = createSidebar(doc, win, winId, { onAiStateDemand: setAiStatePolling });
      setChildren(mount, [sidebar.el]);
      const pollFrame = async () => {
        if (stopped || frameInFlight || isDocHidden()) return;
        frameInFlight = true;
        let nextDelay = 50;
        const controller = typeof AbortController === "function" ? new AbortController() : null;
        activeFrameAbort = controller;
        try {
          const reply = await apiCall("GET", buildLongPollUrl(), undefined, controller?.signal);
          if (!stopped && reply && reply.ok && reply.json && typeof reply.json.revision === "number") {
            if (reply.json.revision > lastRev) {
              lastRev = reply.json.revision;
              sidebar.renderFrame(reply.json);
            }
          } else {
            nextDelay = 1000;
          }
        } catch {
          nextDelay = 1000;
        } finally {
          if (activeFrameAbort === controller) activeFrameAbort = null;
          frameInFlight = false;
          if (!stopped && !isDocHidden() && typeof win.setTimeout === "function") {
            frameTimer = win.setTimeout(pollFrame, nextDelay);
          }
        }
      };
      activePollResume = () => {
        if (stopped) return;
        if (isDocHidden()) {
          if (activeFrameAbort) {
            try { activeFrameAbort.abort(); } catch {}
          }
          if (frameTimer !== null && typeof win.clearTimeout === "function") {
            win.clearTimeout(frameTimer);
            frameTimer = null;
          }
        } else {
          void pollFrame();
        }
      };
      if (typeof doc.addEventListener === "function") {
        doc.addEventListener("visibilitychange", activePollResume);
      }
      if (!isDocHidden()) void pollFrame();
    } else {
      const topbar = createTopbar(doc, win, winId, isPrivatePane);
      setChildren(mount, [topbar.el]);
      let lastExtraSig = "";
      const pollFrame = async () => {
        if (stopped || frameInFlight || isDocHidden()) return;
        frameInFlight = true;
        let nextDelay = 50;
        const controller = typeof AbortController === "function" ? new AbortController() : null;
        activeFrameAbort = controller;
        try {
          const reply = await apiCall("GET", buildLongPollUrl(), undefined, controller?.signal);
          if (!stopped && reply && reply.ok && reply.json && typeof reply.json.revision === "number") {
            const v = reply.json.vault;
            const vaultSig = v ? String(Boolean(v.enrolled)) + ":" + String(Boolean(v.locked)) : "";
            const ab = reply.json.adblock;
            const abSig = ab ? `${Boolean(ab.enabled)}:${Number(ab.blocked_total || 0)}` : "";
            const pinnedSig = Array.isArray(reply.json.pinned_extensions)
              ? reply.json.pinned_extensions.map((p) => `${p.id || ""}:${p.title || ""}:${p.shortcut || ""}`).join(",")
              : "";
            const extraSig = `${abSig}|${pinnedSig}`;
            const rev = reply.json.revision;
            if (rev > lastRev || (rev >= lastRev && (vaultSig !== lastVaultSig || extraSig !== lastExtraSig))) {
              lastRev = rev;
              lastVaultSig = vaultSig;
              lastExtraSig = extraSig;
              topbar.render(reply.json);
            }
          } else {
            nextDelay = 1000;
          }
        } catch {
          nextDelay = 1000;
        } finally {
          if (activeFrameAbort === controller) activeFrameAbort = null;
          frameInFlight = false;
          if (!stopped && !isDocHidden() && typeof win.setTimeout === "function") {
            frameTimer = win.setTimeout(pollFrame, nextDelay);
          }
        }
      };
      activePollResume = () => {
        if (stopped) return;
        if (isDocHidden()) {
          if (activeFrameAbort) {
            try { activeFrameAbort.abort(); } catch {}
          }
          if (frameTimer !== null && typeof win.clearTimeout === "function") {
            win.clearTimeout(frameTimer);
            frameTimer = null;
          }
        } else {
          void pollFrame();
        }
      };
      if (typeof doc.addEventListener === "function") {
        doc.addEventListener("visibilitychange", activePollResume);
      }
      if (!isDocHidden()) void pollFrame();
    }
  }

  if (typeof module === "object" && module && module.exports) {
    module.exports = { displayAddress, activeNaruPage, securityKind, safeFaviconSrc, sanitizeHttpDownloadUrl, orderedMruTabs, buildCommandPaletteItems, createTopbar, createSidebar, boot };
  } else {
    r.NaruFrameShell = { displayAddress, activeNaruPage, securityKind, sanitizeHttpDownloadUrl, orderedMruTabs, buildCommandPaletteItems };
    const start = () => { boot(); };
    if (r.document && r.document.readyState === "loading") {
      r.document.addEventListener("DOMContentLoaded", start, { once: true });
    } else {
      start();
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
