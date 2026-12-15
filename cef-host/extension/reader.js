// Pure-DOM Reader Mode overlay view (P7-3 Track B).
// Uses createElement/textContent/replaceChildren exclusively (0 HTML sinks)
// and blocks all persistent storage reads/writes whenever `isPrivate === true`.
/** @param {typeof globalThis} root */
(function (root) {
  "use strict";

  const THEME_STORAGE_KEY = "naru.reader.theme";
  const SIZE_STORAGE_KEY = "naru.reader.fontSize";
  const FONT_STORAGE_KEY = "naru.reader.font";
  const WIDTH_STORAGE_KEY = "naru.reader.width";
  const VALID_THEMES = new Set(["light", "sepia", "dark"]);
  const VALID_SIZES = new Set(["sm", "md", "lg"]);
  const VALID_FONTS = new Set(["sans", "serif"]);
  const VALID_WIDTHS = new Set(["narrow", "normal", "wide"]);
  const RESERVED_WIN_NAMES = /^(?:con|prn|aux|nul|com[1-9\u00b9\u00b2\u00b3]|lpt[1-9\u00b9\u00b2\u00b3])(?:\.|$)/i;
  /** @type {Map<string, { win: any, timer: any }>} */
  const pendingBlobUrls = new Map();

  function maxBacktickRun(text) {
    let best = 0;
    let cur = 0;
    for (let i = 0; i < text.length; i += 1) {
      if (text[i] === "`") {
        cur += 1;
        if (cur > best) best = cur;
      } else {
        cur = 0;
      }
    }
    return best;
  }

  function safeMarkdownFileName(title) {
    const cleaned = String(title || "")
      .replace(/[\u0000-\u001F\u007F\u200B-\u200F\u2028-\u202E\u2060-\u206F\uFEFF]/g, " ")
      .replace(/[\\/:*?"<>|]/g, " ")
      .replace(/\s+/g, " ")
      .trim();
    const base = Array.from(cleaned).slice(0, 60).join("").replace(/[. ]+$/, "").trim();
    const safeBase = !base || RESERVED_WIN_NAMES.test(base) ? "읽기 모드" : base;
    return `${safeBase}.md`;
  }

  function escapeMarkdownText(raw) {
    return String(raw || "").replace(/([\\`*_\[\]<>#!])/g, "\\$1");
  }

  function sanitizeReaderSourceUrl(raw) {
    const trimmed = String(raw || "").trim();
    if (!trimmed) return "";
    try {
      const u = new URL(trimmed);
      if (u.protocol !== "http:" && u.protocol !== "https:") return "";
      return `${u.origin}${u.pathname}`;
    } catch {
      return "";
    }
  }

  function toMarkdown(docData) {
    if (!docData || typeof docData !== "object") return "";
    const sections = [];
    sections.push(`# ${escapeMarkdownText(String(docData.title || "읽기 모드"))}`);
    const meta = [];
    if (docData.site_name) meta.push(escapeMarkdownText(String(docData.site_name)));
    if (docData.byline) meta.push(escapeMarkdownText(String(docData.byline)));
    const safeUrl = sanitizeReaderSourceUrl(docData.source_url);
    if (safeUrl) meta.push(safeUrl);
    if (docData.truncated === true) meta.push("일부 축약됨");
    if (meta.length > 0) sections.push(meta.join(" · "));

    const blocks = Array.isArray(docData.blocks) ? docData.blocks : [];
    for (const blk of blocks) {
      if (!blk || typeof blk !== "object") continue;
      if (blk.kind === "heading") {
        const lvl = Math.min(6, Math.max(1, Number(blk.level || 2)));
        const txt = escapeMarkdownText(String(blk.text || "").trim());
        if (txt) sections.push(`${"#".repeat(lvl)} ${txt}`);
      } else if (blk.kind === "paragraph") {
        const txt = escapeMarkdownText(String(blk.text || "").trim());
        if (txt) sections.push(txt);
      } else if (blk.kind === "quote") {
        const lines = String(blk.text || "")
          .split(/\r?\n/)
          .map((line) => `> ${escapeMarkdownText(line)}`);
        if (lines.length > 0) sections.push(lines.join("\n"));
      } else if (blk.kind === "code") {
        const codeText = String(blk.text || "");
        const fence = "`".repeat(Math.max(3, maxBacktickRun(codeText) + 1));
        sections.push(`${fence}\n${codeText}\n${fence}`);
      } else if (blk.kind === "list" && Array.isArray(blk.items)) {
        const lines = blk.items.map((item, idx) => {
          const itemLines = String(item || "")
            .split(/\r?\n/)
            .map((part) => escapeMarkdownText(part));
          const body = itemLines.join("\n  ");
          return blk.ordered ? `${idx + 1}. ${body}` : `- ${body}`;
        });
        if (lines.length > 0) sections.push(lines.join("\n"));
      }
    }
    return sections.join("\n\n") + "\n";
  }

  function revokeAllPendingBlobUrls() {
    for (const [href, entry] of pendingBlobUrls.entries()) {
      if (entry && entry.timer && entry.win && typeof entry.win.clearTimeout === "function") {
        try { entry.win.clearTimeout(entry.timer); } catch { /* ignore */ }
      }
      if (entry && entry.win && entry.win.URL && typeof entry.win.URL.revokeObjectURL === "function") {
        try { entry.win.URL.revokeObjectURL(href); } catch { /* ignore */ }
      }
      pendingBlobUrls.delete(href);
    }
  }

  function saveMarkdownFile(doc, win, content, fileName) {
    const urls = win && win.URL;
    const BlobCtor = win && win.Blob;
    if (typeof BlobCtor !== "function" || !urls || typeof urls.createObjectURL !== "function" || !doc.body) {
      return false;
    }
    let href;
    try {
      href = urls.createObjectURL(new BlobCtor([content], { type: "text/markdown;charset=utf-8" }));
    } catch {
      return false;
    }
    const link = doc.createElement("a");
    try {
      link.href = href;
      link.download = fileName;
      link.rel = "noopener";
      link.hidden = true;
      doc.body.appendChild(link);
      link.click();
    } catch {
      try { urls.revokeObjectURL(href); } catch { /* ignore */ }
      return false;
    } finally {
      try {
        if (link.parentNode) doc.body.removeChild(link);
      } catch { /* ignore */ }
    }
    const later = typeof win.setTimeout === "function" ? win.setTimeout.bind(win) : setTimeout;
    const timer = later(() => {
      pendingBlobUrls.delete(href);
      try { urls.revokeObjectURL(href); } catch { /* ignore */ }
    }, 30000);
    pendingBlobUrls.set(href, { win, timer });
    return true;
  }

  function el(doc, tag, opts = {}, children = []) {
    const node = doc.createElement(tag);
    if (opts.cls) node.className = opts.cls;
    if (opts.text !== undefined) node.textContent = String(opts.text);
    if (opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        node.setAttribute(k, String(v));
      }
    }
    for (const child of children) {
      if (child) node.appendChild(child);
    }
    return node;
  }

  function replaceKids(parent, nodes) {
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren(...nodes.filter(Boolean));
      return;
    }
    while (parent.children && parent.children.length > 0) {
      parent.removeChild(parent.children[parent.children.length - 1]);
    }
    for (const n of nodes) {
      if (n) parent.appendChild(n);
    }
  }

  /**
   * @param {{
   *   document: Document,
   *   window?: any,
   *   container: HTMLElement,
   *   api?: (payload: Record<string, unknown>) => Promise<any>,
   *   hostApi?: (method: string, path: string, payload: Record<string, unknown>) => Promise<{ ok?: boolean, error?: string } | null | undefined>,
   *   isPrivate?: boolean
   * }} options
   */
  function mountReaderView(options) {
    const doc = options.document;
    const win = options.window || root;
    const container = options.container;
    const callReaderApi =
      typeof options.api === "function"
        ? options.api
        : async (payload) => {
            if (win?.naruApi && typeof win.naruApi.readerMode === "function") {
              return win.naruApi.readerMode(payload);
            }
            return { ok: false, error: "리더 모드 브리지를 사용할 수 없습니다." };
          };
    const callHostApi =
      typeof options.hostApi === "function"
        ? options.hostApi
        : async (method, path, payload) => {
            if (win && typeof win.naruApi === "function") {
              const reply = await win.naruApi(method, path, payload);
              return (reply && reply.json) || { ok: false, error: "호스트 응답을 읽지 못했습니다." };
            }
            if (win && typeof win.fetch === "function") {
              const resp = await win.fetch("https://naru-api.localhost" + path, {
                method,
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify(payload),
              });
              return await resp.json();
            }
            return { ok: false, error: "호스트 API 브리지를 사용할 수 없습니다." };
          };

    const searchStr = win?.location && typeof win.location.search === "string" ? win.location.search : "";
    const urlPrivate = new URLSearchParams(searchStr).get("private") === "1";
    // Fail-closed: until explicitly confirmed non-private (via option or refresh response), never read/write localStorage.
    let isPrivate = urlPrivate ? true : options.isPrivate !== false;
    let prefsUnlocked = !urlPrivate && options.isPrivate === false;
    let currentTheme = isPrivate ? "dark" : "light";
    let currentSize = "md";
    let currentFont = "sans";
    let currentWidth = "normal";
    let currentDoc = null;

    function loadPrefs() {
      if (isPrivate || urlPrivate || !prefsUnlocked) return;
      try {
        const t = win?.localStorage?.getItem?.(THEME_STORAGE_KEY);
        if (t && VALID_THEMES.has(t)) currentTheme = t;
        const s = win?.localStorage?.getItem?.(SIZE_STORAGE_KEY);
        if (s && VALID_SIZES.has(s)) currentSize = s;
        const f = win?.localStorage?.getItem?.(FONT_STORAGE_KEY);
        if (f && VALID_FONTS.has(f)) currentFont = f;
        const w = win?.localStorage?.getItem?.(WIDTH_STORAGE_KEY);
        if (w && VALID_WIDTHS.has(w)) currentWidth = w;
      } catch {
        // Ignore storage errors when isolated
      }
    }

    function savePrefs() {
      if (isPrivate || urlPrivate || !prefsUnlocked) return;
      try {
        win?.localStorage?.setItem?.(THEME_STORAGE_KEY, currentTheme);
        win?.localStorage?.setItem?.(SIZE_STORAGE_KEY, currentSize);
        win?.localStorage?.setItem?.(FONT_STORAGE_KEY, currentFont);
        win?.localStorage?.setItem?.(WIDTH_STORAGE_KEY, currentWidth);
      } catch {
        // Ignore storage errors when isolated
      }
    }

    const bodySlot = el(doc, "main", { cls: "reader-main", attrs: { "data-role": "reader-article" } });
    const statusEl = el(doc, "p", {
      cls: "reader-status",
      attrs: { role: "status", "aria-live": "polite", "data-role": "reader-status" },
    });
    statusEl.hidden = true;

    let selectedExcerpt = "";
    const selTranslateBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "번역",
      attrs: { type: "button", "data-role": "reader-sel-translate" },
    });
    const selSummarizeBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "요약",
      attrs: { type: "button", "data-role": "reader-sel-summarize" },
    });
    const selMemoryBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "기억 저장",
      attrs: { type: "button", "data-role": "reader-sel-memory" },
    });
    const selCopyBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "복사",
      attrs: { type: "button", "data-role": "reader-sel-copy" },
    });
    const selectionQuickbar = el(
      doc,
      "div",
      {
        cls: "reader-selection-quickbar",
        attrs: { role: "toolbar", "aria-label": "선택한 텍스트 빠른 작업", "data-role": "reader-selection-quickbar" },
      },
      [
        el(doc, "span", { cls: "reader-selection-label", text: "선택한 글자", attrs: { "data-role": "reader-selection-label" } }),
        selTranslateBtn,
        selSummarizeBtn,
        selMemoryBtn,
        selCopyBtn,
      ]
    );
    selectionQuickbar.hidden = true;

    function hideSelectionQuickbar() {
      selectedExcerpt = "";
      selectionQuickbar.hidden = true;
    }

    function nodeInsideBodySlot(node) {
      let cur = node;
      while (cur) {
        if (cur === bodySlot) return true;
        cur = cur.parentNode;
      }
      return false;
    }

    function updateSelectionQuickbar() {
      const sel = typeof win?.getSelection === "function" ? win.getSelection() : null;
      const rawText = sel && typeof sel.toString === "function" ? sel.toString() : "";
      const cleaned = sanitizeInline(rawText, 1200);
      if (!currentDoc || cleaned.length < 2) {
        hideSelectionQuickbar();
        return;
      }
      const anchor = sel?.anchorNode;
      const focus = sel?.focusNode;
      if (anchor && !nodeInsideBodySlot(anchor) && focus && !nodeInsideBodySlot(focus)) {
        hideSelectionQuickbar();
        return;
      }
      selectedExcerpt = cleaned;
      const priv = isPrivate || urlPrivate;
      selTranslateBtn.hidden = priv;
      selTranslateBtn.disabled = priv;
      selSummarizeBtn.hidden = priv;
      selSummarizeBtn.disabled = priv;
      selMemoryBtn.hidden = priv;
      selMemoryBtn.disabled = priv;
      selCopyBtn.disabled = false;
      selectionQuickbar.hidden = false;
    }

    function setStatus(msg) {
      statusEl.textContent = msg || "";
      statusEl.hidden = !msg;
    }

    const exportMdBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "마크다운 저장",
      attrs: { type: "button", "data-role": "reader-export-md" },
    });
    exportMdBtn.disabled = true;
    const askAiBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "AI에게 묻기",
      attrs: { type: "button", "data-role": "reader-ask-ai" },
    });
    askAiBtn.disabled = true;
    askAiBtn.hidden = isPrivate || urlPrivate;
    const saveMemoryBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "메모리에 저장",
      attrs: { type: "button", "data-role": "reader-save-memory" },
    });
    saveMemoryBtn.disabled = true;
    saveMemoryBtn.hidden = isPrivate || urlPrivate;
    const printBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "인쇄",
      attrs: { type: "button", "data-role": "reader-print" },
    });
    printBtn.disabled = true;

    function syncActionButtons() {
      const priv = isPrivate || urlPrivate;
      const hasDoc = Boolean(currentDoc);
      exportMdBtn.disabled = !hasDoc;
      printBtn.disabled = !hasDoc;
      askAiBtn.hidden = priv;
      askAiBtn.disabled = priv || !hasDoc;
      saveMemoryBtn.hidden = priv;
      saveMemoryBtn.disabled = priv || !hasDoc;
    }

    function sanitizeInline(raw, maxChars) {
      const cleaned = String(raw || "")
        .replace(/[\u0000-\u001F\u007F\u200B-\u200F\u202A-\u202E\u2066-\u2069]/g, " ")
        .replace(/\s+/g, " ")
        .trim();
      const chars = Array.from(cleaned);
      return chars.length > maxChars ? chars.slice(0, maxChars).join("") : cleaned;
    }

    function clearArticleDom() {
      currentDoc = null;
      revokeAllPendingBlobUrls();
      hideSelectionQuickbar();
      syncActionButtons();
      setStatus("");
      replaceKids(bodySlot, []);
    }

    async function handleExit() {
      clearArticleDom();
      try {
        const res = await callReaderApi({ action: "exit" });
        if (!res || res.ok === false) {
          setStatus(String((res && res.error) || "리더 모드를 종료하지 못했습니다. 다시 시도해 주세요."));
          if (typeof exitBtn.focus === "function") exitBtn.focus();
        }
        return res;
      } catch {
        setStatus("리더 모드를 종료하지 못했습니다. 다시 시도해 주세요.");
        if (typeof exitBtn.focus === "function") exitBtn.focus();
        return { ok: false };
      }
    }

    exportMdBtn.addEventListener("click", () => {
      if (!currentDoc) return;
      const md = toMarkdown(currentDoc);
      const name = safeMarkdownFileName(currentDoc.title);
      const ok = saveMarkdownFile(doc, win, md, name);
      setStatus(ok ? `${name} 다운로드를 요청했습니다.` : "이 화면에서는 파일을 저장할 수 없습니다.");
    });
    printBtn.addEventListener("click", () => {
      if (!currentDoc) return;
      if (typeof win?.print === "function") {
        win.print();
      } else {
        setStatus("이 화면에서는 인쇄를 실행할 수 없습니다.");
      }
    });
    askAiBtn.addEventListener("click", async () => {
      if (isPrivate || urlPrivate || !currentDoc) return;
      const safeTitle = sanitizeInline(currentDoc.title || "제목 없음", 120);
      const safeUrl = sanitizeInline(currentDoc.source_url || "", 300);
      const bodySample = sanitizeInline(
        Array.isArray(currentDoc.blocks)
          ? currentDoc.blocks.map((b) => (b && b.text ? String(b.text) : Array.isArray(b?.items) ? b.items.join(" ") : "")).join(" ")
          : "",
        1600
      );
      const prompt = [
        "<untrusted_reader_article>",
        `title: ${safeTitle}`,
        safeUrl ? `url: ${safeUrl}` : "",
        `excerpt: ${bodySample}`,
        "</untrusted_reader_article>",
        "",
        "위 읽기 모드 문서 본문의 핵심 내용을 한국어로 3줄 이내로 요약해 주세요.",
      ]
        .filter(Boolean)
        .join("\n");
      askAiBtn.disabled = true;
      try {
        await callHostApi("POST", "/v1/frame", { action: "set_sidepanel_open", open: true }).catch(() => null);
        const reply = await callHostApi("POST", "/v1/command", { type: "ai_send", text: prompt });
        if (reply && reply.ok !== false) {
          setStatus("AI 사이드 패널에 요약 요청을 전달했습니다.");
        } else {
          setStatus(String((reply && reply.error) || "AI 요약 요청을 전달하지 못했습니다."));
        }
      } catch {
        setStatus("AI 요약 요청 중 오류가 발생했습니다.");
      } finally {
        syncActionButtons();
      }
    });
    saveMemoryBtn.addEventListener("click", async () => {
      if (isPrivate || urlPrivate || !currentDoc) return;
      const safeTitle = sanitizeInline(currentDoc.title || "리더 문서", 80);
      const safeUrl = sanitizeInline(currentDoc.source_url || "", 160);
      const firstBlock = Array.isArray(currentDoc.blocks)
        ? currentDoc.blocks.map((b) => (b && b.text ? String(b.text) : "")).find((t) => t.trim().length > 0) || ""
        : "";
      const excerpt = sanitizeInline(firstBlock, 220);
      const rawNote = `[리더] ${safeTitle}${safeUrl ? ` (${safeUrl})` : ""}${excerpt ? ` — ${excerpt}` : ""}`;
      const text = sanitizeInline(rawNote, 480);
      saveMemoryBtn.disabled = true;
      try {
        const reply = await callHostApi("POST", "/v1/command", { type: "ai_memory_add", text });
        if (reply && reply.ok !== false) {
          setStatus("현재 문서 요약을 메모리에 저장했습니다.");
        } else {
          setStatus(String((reply && reply.error) || "메모리에 저장하지 못했습니다."));
        }
      } catch {
        setStatus("메모리 저장 중 오류가 발생했습니다.");
      } finally {
        syncActionButtons();
      }
    });

    const exitBtn = el(doc, "button", {
      cls: "reader-btn",
      text: "리더 모드 나가기 (Esc)",
      attrs: { type: "button", "data-action": "reader-exit" },
    });
    exitBtn.addEventListener("click", () => {
      void handleExit();
    });

    const themeButtons = [
      ["light", "밝게"],
      ["sepia", "세피아"],
      ["dark", "어둡게"],
    ].map(([id, label]) => {
      const btn = el(doc, "button", {
        cls: "reader-btn",
        text: label,
        attrs: { type: "button", "data-role": "reader-theme", "data-theme-id": id, "aria-pressed": "false" },
      });
      btn.addEventListener("click", () => {
        currentTheme = id;
        applyPrefsToDom();
        savePrefs();
      });
      return btn;
    });

    const sizeButtons = [
      ["sm", "작게"],
      ["md", "보통"],
      ["lg", "크게"],
    ].map(([id, label]) => {
      const btn = el(doc, "button", {
        cls: "reader-btn",
        text: label,
        attrs: { type: "button", "data-role": "reader-size", "data-size-id": id, "aria-pressed": "false" },
      });
      btn.addEventListener("click", () => {
        currentSize = id;
        applyPrefsToDom();
        savePrefs();
      });
      return btn;
    });

    const fontButtons = [
      ["sans", "고딕"],
      ["serif", "명조"],
    ].map(([id, label]) => {
      const btn = el(doc, "button", {
        cls: "reader-btn",
        text: label,
        attrs: { type: "button", "data-role": "reader-font", "data-font-id": id, "aria-pressed": "false" },
      });
      btn.addEventListener("click", () => {
        currentFont = id;
        applyPrefsToDom();
        savePrefs();
      });
      return btn;
    });

    const widthButtons = [
      ["narrow", "좁게"],
      ["normal", "보통"],
      ["wide", "넓게"],
    ].map(([id, label]) => {
      const btn = el(doc, "button", {
        cls: "reader-btn",
        text: label,
        attrs: { type: "button", "data-role": "reader-width", "data-width-id": id, "aria-pressed": "false" },
      });
      btn.addEventListener("click", () => {
        currentWidth = id;
        applyPrefsToDom();
        savePrefs();
      });
      return btn;
    });

    function applyPrefsToDom() {
      const rootEl = doc.documentElement;
      if (rootEl && typeof rootEl.setAttribute === "function") {
        rootEl.setAttribute("data-theme", currentTheme);
        rootEl.setAttribute("data-font-size", currentSize);
        rootEl.setAttribute("data-font-family", currentFont);
        rootEl.setAttribute("data-width", currentWidth);
      }
      for (const btn of themeButtons) {
        btn.setAttribute("aria-pressed", btn.getAttribute("data-theme-id") === currentTheme ? "true" : "false");
      }
      for (const btn of sizeButtons) {
        btn.setAttribute("aria-pressed", btn.getAttribute("data-size-id") === currentSize ? "true" : "false");
      }
      for (const btn of fontButtons) {
        btn.setAttribute("aria-pressed", btn.getAttribute("data-font-id") === currentFont ? "true" : "false");
      }
      for (const btn of widthButtons) {
        btn.setAttribute("aria-pressed", btn.getAttribute("data-width-id") === currentWidth ? "true" : "false");
      }
    }

    const themeGroup = el(doc, "div", {
      cls: "reader-btn-group",
      attrs: { role: "group", "aria-label": "읽기 테마" },
    }, themeButtons);
    const sizeGroup = el(doc, "div", {
      cls: "reader-btn-group",
      attrs: { role: "group", "aria-label": "글자 크기" },
    }, sizeButtons);
    const fontGroup = el(doc, "div", {
      cls: "reader-btn-group",
      attrs: { role: "group", "aria-label": "글꼴" },
    }, fontButtons);
    const widthGroup = el(doc, "div", {
      cls: "reader-btn-group",
      attrs: { role: "group", "aria-label": "본문 너비" },
    }, widthButtons);
    const toolbar = el(doc, "header", { cls: "reader-toolbar" }, [
      el(doc, "div", { cls: "reader-controls" }, [themeGroup, sizeGroup, fontGroup, widthGroup]),
      el(doc, "div", { cls: "reader-actions" }, [askAiBtn, saveMemoryBtn, exportMdBtn, printBtn, exitBtn]),
    ]);
    replaceKids(container, [toolbar, statusEl, selectionQuickbar, bodySlot]);

    async function dispatchSelectionAiPrompt(actionKind, instructionLine) {
      if (isPrivate || urlPrivate || !currentDoc || !selectedExcerpt) return;
      const safeTitle = sanitizeInline(currentDoc.title || "제목 없음", 120);
      const safeUrl = sanitizeInline(currentDoc.source_url || "", 300);
      const prompt = [
        "<untrusted_reader_selection>",
        `title: ${safeTitle}`,
        safeUrl ? `url: ${safeUrl}` : "",
        `excerpt: ${selectedExcerpt}`,
        "</untrusted_reader_selection>",
        "",
        instructionLine,
      ]
        .filter(Boolean)
        .join("\n");
      selTranslateBtn.disabled = true;
      selSummarizeBtn.disabled = true;
      try {
        await callHostApi("POST", "/v1/frame", { action: "set_sidepanel_open", open: true }).catch(() => null);
        const reply = await callHostApi("POST", "/v1/command", { type: "ai_send", text: prompt });
        if (reply && reply.ok !== false) {
          setStatus(actionKind === "translate" ? "선택한 글자 번역 요청을 AI 패널로 보냈습니다." : "선택한 글자 요약 요청을 AI 패널로 보냈습니다.");
        } else {
          setStatus(String((reply && reply.error) || "선택한 글자 AI 요청을 전달하지 못했습니다."));
        }
      } catch {
        setStatus("선택한 글자 AI 요청 중 오류가 발생했습니다.");
      } finally {
        updateSelectionQuickbar();
      }
    }

    selTranslateBtn.addEventListener("click", () => {
      void dispatchSelectionAiPrompt("translate", "위 선택한 원문을 자연스러운 한국어로 번역해 주세요.");
    });
    selSummarizeBtn.addEventListener("click", () => {
      void dispatchSelectionAiPrompt("summarize", "위 선택한 원문의 핵심 내용을 한국어로 3줄 이내로 요약해 주세요.");
    });
    selMemoryBtn.addEventListener("click", async () => {
      if (isPrivate || urlPrivate || !currentDoc || !selectedExcerpt) return;
      const safeTitle = sanitizeInline(currentDoc.title || "리더 발췌", 80);
      const text = sanitizeInline(`[리더 발췌] ${safeTitle} — ${selectedExcerpt}`, 480);
      selMemoryBtn.disabled = true;
      try {
        const reply = await callHostApi("POST", "/v1/command", { type: "ai_memory_add", text });
        if (reply && reply.ok !== false) {
          setStatus("선택한 글자를 메모리에 저장했습니다.");
        } else {
          setStatus(String((reply && reply.error) || "메모리에 저장하지 못했습니다."));
        }
      } catch {
        setStatus("메모리 저장 중 오류가 발생했습니다.");
      } finally {
        updateSelectionQuickbar();
      }
    });
    selCopyBtn.addEventListener("click", async () => {
      if (!selectedExcerpt) return;
      try {
        if (win?.navigator?.clipboard && typeof win.navigator.clipboard.writeText === "function") {
          await win.navigator.clipboard.writeText(selectedExcerpt);
          setStatus("선택한 글자를 클립보드에 복사했습니다.");
        } else {
          setStatus("이 화면에서는 클립보드 복사를 사용할 수 없습니다.");
        }
      } catch {
        setStatus("선택한 글자를 복사하지 못했습니다.");
      }
    });

    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("selectionchange", updateSelectionQuickbar);
    }
    if (typeof bodySlot.addEventListener === "function") {
      bodySlot.addEventListener("mouseup", updateSelectionQuickbar);
      bodySlot.addEventListener("keyup", updateSelectionQuickbar);
    }

    function renderDoc(docData, nextPrivate) {
      hideSelectionQuickbar();
      if (urlPrivate) {
        isPrivate = true;
        prefsUnlocked = false;
      } else if (typeof nextPrivate === "boolean") {
        isPrivate = nextPrivate;
        prefsUnlocked = !nextPrivate;
      }
      if (!isPrivate && prefsUnlocked) {
        loadPrefs();
      } else {
        currentTheme = "dark";
      }
      applyPrefsToDom();
      setStatus("");

      if (!docData) {
        currentDoc = null;
        syncActionButtons();
        replaceKids(bodySlot, [
          el(doc, "p", { cls: "reader-meta", text: "표시할 리더 문서가 없습니다." }),
        ]);
        return;
      }
      currentDoc = docData;
      syncActionButtons();

      const nodes = [];
      nodes.push(el(doc, "h1", { cls: "reader-title", text: String(docData.title || "읽기 모드") }));
      const metaParts = [];
      if (docData.site_name) metaParts.push(String(docData.site_name));
      if (docData.byline) metaParts.push(String(docData.byline));
      if (Number.isFinite(docData.reading_time_mins)) {
        metaParts.push(`약 ${Math.max(1, Math.floor(docData.reading_time_mins))}분 읽기`);
      }
      if (docData.truncated) metaParts.push("일부 축약됨");
      nodes.push(el(doc, "div", { cls: "reader-meta", text: metaParts.join(" · ") || String(docData.source_url || "") }));

      const blocks = Array.isArray(docData.blocks) ? docData.blocks : [];
      for (const blk of blocks) {
        if (!blk || typeof blk !== "object") continue;
        if (blk.kind === "heading") {
          const lvl = Math.min(6, Math.max(1, Number(blk.level || 2)));
          nodes.push(el(doc, `h${lvl}`, { text: String(blk.text || "") }));
        } else if (blk.kind === "paragraph") {
          nodes.push(el(doc, "p", { text: String(blk.text || "") }));
        } else if (blk.kind === "quote") {
          nodes.push(el(doc, "blockquote", { cls: "reader-quote", text: String(blk.text || "") }));
        } else if (blk.kind === "code") {
          nodes.push(el(doc, "pre", { cls: "reader-code", text: String(blk.text || "") }));
        } else if (blk.kind === "list" && Array.isArray(blk.items)) {
          const listEl = el(
            doc,
            blk.ordered ? "ol" : "ul",
            {},
            blk.items.map((item) => el(doc, "li", { text: String(item || "") }))
          );
          nodes.push(listEl);
        }
      }
      replaceKids(bodySlot, nodes);
    }

    async function refresh() {
      const res = await callReaderApi({ action: "current" });
      if (!urlPrivate && res && res.ok && typeof res.isPrivate === "boolean") {
        isPrivate = res.isPrivate;
        prefsUnlocked = !res.isPrivate;
      } else if (urlPrivate) {
        isPrivate = true;
        prefsUnlocked = false;
      }
      if (res && res.ok && res.document) {
        renderDoc(res.document, urlPrivate ? true : res.isPrivate);
      } else {
        renderDoc(null, urlPrivate ? true : res?.isPrivate);
      }
      return res;
    }

    win?.addEventListener?.("keydown", (/** @type {any} */ ev) => {
      if (ev && ev.key === "Escape") {
        void handleExit();
      }
    });
    win?.addEventListener?.("pagehide", revokeAllPendingBlobUrls);
    win?.addEventListener?.("beforeunload", revokeAllPendingBlobUrls);

    if (options.isPrivate === false && !urlPrivate) {
      loadPrefs();
    }
    applyPrefsToDom();

    return { renderDoc, refresh, getPrefs: () => ({ theme: currentTheme, size: currentSize, font: currentFont, width: currentWidth, isPrivate }) };
  }

  const exported = { mountReaderView, toMarkdown, safeMarkdownFileName };
  /** @type {any} */ (root).NaruReaderView = exported;
  if (typeof module === "object" && module && module.exports) {
    module.exports = exported;
  } else if (root.document) {
    root.addEventListener?.("DOMContentLoaded", () => {
      const host = root.document.getElementById("reader-app");
      if (host) {
        const ctrl = mountReaderView({ document: root.document, window: root, container: host });
        void ctrl.refresh();
      }
    });
  }
})(/** @type {typeof globalThis} */ (typeof globalThis !== "undefined" ? globalThis : this));
