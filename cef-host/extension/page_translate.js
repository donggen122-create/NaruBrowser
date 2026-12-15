// Lossless Full-Page Translation Engine for Naru Browser v1.3.0.
// Uses TreeWalker(NodeFilter.SHOW_TEXT) + WeakMap<Text, string> for leak-free,
// structure-preserving text-node translation and exact original restoration.
// Zero HTML sinks, zero raw API paths, strict privileged-page & sensitive-element guards,
// and synchronous trusted user activation checks before any async translation batch.
/** @param {typeof globalThis} root */
(function (root) {
  "use strict";

  const MAX_BATCH_NODES = 40;
  const MAX_BATCH_CHARS = 8_000;
  const MAX_PAGE_NODES = 2_000;
  const SHOW_TEXT_FILTER = 4; // NodeFilter.SHOW_TEXT
  const TARGET_LANG_RE = /^[A-Za-z][A-Za-z0-9_-]{1,31}$/;

  /** @type {ReadonlyArray<string>} */
  const ALLOWED_TARGET_LANGS = Object.freeze([
    "ko",
    "en",
    "ja",
    "zh-CN",
    "zh-TW",
    "fr",
    "es",
    "de",
    "pt",
    "vi",
    "th",
    "id",
  ]);

  const ALLOWED_TARGET_LANG_SET = new Set(ALLOWED_TARGET_LANGS);

  /** @type {Readonly<Record<string, string>>} */
  const TARGET_LANG_LABELS = Object.freeze({
    ko: "한국어 (ko)",
    en: "English (en)",
    ja: "日本語 (ja)",
    "zh-CN": "简体中文 (zh-CN)",
    "zh-TW": "繁體中文 (zh-TW)",
    fr: "Français (fr)",
    es: "Español (es)",
    de: "Deutsch (de)",
    pt: "Português (pt)",
    vi: "Tiếng Việt (vi)",
    th: "ไทย (th)",
    id: "Bahasa Indonesia (id)",
  });

  // Strip ASCII control characters (except \n and \t) and Unicode BiDi/Format characters.
  const CONTROL_OR_BIDI_TEST_RE =
    /[\u0000-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/;
  const UNSAFE_DISPLAY_CHARS_RE =
    /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u061C\u180E\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/g;

  const SKIP_ANCESTOR_TAGS = Object.freeze(
    new Set([
      "SCRIPT",
      "STYLE",
      "NOSCRIPT",
      "TEMPLATE",
      "HEAD",
      "TITLE",
      "OBJECT",
      "EMBED",
      "CANVAS",
      "AUDIO",
      "VIDEO",
      "SLOT",
      "CODE",
      "PRE",
      "KBD",
      "SAMP",
      "SVG",
      "MATH",
      "INPUT",
      "TEXTAREA",
      "SELECT",
      "OPTION",
      "IFRAME",
    ])
  );

  /**
   * Verifies explicit trusted DOM event and active browser user activation.
   * Must be called synchronously before the first `await`.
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
   * Strips control (except \n, \t) and Unicode BiDi/Format characters from translated text.
   * @param {unknown} raw
   * @returns {string}
   */
  function sanitizeDisplayText(raw) {
    if (typeof raw !== "string") return "";
    return raw.replace(UNSAFE_DISPLAY_CHARS_RE, "");
  }

  /**
   * Checks whether the current document and origin are eligible for full-page translation.
   * Unconditionally rejects non-HTTP(S) schemes, `naru-api.localhost` (and subdomains),
   * and any document marked with `[data-naru-vault]`.
   * @param {any} doc
   * @param {any} win
   * @returns {{ ok: true, origin: string } | { ok: false, reason: string }}
   */
  function checkTranslatablePage(doc, win) {
    if (!doc || !win) {
      return { ok: false, reason: "missing_document" };
    }

    if (
      doc.documentElement?.hasAttribute?.("data-naru-vault") ||
      doc.documentElement?.getAttribute?.("data-naru-vault") !== null &&
        doc.documentElement?.getAttribute?.("data-naru-vault") !== undefined ||
      doc.body?.hasAttribute?.("data-naru-vault") ||
      doc.body?.getAttribute?.("data-naru-vault") !== null &&
        doc.body?.getAttribute?.("data-naru-vault") !== undefined ||
      (typeof doc.querySelector === "function" && doc.querySelector("[data-naru-vault]") !== null)
    ) {
      return { ok: false, reason: "vault_document_forbidden" };
    }

    const rawHref =
      typeof win.location?.href === "string" && win.location.href.trim()
        ? win.location.href.trim()
        : typeof doc.location?.href === "string" && doc.location.href.trim()
          ? doc.location.href.trim()
          : "";
    if (!rawHref) {
      return { ok: false, reason: "missing_origin" };
    }

    let parsed;
    try {
      parsed = new URL(rawHref);
    } catch {
      return { ok: false, reason: "invalid_origin" };
    }

    const protocol = parsed.protocol.toLowerCase();
    if (protocol !== "http:" && protocol !== "https:") {
      return { ok: false, reason: "disallowed_scheme" };
    }

    const hostname = parsed.hostname.toLowerCase().replace(/\.+$/, "");
    if (
      !hostname ||
      hostname === "naru-api.localhost" ||
      hostname.endsWith(".naru-api.localhost")
    ) {
      return { ok: false, reason: "privileged_host_forbidden" };
    }

    return { ok: true, origin: parsed.origin };
  }

  /**
   * Checks whether an element has an `autocomplete` attribute targeting sensitive credentials/payment fields.
   * @param {any} el
   * @returns {boolean}
   */
  function hasSensitiveAutocomplete(el) {
    const raw = typeof el?.getAttribute === "function" ? el.getAttribute("autocomplete") : null;
    if (typeof raw !== "string" || !raw.trim()) return false;
    const lower = raw.toLowerCase();
    if (lower.includes("password") || lower.includes("cc-")) {
      return true;
    }
    const tokens = lower.trim().split(/\s+/);
    return tokens.includes("one-time-code");
  }

  /**
   * Checks whether an element explicitly opts out via `[data-naru-no-translate]`.
   * @param {any} el
   * @returns {boolean}
   */
  function hasNoTranslateAttr(el) {
    if (!el) return false;
    if (typeof el.hasAttribute === "function") {
      return el.hasAttribute("data-naru-no-translate");
    }
    if (typeof el.getAttribute === "function") {
      return el.getAttribute("data-naru-no-translate") !== null;
    }
    return false;
  }

  /**
   * Determines whether a Text node must be skipped based on its ancestor chain.
   * Respects `el.isContentEditable === true` (properly allowing `contenteditable="false"`
   * islands inside editable containers in standard DOM).
   * @param {any} textNode
   * @returns {boolean}
   */
  function shouldSkipTextNode(textNode) {
    let cur = textNode?.parentElement ?? textNode?.parentNode ?? null;
    if (!cur) return true;

    // Check immediate parent's computed `isContentEditable` if provided by the DOM.
    let resolvedEditableFromProp = false;
    if (typeof cur.isContentEditable === "boolean") {
      resolvedEditableFromProp = true;
      if (cur.isContentEditable === true) {
        return true;
      }
    }

    let resolvedEditableFromAttr = false;
    while (cur && cur.nodeType !== 9) {
      const tag = typeof cur.tagName === "string" ? cur.tagName.toUpperCase() : "";
      if (SKIP_ANCESTOR_TAGS.has(tag)) {
        return true;
      }
      if (cur.isContentEditable === true && !resolvedEditableFromProp) {
        return true;
      }
      if (!resolvedEditableFromProp && !resolvedEditableFromAttr && typeof cur.getAttribute === "function") {
        const ce = cur.getAttribute("contenteditable");
        if (ce !== null && ce !== undefined) {
          const normalized = String(ce).trim().toLowerCase();
          if (normalized === "false") {
            resolvedEditableFromAttr = true;
          } else if (normalized === "" || normalized === "true" || normalized === "plaintext-only") {
            return true;
          }
        }
      }
      if (hasNoTranslateAttr(cur) || hasSensitiveAutocomplete(cur)) {
        return true;
      }
      cur = cur.parentElement ?? cur.parentNode ?? null;
    }

    return false;
  }

  /**
   * Creates a TreeWalker over text nodes rooted at `rootNode`.
   * @param {any} doc
   * @param {any} win
   * @param {any} rootNode
   * @returns {{ nextNode: () => any }}
   */
  function createTextWalker(doc, win, rootNode) {
    const showText = win?.NodeFilter?.SHOW_TEXT ?? SHOW_TEXT_FILTER;
    if (typeof doc.createTreeWalker === "function") {
      return doc.createTreeWalker(rootNode, showText);
    }
    throw new Error("Document does not implement createTreeWalker");
  }

  /**
   * Collects eligible non-whitespace text nodes up to `maxNodes`.
   * @param {any} doc
   * @param {any} win
   * @param {number} maxNodes
   * @returns {{ nodes: any[], limitReached: boolean }}
   */
  function collectEligibleTextNodes(doc, win, maxNodes) {
    const rootNode = doc.body ?? doc.documentElement;
    if (!rootNode) {
      return { nodes: [], limitReached: false };
    }
    const walker = createTextWalker(doc, win, rootNode);
    /** @type {any[]} */
    const nodes = [];
    let limitReached = false;
    let node;
    while ((node = walker.nextNode())) {
      if (typeof node.nodeValue !== "string" || node.nodeValue.trim().length === 0) {
        continue;
      }
      if (shouldSkipTextNode(node)) {
        continue;
      }
      if (nodes.length >= maxNodes) {
        limitReached = true;
        break;
      }
      nodes.push(node);
    }
    return { nodes, limitReached };
  }

  /**
   * Splits collected text nodes into bounded batches (`<= MAX_BATCH_NODES` nodes and
   * `<= MAX_BATCH_CHARS` characters per batch).
   * @param {any[]} nodes
   * @param {WeakMap<object, string>} originals
   * @returns {Array<{ nodes: any[], texts: string[] }>}
   */
  function buildBatches(nodes, originals) {
    /** @type {Array<{ nodes: any[], texts: string[] }>} */
    const batches = [];
    /** @type {any[]} */
    let curNodes = [];
    /** @type {string[]} */
    let curTexts = [];
    let curChars = 0;

    for (const node of nodes) {
      const sourceText = originals.has(node)
        ? /** @type {string} */ (originals.get(node))
        : String(node.nodeValue ?? "");
      const textLen = sourceText.length;

      const wouldExceedNodes = curNodes.length >= MAX_BATCH_NODES;
      const wouldExceedChars = curNodes.length > 0 && curChars + textLen > MAX_BATCH_CHARS;
      if (wouldExceedNodes || wouldExceedChars) {
        batches.push({ nodes: curNodes, texts: curTexts });
        curNodes = [];
        curTexts = [];
        curChars = 0;
      }

      curNodes.push(node);
      curTexts.push(sourceText);
      curChars += textLen;
    }

    if (curNodes.length > 0) {
      batches.push({ nodes: curNodes, texts: curTexts });
    }
    return batches;
  }

  /**
   * Creates a lossless full-page translator bound to `(document, window, translateBatch)`.
   * @param {{
   *   document: any,
   *   window: any,
   *   translateBatch: (texts: string[], meta: { targetLang: string, sourceOrigin: string }) => Promise<string[]>,
   * }} options
   */
  function createPageTranslator(options) {
    const doc = options?.document;
    const win = options?.window;
    const translateBatch = options?.translateBatch;

    /** @type {WeakMap<object, string>} */
    const originals = new WeakMap();

    let busy = false;
    let isTranslated = false;
    /** @type {string | null} */
    let activeLang = null;
    let lastTranslatedCount = 0;

    /**
     * Translates eligible text nodes in bounded batches using `translateBatch`.
     * @param {{ isTrusted?: boolean } | null | undefined} event
     * @param {string} targetLang
     */
    async function translatePage(event, targetLang) {
      // Synchronous trusted activation & policy guards BEFORE first `await`.
      if (!isTrustedActivation(event, win)) {
        return { ok: false, reason: "untrusted_activation", translatedCount: 0 };
      }
      if (busy) {
        return { ok: false, reason: "busy", translatedCount: 0 };
      }
      const pageCheck = checkTranslatablePage(doc, win);
      if (!pageCheck.ok) {
        const reason = "reason" in pageCheck ? pageCheck.reason : "policy_denied";
        return { ok: false, reason, translatedCount: 0 };
      }
      if (typeof targetLang !== "string" || !TARGET_LANG_RE.test(targetLang.trim())) {
        return { ok: false, reason: "invalid_target_lang", translatedCount: 0 };
      }
      if (typeof translateBatch !== "function") {
        return { ok: false, reason: "missing_translator", translatedCount: 0 };
      }

      const normalizedLang = targetLang.trim();
      busy = true;
      let translatedCount = 0;

      try {
        const { nodes, limitReached } = collectEligibleTextNodes(doc, win, MAX_PAGE_NODES);
        const batches = buildBatches(nodes, originals);

        for (const batch of batches) {
          const response = await translateBatch(batch.texts.slice(), {
            targetLang: normalizedLang,
            sourceOrigin: pageCheck.origin,
          });

          if (
            !Array.isArray(response) ||
            response.length !== batch.nodes.length ||
            !response.every((item) => typeof item === "string")
          ) {
            if (translatedCount > 0) {
              activeLang = normalizedLang;
              lastTranslatedCount = translatedCount;
              isTranslated = true;
            }
            return {
              ok: false,
              reason: "invalid_batch_response",
              translatedCount,
            };
          }

          // Post-await TOCTOU guard: re-verify page eligibility (SPA nav / [data-naru-vault])
          // and per-node ancestry before mutating DOM text nodes.
          const postAwaitPageCheck = checkTranslatablePage(doc, win);
          if (!postAwaitPageCheck.ok) {
            if (translatedCount > 0) {
              activeLang = normalizedLang;
              lastTranslatedCount = translatedCount;
              isTranslated = true;
            }
            return {
              ok: false,
              reason:
                "reason" in postAwaitPageCheck
                  ? postAwaitPageCheck.reason
                  : "page_not_translatable",
              translatedCount,
            };
          }

          for (let i = 0; i < batch.nodes.length; i += 1) {
            const node = batch.nodes[i];
            if (node.isConnected === false || shouldSkipTextNode(node)) {
              continue;
            }
            if (!originals.has(node)) {
              originals.set(node, String(node.nodeValue ?? ""));
            }
            node.nodeValue = sanitizeDisplayText(response[i]);
            translatedCount += 1;
          }
        }

        activeLang = normalizedLang;
        lastTranslatedCount = translatedCount;
        isTranslated = translatedCount > 0;
        return {
          ok: true,
          targetLang: normalizedLang,
          translatedCount,
          limitReached,
        };
      } catch (err) {
        if (translatedCount > 0) {
          activeLang = normalizedLang;
          lastTranslatedCount = translatedCount;
          isTranslated = true;
        }
        return {
          ok: false,
          reason: err instanceof Error && err.message ? sanitizeDisplayText(err.message) : "translation_failed",
          translatedCount,
        };
      } finally {
        busy = false;
      }
    }

    /**
     * Restores all currently connected DOM Text nodes that have an original string
     * stored in the WeakMap by re-walking the DOM via TreeWalker(NodeFilter.SHOW_TEXT).
     * @param {{ isTrusted?: boolean } | null | undefined} event
     */
    function restoreOriginal(event) {
      if (!isTrustedActivation(event, win)) {
        return { ok: false, reason: "untrusted_activation", restoredCount: 0 };
      }
      if (busy) {
        return { ok: false, reason: "busy", restoredCount: 0 };
      }
      const rootNode = doc?.body ?? doc?.documentElement;
      if (!rootNode) {
        return { ok: false, reason: "missing_document", restoredCount: 0 };
      }

      const walker = createTextWalker(doc, win, rootNode);
      let restoredCount = 0;
      let node;
      while ((node = walker.nextNode())) {
        if (originals.has(node)) {
          node.nodeValue = /** @type {string} */ (originals.get(node));
          originals.delete(node);
          restoredCount += 1;
        }
      }

      activeLang = null;
      isTranslated = false;
      return { ok: true, restoredCount };
    }

    function getState() {
      return {
        busy,
        isTranslated,
        activeLang,
        lastTranslatedCount,
      };
    }

    return {
      translatePage,
      restoreOriginal,
      getState,
    };
  }

  /**
   * Validates a target language code against the 12-language allowlist.
   * Rejects control characters, Unicode BiDi/Format characters, and unsupported codes.
   * @param {unknown} raw
   * @returns {string | null}
   */
  function validateTargetLang(raw) {
    if (typeof raw !== "string" || !raw || CONTROL_OR_BIDI_TEST_RE.test(raw)) {
      return null;
    }
    if (raw.trim() !== raw) {
      return null;
    }
    return ALLOWED_TARGET_LANG_SET.has(raw) ? raw : null;
  }

  /**
   * Safely clears and replaces children of a DOM container across real DOM and test doubles.
   * @param {any} parent
   * @param {...any} nodes
   */
  function replaceChildrenCompat(parent, ...nodes) {
    if (!parent) return;
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren(...nodes);
      return;
    }
    if (Array.isArray(parent.children)) {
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
   * Normalizes a host translation bridge reply into `PageTranslateApiResult`.
   * @param {unknown} raw
   * @param {"idle" | "translating" | "translated"} fallbackState
   * @param {string | null} fallbackLang
   * @param {number} fallbackCount
   * @returns {{
   *   ok: boolean,
   *   state: "idle" | "translating" | "translated",
   *   targetLang: string | null,
   *   translatedCount: number,
   *   limitReached: boolean,
   *   reason?: string,
   * }}
   */
  function normalizeHostReply(raw, fallbackState, fallbackLang, fallbackCount) {
    const obj =
      raw &&
      typeof raw === "object" &&
      /** @type {any} */ (raw).json &&
      typeof /** @type {any} */ (raw).json === "object"
        ? /** @type {any} */ (raw).json
        : /** @type {any} */ (raw);

    if (!obj || typeof obj !== "object" || typeof obj.ok !== "boolean") {
      return {
        ok: false,
        state: fallbackState,
        targetLang: fallbackLang,
        translatedCount: fallbackCount,
        limitReached: false,
        reason: "invalid_host_response",
      };
    }

    const rawState = obj.state;
    /** @type {"idle" | "translating" | "translated"} */
    const state =
      rawState === "idle" || rawState === "translating" || rawState === "translated"
        ? rawState
        : fallbackState;
    const validatedLang = validateTargetLang(obj.targetLang);
    const targetLang =
      validatedLang !== null
        ? validatedLang
        : obj.targetLang === null
          ? null
          : fallbackLang;
    const translatedCount =
      typeof obj.translatedCount === "number" &&
      Number.isSafeInteger(obj.translatedCount) &&
      obj.translatedCount >= 0
        ? obj.translatedCount
        : fallbackCount;
    const limitReached = Boolean(obj.limitReached);
    const rawReason =
      typeof obj.reason === "string" && obj.reason.trim()
        ? sanitizeDisplayText(obj.reason).trim()
        : typeof obj.error === "string" && obj.error.trim()
          ? sanitizeDisplayText(obj.error).trim()
          : "";

    if (obj.ok === false) {
      return {
        ok: false,
        state,
        targetLang,
        translatedCount,
        limitReached,
        reason: rawReason || "translation_failed",
      };
    }

    return {
      ok: true,
      state,
      targetLang,
      translatedCount,
      limitReached,
      ...(rawReason ? { reason: rawReason } : {}),
    };
  }

  /**
   * Resolves the host translation transport without hardcoding raw API route strings.
   * Accesses global `fetch`/`document` only when guarded by `typeof document !== "undefined" && typeof fetch === "function"`.
   * @param {any} options
   * @param {any} win
   * @returns {((payload: Record<string, unknown>) => Promise<unknown>) | null}
   */
  function resolveHostTranslateTransport(options, win) {
    if (typeof options?.requestPageTranslate === "function") {
      return options.requestPageTranslate;
    }
    if (typeof options?.api?.pageTranslate === "function") {
      return (payload) => options.api.pageTranslate(payload);
    }
    const winBridge = win?.naruApi?.pageTranslate;
    if (typeof winBridge === "function") {
      return (payload) => winBridge(payload);
    }
    if (
      typeof options?.fetch === "function" &&
      typeof options?.endpointUrl === "string" &&
      options.endpointUrl
    ) {
      const customFetch = options.fetch;
      const endpointUrl = options.endpointUrl;
      return async (payload) => {
        const res = await customFetch(endpointUrl, {
          method: "POST",
          cache: "no-store",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(payload),
        });
        return typeof res?.json === "function" ? res.json() : JSON.parse(await res.text());
      };
    }
    if (typeof document !== "undefined" && typeof fetch === "function") {
      const globalBridge = /** @type {any} */ (root)?.naruApi?.pageTranslate;
      if (typeof globalBridge === "function") {
        return (payload) => globalBridge(payload);
      }
      if (typeof options?.endpointUrl === "string" && options.endpointUrl) {
        const endpointUrl = options.endpointUrl;
        return async (payload) => {
          const res = await fetch(endpointUrl, {
            method: "POST",
            cache: "no-store",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(payload),
          });
          return res.json();
        };
      }
    }
    return null;
  }

  /**
   * Creates a sidepanel/host-integrated full-page translation controller that delegates
   * translation, restoration, and status queries to the native CEF host bridge.
   * Safe to import in Node.js (all browser globals gated behind `typeof document !== "undefined" && typeof fetch === "function"`).
   * @param {{
   *   win?: any,
   *   doc?: any,
   *   container?: any,
   *   statusElement?: any,
   *   requestPageTranslate?: (payload: Record<string, unknown>) => Promise<unknown>,
   *   api?: { pageTranslate?: (payload: Record<string, unknown>) => Promise<unknown> },
   *   fetch?: typeof fetch,
   *   endpointUrl?: string,
   *   defaultTargetLang?: string,
   *   getTabId?: () => number | undefined,
   * }} [options]
   */
  function createHostPageTranslateController(options = {}) {
    const hasBrowserGlobals =
      typeof document !== "undefined" && typeof fetch === "function";
    const win = options.win ?? (hasBrowserGlobals ? root : null);
    const doc = options.doc ?? (hasBrowserGlobals ? document : null);
    const getTabId = typeof options.getTabId === "function" ? options.getTabId : null;

    let busy = false;
    /** @type {"idle" | "translating" | "translated"} */
    let state = "idle";
    /** @type {string | null} */
    let targetLang = null;
    let translatedCount = 0;
    let limitReached = false;
    /** @type {string | null} */
    let lastReason = null;

    const initialLang = validateTargetLang(options.defaultTargetLang) || "ko";

    /** @type {any} */
    let selectEl = null;
    /** @type {any} */
    let translateBtn = null;
    /** @type {any} */
    let restoreBtn = null;
    /** @type {any} */
    let statusEl = options.statusElement ?? null;

    /**
     * @param {string} msg
     * @param {boolean} [isError]
     */
    function renderUi(msg, isError = false) {
      if (translateBtn) {
        translateBtn.disabled = busy;
      }
      if (restoreBtn) {
        restoreBtn.disabled = busy || state !== "translated";
      }
      if (selectEl) {
        selectEl.disabled = busy;
      }
      if (statusEl) {
        statusEl.textContent = sanitizeDisplayText(msg);
        statusEl.setAttribute?.("data-state", isError ? "error" : state);
      }
    }

    if (doc && options.container) {
      const panel = doc.createElement("section");
      panel.className = "naru-page-translate-panel";
      panel.setAttribute("data-role", "page-translate-panel");

      selectEl = doc.createElement("select");
      selectEl.className = "naru-page-translate-lang";
      selectEl.setAttribute("data-role", "page-translate-lang");
      selectEl.setAttribute("aria-label", "번역 대상 언어");
      for (const code of ALLOWED_TARGET_LANGS) {
        const opt = doc.createElement("option");
        opt.value = code;
        opt.textContent = TARGET_LANG_LABELS[code] || code;
        if (code === initialLang) {
          opt.selected = true;
        }
        selectEl.appendChild(opt);
      }
      selectEl.value = initialLang;

      translateBtn = doc.createElement("button");
      translateBtn.className = "ui-button ui-button--outline";
      translateBtn.setAttribute("type", "button");
      translateBtn.setAttribute("data-action", "page-translate-start");
      translateBtn.textContent = "페이지 번역";
      translateBtn.addEventListener("click", (/** @type {any} */ ev) => {
        void translate(ev, selectEl ? selectEl.value : initialLang);
      });

      restoreBtn = doc.createElement("button");
      restoreBtn.className = "ui-button ui-button--outline";
      restoreBtn.setAttribute("type", "button");
      restoreBtn.setAttribute("data-action", "page-translate-restore");
      restoreBtn.textContent = "원문으로 복원";
      restoreBtn.disabled = true;
      restoreBtn.addEventListener("click", (/** @type {any} */ ev) => {
        void restore(ev);
      });

      const controls = doc.createElement("div");
      controls.className = "naru-page-translate-controls";
      controls.appendChild(selectEl);
      controls.appendChild(translateBtn);
      controls.appendChild(restoreBtn);
      panel.appendChild(controls);

      if (!statusEl) {
        statusEl = doc.createElement("p");
        statusEl.className = "naru-page-translate-status";
        statusEl.setAttribute("role", "status");
        statusEl.setAttribute("data-role", "page-translate-status");
        panel.appendChild(statusEl);
      }

      replaceChildrenCompat(options.container, panel);
      renderUi("번역할 언어를 선택해 주세요.");
    }

    /** @param {number | undefined} explicitTabId */
    function buildTabField(explicitTabId) {
      const candidate =
        explicitTabId !== undefined ? explicitTabId : getTabId ? getTabId() : undefined;
      if (typeof candidate === "number" && Number.isSafeInteger(candidate) && candidate > 0) {
        return { tab_id: candidate };
      }
      return {};
    }

    /**
     * Requests full-page translation from the native host bridge.
     * Enforces synchronous `isTrustedActivation` before any `await`.
     * @param {{ isTrusted?: boolean } | null | undefined} event
     * @param {string} [requestedLang]
     * @param {number} [tabId]
     */
    async function translate(event, requestedLang, tabId) {
      if (!isTrustedActivation(event, win)) {
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "untrusted_activation",
        };
      }
      if (busy) {
        return {
          ok: false,
          state: /** @type {"translating"} */ ("translating"),
          targetLang,
          translatedCount,
          limitReached,
          reason: "busy",
        };
      }
      const selectedLang = validateTargetLang(
        requestedLang !== undefined ? requestedLang : selectEl ? selectEl.value : initialLang
      );
      if (!selectedLang) {
        lastReason = "invalid_target_lang";
        renderUi("지원하지 않는 대상 언어입니다.", true);
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "invalid_target_lang",
        };
      }

      const transport = resolveHostTranslateTransport(options, win);
      if (!transport) {
        lastReason = "host_transport_unavailable";
        renderUi("페이지 번역 호스트 연결을 사용할 수 없습니다.", true);
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "host_transport_unavailable",
        };
      }

      const prevState = state;
      const prevLang = targetLang;
      const prevCount = translatedCount;
      busy = true;
      state = "translating";
      lastReason = null;
      renderUi("페이지를 번역하는 중입니다...");

      try {
        const reply = await transport({
          action: "translate",
          target_lang: selectedLang,
          ...buildTabField(tabId),
        });
        const normalized = normalizeHostReply(reply, prevState, prevLang, prevCount);
        state = normalized.state;
        targetLang = normalized.targetLang;
        translatedCount = normalized.translatedCount;
        limitReached = normalized.limitReached;
        lastReason = normalized.reason ?? null;

        if (!normalized.ok) {
          const msg = lastReason
            ? `번역 실패: ${lastReason}`
            : "페이지를 번역하지 못했습니다.";
          renderUi(msg, true);
        } else if (state === "translated") {
          const limitNote = limitReached ? " (일부 최대 노드 제한 적용)" : "";
          renderUi(
            `${targetLang || selectedLang} 번역 완료 (${translatedCount}개)${limitNote}`
          );
        } else {
          renderUi("번역할 일반 텍스트가 없습니다.");
        }
        return normalized;
      } catch (err) {
        state = prevState;
        targetLang = prevLang;
        translatedCount = prevCount;
        const msg =
          err instanceof Error && err.message
            ? sanitizeDisplayText(err.message)
            : "translation_failed";
        lastReason = msg || "translation_failed";
        renderUi(`번역 요청 오류: ${lastReason}`, true);
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: lastReason,
        };
      } finally {
        busy = false;
        if (translateBtn) translateBtn.disabled = false;
        if (restoreBtn) restoreBtn.disabled = state !== "translated";
        if (selectEl) selectEl.disabled = false;
      }
    }

    /**
     * Requests lossless restoration of original text nodes from the native host bridge.
     * Enforces synchronous `isTrustedActivation` before any `await`.
     * @param {{ isTrusted?: boolean } | null | undefined} event
     * @param {number} [tabId]
     */
    async function restore(event, tabId) {
      if (!isTrustedActivation(event, win)) {
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "untrusted_activation",
        };
      }
      if (busy) {
        return {
          ok: false,
          state: /** @type {"translating"} */ ("translating"),
          targetLang,
          translatedCount,
          limitReached,
          reason: "busy",
        };
      }
      const transport = resolveHostTranslateTransport(options, win);
      if (!transport) {
        lastReason = "host_transport_unavailable";
        renderUi("페이지 번역 호스트 연결을 사용할 수 없습니다.", true);
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "host_transport_unavailable",
        };
      }

      const prevState = state;
      const prevLang = targetLang;
      const prevCount = translatedCount;
      busy = true;
      lastReason = null;
      renderUi("원문으로 복원하는 중입니다...");

      try {
        const reply = await transport({
          action: "restore",
          ...buildTabField(tabId),
        });
        const normalized = normalizeHostReply(reply, prevState, prevLang, prevCount);
        state = normalized.state;
        targetLang = normalized.targetLang;
        translatedCount = normalized.translatedCount;
        limitReached = normalized.limitReached;
        lastReason = normalized.reason ?? null;

        if (normalized.ok) {
          renderUi("원문으로 복원했습니다.");
        } else {
          renderUi(`복원 실패: ${lastReason || "restore_failed"}`, true);
        }
        return normalized;
      } catch (err) {
        const msg =
          err instanceof Error && err.message
            ? sanitizeDisplayText(err.message)
            : "restore_failed";
        lastReason = msg || "restore_failed";
        renderUi(`복원 요청 오류: ${lastReason}`, true);
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: lastReason,
        };
      } finally {
        busy = false;
        if (translateBtn) translateBtn.disabled = false;
        if (restoreBtn) restoreBtn.disabled = state !== "translated";
        if (selectEl) selectEl.disabled = false;
      }
    }

    /**
     * Queries read-only translation status for the active or specified tab.
     * @param {number} [tabId]
     */
    async function refreshStatus(tabId) {
      if (busy) {
        return getState();
      }
      const transport = resolveHostTranslateTransport(options, win);
      if (!transport) {
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "host_transport_unavailable",
        };
      }
      try {
        const reply = await transport({
          action: "status",
          ...buildTabField(tabId),
        });
        if (busy) {
          return getState();
        }
        const normalized = normalizeHostReply(reply, "idle", null, 0);
        if (normalized.ok) {
          state = normalized.state;
          targetLang = normalized.targetLang;
          translatedCount = normalized.translatedCount;
          limitReached = normalized.limitReached;
          lastReason = normalized.reason ?? null;
          if (state === "translated") {
            renderUi(`${targetLang || ""} 번역됨 (${translatedCount}개)`.trim());
          } else {
            renderUi("번역할 언어를 선택해 주세요.");
          }
        }
        return normalized;
      } catch {
        return {
          ok: false,
          state,
          targetLang,
          translatedCount,
          limitReached,
          reason: "status_failed",
        };
      }
    }

    function getState() {
      return {
        busy,
        state,
        targetLang,
        translatedCount,
        limitReached,
        lastReason,
      };
    }

    return {
      translate,
      restore,
      refreshStatus,
      getState,
    };
  }

  const exported = Object.freeze({
    MAX_BATCH_NODES,
    MAX_BATCH_CHARS,
    MAX_PAGE_NODES,
    SKIP_ANCESTOR_TAGS,
    ALLOWED_TARGET_LANGS,
    isTrustedActivation,
    sanitizeDisplayText,
    checkTranslatablePage,
    shouldSkipTextNode,
    createPageTranslator,
    validateTargetLang,
    createHostPageTranslateController,
  });

  if (typeof root !== "undefined") {
    /** @type {any} */ (root).NaruPageTranslate = exported;
  }
  if (typeof module === "object" && module.exports) {
    module.exports = exported;
  }
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
