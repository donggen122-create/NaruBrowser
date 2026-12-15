// Privacy-First Activity & OCR Digest Review UI Controller for Naru Browser v1.3.0.
// Pure DOM (createElement + textContent + replaceChildren), zero HTML sinks, zero raw API paths,
// BiDi/control sanitization, include_ocr default-off, host-sourced digest requests (never sending
// client-forged samples), and strict trusted user activation gating on refresh & send actions.
/** @param {typeof globalThis} root */
(function (root) {
  "use strict";

  const MIN_DIGEST_ITEMS = 1;
  const MAX_DIGEST_ITEMS = 32;
  const MAX_DRAFT_CHARS = 4_000;
  const MAX_EXCLUDED_ORIGINS = 64;

  const CONTROL_OR_BIDI_INLINE_RE =
    /[\u0000-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g;
  const CONTROL_OR_BIDI_MULTILINE_RE =
    /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g;

  /**
   * Verifies explicit trusted DOM event and active user activation.
   * @param {{ isTrusted?: boolean } | null | undefined} event
   * @param {{ navigator?: { userActivation?: { isActive?: boolean } | null } | null } | null | undefined} win
   * @returns {boolean}
   */
  function isTrustedActivation(event, win) {
    return Boolean(
      event &&
        event.isTrusted === true &&
        win &&
        win.navigator &&
        win.navigator.userActivation &&
        win.navigator.userActivation.isActive === true
    );
  }

  /**
   * Strips ASCII control and Unicode BiDi/Format characters from displayed text.
   * @param {unknown} raw
   * @param {{ preserveNewlines?: boolean, maxChars?: number }} [opts]
   * @returns {string}
   */
  function sanitizeDisplayText(raw, opts = {}) {
    if (typeof raw !== "string") return "";
    const pattern = opts.preserveNewlines ? CONTROL_OR_BIDI_MULTILINE_RE : CONTROL_OR_BIDI_INLINE_RE;
    const cleaned = raw.replace(pattern, "");
    const maxChars = typeof opts.maxChars === "number" && opts.maxChars > 0 ? opts.maxChars : 0;
    if (!maxChars) return cleaned;
    const chars = Array.from(cleaned);
    return chars.length > maxChars ? chars.slice(0, maxChars).join("") : cleaned;
  }

  const BLOCKED_APP_NAMES = new Set([
    "naru.exe",
    "naru-cef.exe",
    "naru-browser.exe",
    "naru-open.exe",
    "chrome.exe",
    "chrome_proxy.exe",
    "chromium.exe",
    "msedge.exe",
    "msedge_proxy.exe",
    "msedgewebview2.exe",
    "firefox.exe",
    "waterfox.exe",
    "librewolf.exe",
    "floorp.exe",
    "opera.exe",
    "opera_gx.exe",
    "brave.exe",
    "vivaldi.exe",
    "arc.exe",
    "dia.exe",
    "zen.exe",
    "thorium.exe",
    "iexplore.exe",
    "safari.exe",
    "whale.exe",
    "yandex.exe",
    "browser.exe",
    "duckduckgo.exe",
    "palemoon.exe",
    "seamonkey.exe",
    "maxthon.exe",
    "avastbrowser.exe",
    "avg_browser.exe",
    "torbrowser.exe",
    "coccoc.exe",
    "supermium.exe",
    "ungoogled-chromium.exe",
    "epic.exe",
    "slimjet.exe",
    "sidekick.exe",
    "wavebrowser.exe",
  ]);

  /**
   * Canonicalizes an HTTP(S) origin string (`scheme://host[:port]`) or returns null.
   * @param {unknown} raw
   * @returns {string | null}
   */
  function canonicalizeOrigin(raw) {
    if (typeof raw !== "string") return null;
    const cleaned = sanitizeDisplayText(raw).trim();
    if (!cleaned) return null;
    let parsed;
    try {
      parsed = new URL(cleaned);
    } catch {
      return null;
    }
    const protocol = parsed.protocol.toLowerCase();
    if (protocol !== "http:" && protocol !== "https:") return null;
    if (!parsed.origin || parsed.origin === "null") return null;
    return parsed.origin;
  }

  /**
   * Canonicalizes a host-trusted Windows app source (`app://<allowed>.exe`) or returns null.
   * @param {unknown} raw
   * @returns {string | null}
   */
  function canonicalizeAppOrigin(raw) {
    if (typeof raw !== "string") return null;
    if (CONTROL_OR_BIDI_INLINE_RE.test(raw)) return null;
    const trimmed = raw.trim();
    if (!trimmed.toLowerCase().startsWith("app://")) return null;
    const exeRaw = trimmed.slice(6);
    if (
      !exeRaw ||
      exeRaw.trim() !== exeRaw ||
      exeRaw.length > 255 ||
      /[<>:"/\\|?*@#]/.test(exeRaw)
    ) {
      return null;
    }
    const lower = exeRaw.toLowerCase();
    if (!lower.endsWith(".exe") || lower.length <= 4 || BLOCKED_APP_NAMES.has(lower)) {
      return null;
    }
    return `app://${lower}`;
  }

  /**
   * Unwraps a standard host response `{ ok, ... }` or `{ json: { ok, ... } }`.
   * @param {any} raw
   */
  function unwrapHostReply(raw) {
    const body = raw && typeof raw === "object" && raw.json && typeof raw.json === "object" ? raw.json : raw;
    if (!body || typeof body !== "object") {
      throw new Error("활동 요약 응답을 확인하지 못했습니다.");
    }
    if (body.ok === false) {
      const msg =
        typeof body.error === "string" && body.error.trim()
          ? sanitizeDisplayText(body.error, { maxChars: 200 })
          : "활동 요약을 불러오지 못했습니다.";
      throw new Error(msg);
    }
    return body.digest && typeof body.digest === "object" ? body.digest : body;
  }

  /**
   * Strictly validates and sanitizes an `ActivityDigest` payload from the host.
   * Accepts snake_case (Rust native) or camelCase fields and strips any unknown keys.
   * @param {any} raw
   */
  function validateActivityDigest(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error("활동 요약 데이터 형식이 올바르지 않습니다.");
    }
    const generatedAtUnix = raw.generated_at_unix ?? raw.generatedAtUnix ?? 0;
    const excludedPrivateCount = raw.excluded_private_count ?? raw.excludedPrivateCount ?? 0;
    const excludedSensitiveCount = raw.excluded_sensitive_count ?? raw.excludedSensitiveCount ?? 0;
    const rawItems = Array.isArray(raw.items) ? raw.items : [];
    const rawDraft = raw.editable_prompt_draft ?? raw.editablePromptDraft ?? "";

    const nums = [generatedAtUnix, excludedPrivateCount, excludedSensitiveCount];
    if (nums.some((n) => !Number.isSafeInteger(n) || n < 0)) {
      throw new Error("활동 요약 집계 수치가 올바르지 않습니다.");
    }

    const items = rawItems.slice(0, MAX_DIGEST_ITEMS).map((/** @type {any} */ item) => {
      const origin = sanitizeDisplayText(item?.origin ?? "", { maxChars: 256 }).trim();
      const title = sanitizeDisplayText(item?.title ?? "", { maxChars: 160 }).trim();
      const visitedAtUnix =
        Number.isSafeInteger(item?.visited_at_unix ?? item?.visitedAtUnix) &&
        (item?.visited_at_unix ?? item?.visitedAtUnix) >= 0
          ? Number(item?.visited_at_unix ?? item?.visitedAtUnix)
          : 0;
      const rawOcr = item?.scrubbed_ocr_snippet ?? item?.scrubbedOcrSnippet;
      const scrubbedOcrSnippet =
        typeof rawOcr === "string" && rawOcr.trim()
          ? sanitizeDisplayText(rawOcr, { preserveNewlines: true, maxChars: 600 }).trim()
          : null;
      return {
        origin,
        title,
        visited_at_unix: visitedAtUnix,
        scrubbed_ocr_snippet: scrubbedOcrSnippet,
      };
    });

    const editablePromptDraft = sanitizeDisplayText(rawDraft, {
      preserveNewlines: true,
      maxChars: MAX_DRAFT_CHARS,
    });

    return {
      generated_at_unix: generatedAtUnix,
      included_count: items.length,
      excluded_private_count: excludedPrivateCount,
      excluded_sensitive_count: excludedSensitiveCount,
      items,
      editable_prompt_draft: editablePromptDraft,
    };
  }

  /**
   * Safe DOM element helper.
   * @param {Document} doc
   * @param {string} tag
   * @param {string} [className]
   * @param {string} [text]
   */
  function el(doc, tag, className, text) {
    const node = doc.createElement(tag);
    if (className) node.setAttribute("class", className);
    if (text !== undefined) node.textContent = text;
    return node;
  }

  /**
   * Replaces children safely across real DOM and minimal fake-DOM test harnesses.
   * @param {any} parent
   * @param {...any} nodes
   */
  function replaceChildrenCompat(parent, ...nodes) {
    if (!parent) return;
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren();
    } else if (Array.isArray(parent.children)) {
      for (const existing of Array.from(parent.children)) {
        parent.removeChild?.(existing);
      }
    }
    if (typeof parent.append === "function") {
      parent.append(...nodes);
    } else if (typeof parent.appendChild === "function") {
      for (const node of nodes) {
        parent.appendChild(node);
      }
    }
  }

  /**
   * Resolves the host activity-digest transport callback without hardcoding API paths.
   * @param {any} options
   * @returns {(payload: { action: "build_digest", include_ocr: boolean, max_items: number, excluded_origins: string[] }) => Promise<any>}
   */
  function resolveDigestTransport(options) {
    if (typeof options?.requestDigest === "function") {
      return options.requestDigest;
    }
    const winDigest = options?.win?.naruApi?.activityDigest;
    if (typeof winDigest === "function") {
      return (payload) => winDigest(payload);
    }
    throw new Error("활동 요약 API 전송 함수를 찾을 수 없습니다.");
  }

  /**
   * Resolves an optional host context-activity settings transport without hardcoding API paths.
   * @param {any} options
   * @returns {((payload: Record<string, unknown>) => Promise<any>) | null}
   */
  function resolveSettingsTransport(options) {
    if (typeof options?.requestSettings === "function") {
      return options.requestSettings;
    }
    const winSettings = options?.win?.naruApi?.contextActivity;
    if (typeof winSettings === "function") {
      return (payload) => winSettings(payload);
    }
    return null;
  }

  /**
   * Validates a host context-activity settings view response.
   * @param {any} raw
   */
  function unwrapSettingsReply(raw) {
    const body = raw && typeof raw === "object" && raw.json && typeof raw.json === "object" ? raw.json : raw;
    if (!body || typeof body !== "object") {
      throw new Error("로컬 OCR 설정 응답을 확인하지 못했습니다.");
    }
    if (body.ok === false) {
      const msg =
        typeof body.error === "string" && body.error.trim()
          ? sanitizeDisplayText(body.error, { maxChars: 200 })
          : "로컬 OCR 설정을 처리하지 못했습니다.";
      throw new Error(msg);
    }
    const revision = typeof body.revision === "string" ? body.revision : "";
    const hasOcrEnabled = typeof body.ocr_enabled === "boolean";
    const hasOcrAvailable = typeof body.ocr_available === "boolean";
    const hasOcrSnippetCount =
      Number.isSafeInteger(body.ocr_snippet_count) && body.ocr_snippet_count >= 0;
    const ocrEnabled = Boolean(body.ocr_enabled);
    const ocrAvailable = Boolean(body.ocr_available);
    const ocrSnippetCount = hasOcrSnippetCount ? Number(body.ocr_snippet_count) : 0;
    return {
      revision,
      ocr_enabled: ocrEnabled,
      ocr_available: ocrAvailable,
      ocr_snippet_count: ocrSnippetCount,
      ocr_enabled_known: hasOcrEnabled,
      ocr_available_known: hasOcrAvailable,
      ocr_snippet_count_known: hasOcrSnippetCount,
    };
  }

  /**
   * Creates the Privacy-First Activity & OCR Digest controller and mounts pure-DOM controls.
   * @param {{
   *   win: any,
   *   doc: Document,
   *   container: HTMLElement,
   *   requestDigest?: (payload: { action: "build_digest", include_ocr: boolean, max_items: number, excluded_origins: string[] }) => Promise<any>,
   *   requestSettings?: (payload: Record<string, unknown>) => Promise<any>,
   *   initialSettings?: { revision?: string, ocr_enabled?: boolean, ocr_available?: boolean, ocr_snippet_count?: number } | null,
   *   getRevision?: () => string | null,
   *   onSettingsChanged?: (view: any) => void,
   *   onSendDraft?: (editedText: string, digest: ReturnType<typeof validateActivityDigest> | null) => Promise<any> | any,
   *   statusElement?: HTMLElement | null,
   *   maxItems?: number,
   * }} options
   */
  function createActivitySummaryController(options) {
    const { win, doc, container } = options;
    const transport = resolveDigestTransport(options);
    const settingsTransport = resolveSettingsTransport(options);
    const getRevision = typeof options?.getRevision === "function" ? options.getRevision : null;
    const onSettingsChanged = typeof options?.onSettingsChanged === "function" ? options.onSettingsChanged : null;
    const onSendDraft = typeof options?.onSendDraft === "function" ? options.onSendDraft : null;

    const rawMax = typeof options?.maxItems === "number" && Number.isSafeInteger(options.maxItems)
      ? options.maxItems
      : MAX_DIGEST_ITEMS;
    const maxItems = Math.max(MIN_DIGEST_ITEMS, Math.min(MAX_DIGEST_ITEMS, rawMax));

    let busy = false;
    let includeOcr = false; // Privacy-first default: OCR snippets OFF
    let ocrEnabled = Boolean(options?.initialSettings?.ocr_enabled);
    let ocrAvailable = Boolean(options?.initialSettings?.ocr_available);
    let ocrAvailabilityKnown = options?.initialSettings?.ocr_available !== undefined;
    let ocrSnippetCount =
      Number.isSafeInteger(options?.initialSettings?.ocr_snippet_count) &&
      Number(options?.initialSettings?.ocr_snippet_count) >= 0
        ? Number(options?.initialSettings?.ocr_snippet_count)
        : 0;
    /** @type {string | null} */
    let settingsRevision =
      typeof options?.initialSettings?.revision === "string" && options.initialSettings.revision
        ? options.initialSettings.revision
        : null;
    let revisionDirty = false;

    /** @type {Set<string>} */
    const excludedOrigins = new Set();
    /** @type {ReturnType<typeof validateActivityDigest> | null} */
    let currentDigest = null;

    // Mounted DOM elements
    const statusEl = options.statusElement ?? el(doc, "p", "activity-summary-status", "");
    const privacyBadge = el(
      doc,
      "div",
      "activity-privacy-badge",
      "비공개 창 제외: 0건 · 민감 페이지 제외: 0건"
    );
    privacyBadge.setAttribute("data-role", "privacy-badge");

    const ocrWarningEl = el(
      doc,
      "p",
      "activity-ocr-warning",
      "주의: 로컬 앱 화면 OCR 수집은 기본 꺼짐 상태입니다. 허용된 Windows 앱의 전경 창만 기기 내부에서 추출·마스킹하며, 보호 창·민감 제목·브라우저는 자동 제외됩니다."
    );
    ocrWarningEl.setAttribute("data-role", "ocr-warning");

    const ocrEnabledCheckbox = /** @type {HTMLInputElement} */ (
      el(doc, "input", "activity-ocr-enabled-toggle")
    );
    ocrEnabledCheckbox.setAttribute("type", "checkbox");
    ocrEnabledCheckbox.setAttribute("data-action", "toggle-ocr-enabled");
    ocrEnabledCheckbox.setAttribute("aria-label", "로컬 Windows 앱 OCR 수집");
    ocrEnabledCheckbox.checked = ocrEnabled;
    ocrEnabledCheckbox.addEventListener("change", (ev) => {
      void setOcrEnabled(Boolean(ocrEnabledCheckbox.checked), ev);
    });
    const ocrEnabledLabel = el(doc, "label", "activity-ocr-enabled-label");
    ocrEnabledLabel.append(
      ocrEnabledCheckbox,
      el(doc, "span", "", "로컬 Windows 앱 OCR 수집 (기본 꺼짐)")
    );

    const ocrStatusEl = el(doc, "p", "activity-ocr-status", "");
    ocrStatusEl.setAttribute("data-role", "ocr-status");

    const deleteOcrBtn = el(
      doc,
      "button",
      "ui-button ui-button--outline",
      "수집된 OCR 즉시 삭제"
    );
    deleteOcrBtn.setAttribute("type", "button");
    deleteOcrBtn.setAttribute("data-action", "delete-ocr");
    deleteOcrBtn.addEventListener("click", (ev) => {
      void deleteOcrSnippets(ev);
    });

    const ocrCollectionBox = el(doc, "div", "activity-ocr-collection");
    ocrCollectionBox.setAttribute("data-role", "ocr-collection");
    ocrCollectionBox.append(ocrWarningEl, ocrEnabledLabel, ocrStatusEl, deleteOcrBtn);

    const ocrCheckbox = /** @type {HTMLInputElement} */ (el(doc, "input", "activity-ocr-toggle"));
    ocrCheckbox.setAttribute("type", "checkbox");
    ocrCheckbox.setAttribute("data-action", "toggle-ocr");
    ocrCheckbox.setAttribute("aria-label", "선택적 OCR 스니펫 포함");
    ocrCheckbox.checked = false;
    ocrCheckbox.addEventListener("change", (ev) => {
      setIncludeOcr(Boolean(ocrCheckbox.checked), ev);
    });
    const ocrLabel = el(doc, "label", "activity-ocr-label");
    ocrLabel.append(ocrCheckbox, el(doc, "span", "", "OCR 스니펫 포함 (기본 꺼짐)"));

    const refreshBtn = el(doc, "button", "ui-button ui-button--outline", "활동 요약 불러오기");
    refreshBtn.setAttribute("type", "button");
    refreshBtn.setAttribute("data-action", "refresh-digest");
    refreshBtn.addEventListener("click", (ev) => {
      void refreshDigest(ev);
    });

    const sendBtn = el(doc, "button", "ui-button ui-button--solid", "채팅에 초안 보내기");
    sendBtn.setAttribute("type", "button");
    sendBtn.setAttribute("data-action", "send-draft");
    sendBtn.addEventListener("click", (ev) => {
      void sendDraftToChat(ev);
    });

    const controlsBar = el(doc, "div", "activity-summary-controls");
    controlsBar.append(ocrLabel, refreshBtn, sendBtn);

    const itemsList = el(doc, "ul", "activity-digest-items");
    itemsList.setAttribute("data-role", "digest-items");

    const draftLabel = el(doc, "label", "activity-draft-label", "전송 전 편집 가능한 활동 요약 초안");
    const draftTextarea = /** @type {HTMLTextAreaElement} */ (el(doc, "textarea", "activity-draft-textarea"));
    draftTextarea.setAttribute("data-role", "activity-draft");
    draftTextarea.setAttribute("aria-label", "편집 가능한 활동 요약 초안");
    draftTextarea.value = "";

    const rootWrap = el(doc, "section", "activity-summary-panel");
    rootWrap.append(
      el(doc, "h2", "activity-summary-heading", "프라이버시 우선 활동 요약"),
      privacyBadge,
      ocrCollectionBox,
      controlsBar,
      itemsList,
      draftLabel,
      draftTextarea
    );
    if (!options.statusElement) {
      rootWrap.append(statusEl);
    }
    replaceChildrenCompat(container, rootWrap);

    /** @param {string} msg @param {boolean} [isError] */
    function announce(msg, isError = false) {
      statusEl.textContent = msg;
      statusEl.setAttribute("data-state", isError ? "error" : "info");
    }

    function renderOcrStatus() {
      ocrEnabledCheckbox.checked = ocrEnabled;
      if (ocrAvailabilityKnown && !ocrAvailable) {
        ocrStatusEl.textContent =
          "Windows OCR 엔진을 사용할 수 없습니다 (언어 팩 미설치 또는 미지원 환경).";
      } else {
        ocrStatusEl.textContent = `로컬 OCR 수집: ${ocrEnabled ? "켜짐" : "꺼짐"} · 저장된 OCR 요약: ${ocrSnippetCount}건`;
      }
    }

    function applySettingsState(
      /** @type {{
       *   revision: string,
       *   ocr_enabled: boolean,
       *   ocr_available: boolean,
       *   ocr_snippet_count: number,
       *   ocr_enabled_known?: boolean,
       *   ocr_available_known?: boolean,
       *   ocr_snippet_count_known?: boolean,
       * }} */ next
    ) {
      if (next.revision) {
        settingsRevision = next.revision;
        revisionDirty = false;
      }
      if (next.ocr_enabled_known !== false) {
        ocrEnabled = next.ocr_enabled;
      }
      if (next.ocr_available_known !== false) {
        ocrAvailable = next.ocr_available;
        ocrAvailabilityKnown = true;
      }
      if (next.ocr_snippet_count_known !== false) {
        ocrSnippetCount = next.ocr_snippet_count;
      }
      renderOcrStatus();
    }

    function clearOcrFromCurrentDigest() {
      if (!currentDigest) return;
      const filteredItems = currentDigest.items
        .filter((item) => !item.origin.startsWith("app://"))
        .map((item) => ({ ...item, scrubbed_ocr_snippet: null }));
      currentDigest = {
        ...currentDigest,
        included_count: filteredItems.length,
        items: filteredItems,
        editable_prompt_draft: filteredItems.length === 0 ? "" : currentDigest.editable_prompt_draft,
      };
      renderDigest();
    }

    function renderDigest() {
      const privCount = currentDigest?.excluded_private_count ?? 0;
      const sensCount = currentDigest?.excluded_sensitive_count ?? 0;
      privacyBadge.textContent = `비공개 창 제외: ${privCount}건 · 민감 페이지 제외: ${sensCount}건`;

      const items = currentDigest?.items ?? [];
      if (items.length === 0) {
        replaceChildrenCompat(
          itemsList,
          el(doc, "li", "activity-digest-empty", "표시할 활동 요약 항목이 없습니다.")
        );
      } else {
        const rows = [];
        for (const item of items) {
          const li = el(doc, "li", "activity-digest-item");
          li.setAttribute("data-origin", item.origin);
          const meta = el(doc, "div", "activity-digest-meta");
          meta.append(
            el(doc, "strong", "activity-digest-title", item.title || "(제목 없음)"),
            el(doc, "span", "activity-digest-origin", item.origin)
          );
          li.append(meta);

          if (item.scrubbed_ocr_snippet) {
            li.append(el(doc, "p", "activity-digest-ocr", item.scrubbed_ocr_snippet));
          }

          const excludeBtn = el(doc, "button", "ui-button ui-button--outline", "이 오리진 제외");
          excludeBtn.setAttribute("type", "button");
          excludeBtn.setAttribute("data-action", "exclude-origin");
          excludeBtn.setAttribute("data-origin", item.origin);
          excludeBtn.addEventListener("click", (ev) => {
            void excludeOrigin(item.origin, ev);
          });
          li.append(excludeBtn);
          rows.push(li);
        }
        replaceChildrenCompat(itemsList, ...rows);
      }

      draftTextarea.value = currentDigest?.editable_prompt_draft ?? "";
    }

    /**
     * Ensures a fresh settings revision is loaded from the host transport.
     * @returns {Promise<string>}
     */
    async function ensureSettingsRevision() {
      if (!settingsTransport) {
        throw new Error("로컬 OCR 설정 API 전송 함수를 찾을 수 없습니다.");
      }
      if (!revisionDirty) {
        const liveRev = getRevision ? getRevision() : null;
        if (typeof liveRev === "string" && liveRev) {
          settingsRevision = liveRev;
          return liveRev;
        }
        if (settingsRevision) {
          return settingsRevision;
        }
      }
      const rawView = await settingsTransport({ op: "view" });
      const view = unwrapSettingsReply(rawView);
      applySettingsState(view);
      onSettingsChanged?.(rawView && typeof rawView === "object" && rawView.json ? rawView.json : rawView);
      if (!settingsRevision) {
        throw new Error("활동 설정 리비전을 확인하지 못했습니다.");
      }
      return settingsRevision;
    }

    /**
     * Refreshes host OCR collection status (`ocr_enabled`, `ocr_available`, `ocr_snippet_count`).
     */
    async function refreshOcrSettings() {
      if (busy) return null;
      if (!settingsTransport) {
        announce("로컬 OCR 설정 API 전송 함수를 찾을 수 없습니다.", true);
        return null;
      }
      busy = true;
      try {
        const rawView = await settingsTransport({ op: "view" });
        const view = unwrapSettingsReply(rawView);
        applySettingsState(view);
        onSettingsChanged?.(rawView && typeof rawView === "object" && rawView.json ? rawView.json : rawView);
        return view;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "로컬 OCR 상태를 불러오지 못했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Toggles host-side local OCR collection (`false` by default). Disabling immediately purges
     * stored OCR snippets on the host. Requires trusted user activation.
     * @param {boolean} enabled
     * @param {any} event
     */
    async function setOcrEnabled(enabled, event) {
      if (busy || !isTrustedActivation(event, win)) {
        ocrEnabledCheckbox.checked = ocrEnabled;
        return false;
      }
      if (!settingsTransport) {
        ocrEnabledCheckbox.checked = ocrEnabled;
        announce("로컬 OCR 설정 API 전송 함수를 찾을 수 없습니다.", true);
        return false;
      }
      busy = true;
      try {
        const revision = await ensureSettingsRevision();
        const nextEnabled = Boolean(enabled);
        const rawView = await settingsTransport({
          op: "set_ocr_enabled",
          revision,
          enabled: nextEnabled,
        });
        const view = unwrapSettingsReply(rawView);
        applySettingsState(view);
        onSettingsChanged?.(rawView && typeof rawView === "object" && rawView.json ? rawView.json : rawView);
        if (!ocrEnabled) {
          clearOcrFromCurrentDigest();
          announce("로컬 OCR 수집이 꺼졌으며 저장된 OCR 요약을 즉시 삭제했습니다.");
        } else {
          announce("로컬 Windows 앱 OCR 수집이 켜졌습니다.");
        }
        return true;
      } catch (err) {
        settingsRevision = null;
        revisionDirty = true;
        ocrEnabledCheckbox.checked = ocrEnabled;
        const msg = err instanceof Error ? err.message : "로컬 OCR 설정을 변경하지 못했습니다.";
        announce(msg, true);
        return false;
      } finally {
        busy = false;
      }
    }

    /**
     * Immediately deletes stored OCR snippets on the host and clears visible OCR rows.
     * Requires trusted user activation.
     * @param {any} event
     */
    async function deleteOcrSnippets(event) {
      if (busy || !isTrustedActivation(event, win)) return false;
      if (!settingsTransport) {
        announce("로컬 OCR 삭제 API 전송 함수를 찾을 수 없습니다.", true);
        return false;
      }
      busy = true;
      try {
        const revision = await ensureSettingsRevision();
        const rawView = await settingsTransport({
          op: "delete_ocr",
          revision,
        });
        const view = unwrapSettingsReply(rawView);
        applySettingsState(view);
        onSettingsChanged?.(rawView && typeof rawView === "object" && rawView.json ? rawView.json : rawView);
        clearOcrFromCurrentDigest();
        announce("수집된 로컬 OCR 요약을 즉시 삭제했습니다.");
        return true;
      } catch (err) {
        settingsRevision = null;
        revisionDirty = true;
        const msg = err instanceof Error ? err.message : "OCR 요약을 삭제하지 못했습니다.";
        announce(msg, true);
        return false;
      } finally {
        busy = false;
      }
    }

    /**
     * Toggles optional OCR snippet inclusion (`false` by default). Requires trusted user activation.
     * @param {boolean} enabled
     * @param {any} event
     */
    function setIncludeOcr(enabled, event) {
      if (!isTrustedActivation(event, win)) {
        ocrCheckbox.checked = includeOcr;
        return false;
      }
      includeOcr = Boolean(enabled);
      ocrCheckbox.checked = includeOcr;
      announce(
        includeOcr
          ? "OCR 스니펫 포함이 켜졌습니다. 새로고침을 눌러 요약을 다시 생성하세요."
          : "OCR 스니펫 포함이 꺼졌습니다."
      );
      return true;
    }

    /**
     * Requests a fresh host-built ActivityDigest (`{ action: "build_digest", include_ocr, max_items, excluded_origins }`).
     * Never accepts or sends client-forged `samples`.
     * @param {any} event
     */
    async function refreshDigest(event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      busy = true;
      try {
        const payload = {
          action: /** @type {"build_digest"} */ ("build_digest"),
          include_ocr: includeOcr,
          max_items: maxItems,
          excluded_origins: Array.from(excludedOrigins),
        };
        const raw = unwrapHostReply(await transport(payload));
        currentDigest = validateActivityDigest(raw);
        renderDigest();
        announce(
          `활동 요약 ${currentDigest.included_count}건을 불러왔습니다 (비공개 ${currentDigest.excluded_private_count}건·민감 ${currentDigest.excluded_sensitive_count}건 제외).`
        );
        return currentDigest;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "활동 요약을 불러오지 못했습니다.";
        announce(msg, true);
        return null;
      } finally {
        busy = false;
      }
    }

    /**
     * Excludes an origin (`https://...` or `app://...`) and refreshes the digest from the host.
     * @param {string} rawOrigin
     * @param {any} event
     */
    async function excludeOrigin(rawOrigin, event) {
      if (busy || !isTrustedActivation(event, win)) return null;
      const canonical = canonicalizeOrigin(rawOrigin) || canonicalizeAppOrigin(rawOrigin);
      if (!canonical) {
        announce("제외할 오리진 형식이 올바르지 않습니다.", true);
        return null;
      }
      if (excludedOrigins.size >= MAX_EXCLUDED_ORIGINS && !excludedOrigins.has(canonical)) {
        announce(`제외 오리진은 최대 ${MAX_EXCLUDED_ORIGINS}개까지 등록할 수 있습니다.`, true);
        return null;
      }
      excludedOrigins.add(canonical);
      return refreshDigest(event);
    }

    /**
     * Hands the user-edited draft text to the injected `onSendDraft` callback on explicit trusted click.
     * @param {any} event
     */
    async function sendDraftToChat(event) {
      if (busy || !isTrustedActivation(event, win)) return false;
      if (!onSendDraft) {
        announce("채팅 전송 대상이 연결되어 있지 않습니다.", true);
        return false;
      }
      const editedText = sanitizeDisplayText(String(draftTextarea.value ?? ""), {
        preserveNewlines: true,
        maxChars: MAX_DRAFT_CHARS,
      }).trim();
      if (!editedText) {
        announce("전송할 활동 요약 초안이 비어 있습니다.", true);
        return false;
      }
      busy = true;
      try {
        await onSendDraft(editedText, currentDigest);
        announce("편집된 활동 요약 초안을 채팅 입력창으로 보냈습니다.");
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : "초안을 채팅으로 보내지 못했습니다.";
        announce(msg, true);
        return false;
      } finally {
        busy = false;
      }
    }

    /**
     * Synchronizes host settings state pushed from an external context-activity controller.
     * @param {any} raw
     * @returns {boolean}
     */
    function syncSettingsState(raw) {
      try {
        applySettingsState(unwrapSettingsReply(raw));
        return true;
      } catch {
        return false;
      }
    }

    function getState() {
      return {
        busy,
        includeOcr,
        ocrEnabled,
        ocrAvailable,
        ocrSnippetCount,
        maxItems,
        excludedOrigins: Array.from(excludedOrigins),
        digest: currentDigest,
      };
    }

    renderOcrStatus();
    renderDigest();

    return {
      refreshDigest,
      refreshOcrSettings,
      syncSettingsState,
      setIncludeOcr,
      setOcrEnabled,
      deleteOcrSnippets,
      excludeOrigin,
      sendDraftToChat,
      getState,
      getDraftTextarea: () => draftTextarea,
    };
  }

  const exported = Object.freeze({
    MIN_DIGEST_ITEMS,
    MAX_DIGEST_ITEMS,
    MAX_DRAFT_CHARS,
    isTrustedActivation,
    sanitizeDisplayText,
    canonicalizeOrigin,
    canonicalizeAppOrigin,
    validateActivityDigest,
    createActivitySummaryController,
  });

  if (typeof root !== "undefined") {
    /** @type {any} */ (root).NaruActivitySummary = exported;
  }
  if (typeof module === "object" && module.exports) {
    module.exports = exported;
  }
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
