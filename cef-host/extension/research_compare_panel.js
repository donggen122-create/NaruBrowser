// Multi-tab and PDF comparative research panel (SidePanel pure-DOM view).
// Uses safe DOM construction only, zero hardcoded API paths, and OTR fail-closed guards.
(() => {
  "use strict";

  const MAX_SOURCES = 12;
  const VALID_KINDS = new Set(["web_tab", "pdf_document", "reader_extract"]);
  const KIND_LABELS = Object.freeze({
    web_tab: "웹 탭",
    pdf_document: "PDF 문서",
    reader_extract: "리더/메모",
  });
  const STATUS_LABELS = Object.freeze({
    verified: "확인됨",
    conflict: "상충",
    unverified: "미확인",
  });

  /**
   * Extracts a 1-based PDF/document page number (1..99999) from a citation label.
   * Supports formats like "[S1 p.14]", "p.14", "p14", "14쪽", "page 14".
   * @param {unknown} label
   * @returns {number | null}
   */
  function parseCitationPageNumber(label) {
    if (typeof label !== "string") return null;
    const clean = label.trim();
    if (!clean) return null;
    let match = /(?:^|[\s\[\(,;:])(?:p\.?\s*|page[\s:]+)(\d{1,5})(?:\b|(?=\s*[\]\),;:]))/i.exec(clean);
    if (!match) {
      match = /(?:^|[\s\[\(,;:])(\d{1,5})\s*쪽(?:\s|$|[\]\),;:])/.exec(clean);
    }
    if (!match) return null;
    const num = Number.parseInt(match[1], 10);
    if (!Number.isInteger(num) || num < 1 || num > 99999) return null;
    return num;
  }

  /**
   * Builds a safe http(s) citation jump URL, stripping any prior hash and appending `#page=N`
   * when `pageNumber` is a valid integer in 1..99999. Rejects non-http(s) and opaque URLs.
   * @param {unknown} url
   * @param {unknown} [pageNumber]
   * @returns {string | null}
   */
  function buildCitationJumpUrl(url, pageNumber) {
    if (typeof url !== "string") return null;
    const trimmed = url.trim();
    if (!trimmed || trimmed.length > 4096 || /[\u0000-\u001F\u007F-\u009F\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/.test(trimmed)) {
      return null;
    }
    let parsed;
    try {
      parsed = new URL(trimmed);
    } catch {
      return null;
    }
    if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) {
      return null;
    }
    parsed.hash = "";
    const pageNum = typeof pageNumber === "number" ? pageNumber : null;
    if (pageNum !== null && Number.isInteger(pageNum) && pageNum >= 1 && pageNum <= 99999) {
      parsed.hash = `#page=${pageNum}`;
    }
    return parsed.href;
  }

  /**
   * Neutralizes spreadsheet formula prefixes in CSV cells, including equals,
   * plus, minus, at sign, tab, and carriage return.
   * @param {unknown} raw
   * @returns {string}
   */
  function sanitizeCsvCell(raw) {
    const clean = String(raw ?? "")
      .replace(/[\u0000-\u001F\u007F-\u009F\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 500);
    const neutralized = /^[=+\-@\t\r]/.test(clean) ? "'" + clean : clean;
    return `"${neutralized.replace(/"/g, "\"\"")}"`;
  }

  /**
   * Builds Markdown report text from a host CompareReport payload (or rows fallback).
   * @param {any} report
   * @param {string} [question]
   * @returns {string}
   */
  function buildCompareMarkdown(report, question) {
    if (report && typeof report.markdown === "string" && report.markdown.trim()) {
      const q = typeof question === "string" ? question.trim() : "";
      if (!q) return report.markdown;
      return `> 비교 질문: ${q}\n\n${report.markdown}`;
    }
    const rows = Array.isArray(report?.rows) ? report.rows : [];
    const lines = ["# Naru 다중 자료 비교 보고서", ""];
    if (typeof question === "string" && question.trim()) {
      lines.push(`- 질문: ${question.trim()}`, "");
    }
    lines.push("| 항목 | 상태 | 근거 발췌 |", "|---|---|---|");
    for (const row of rows) {
      const topic = String(row?.topic || "").replace(/\|/g, "\\|");
      const status = STATUS_LABELS[row?.status] || String(row?.status || "미확인");
      const claims = Array.isArray(row?.claims) ? row.claims : [];
      const evidence = claims.length
        ? claims.map((c) => `${String(c?.citation_label || "")} ${String(c?.excerpt || "")}`.trim()).join(" / ")
        : "미확인";
      lines.push(`| ${topic} | ${status} | ${evidence.replace(/\|/g, "\\|")} |`);
    }
    return lines.join("\n") + "\n";
  }

  /**
   * Builds spreadsheet-safe CSV text with formula-injection neutralization.
   * @param {any} report
   * @returns {string}
   */
  function buildCompareCsv(report) {
    if (report && typeof report.csv === "string" && report.csv.trim()) {
      const lines = report.csv.trimEnd().split(/\r?\n/);
      if (lines.length >= 1 && lines[0].startsWith("topic,")) {
        return report.csv;
      }
    }
    const rows = Array.isArray(report?.rows) ? report.rows : [];
    const out = ["topic,status,conflict,summary,citations,excerpts"];
    for (const row of rows) {
      const claims = Array.isArray(row?.claims) ? row.claims : [];
      const citations = claims.map((c) => `${c?.citation_label || ""} (${c?.citation_url || ""})`).join(" ; ");
      const excerpts = claims.length
        ? claims.map((c) => `${c?.citation_label || ""} ${c?.excerpt || ""}`.trim()).join(" | ")
        : "미확인";
      out.push([
        sanitizeCsvCell(row?.topic || ""),
        sanitizeCsvCell(row?.status || "unverified"),
        sanitizeCsvCell(row?.conflict ? "true" : "false"),
        sanitizeCsvCell(row?.summary || ""),
        sanitizeCsvCell(citations),
        sanitizeCsvCell(excerpts),
      ].join(","));
    }
    return out.join("\n") + "\n";
  }

  function replaceKids(parent, nodes) {
    const valid = nodes.filter(Boolean);
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren(...valid);
      return;
    }
    while (parent.children && parent.children.length > 0) {
      parent.removeChild(parent.children[parent.children.length - 1]);
    }
    for (const n of valid) parent.appendChild(n);
  }

  function makeEl(doc, tag, cls, text, attrs) {
    const node = doc.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = String(text);
    if (attrs) {
      for (const [k, v] of Object.entries(attrs)) {
        if (v !== undefined && v !== null) node.setAttribute(k, String(v));
      }
    }
    return node;
  }

  function triggerDownload(doc, win, content, mimeType, fileName) {
    const urls = win && win.URL;
    const BlobCtor = win && win.Blob;
    if (typeof BlobCtor !== "function" || !urls || typeof urls.createObjectURL !== "function" || !doc.body) {
      return false;
    }
    let href = "";
    try {
      href = urls.createObjectURL(new BlobCtor([content], { type: mimeType }));
      const link = doc.createElement("a");
      link.href = href;
      link.download = fileName;
      link.rel = "noopener";
      link.hidden = true;
      doc.body.appendChild(link);
      link.click();
      if (link.parentNode) doc.body.removeChild(link);
      if (typeof win.setTimeout === "function") {
        win.setTimeout(() => {
          try { urls.revokeObjectURL(href); } catch { /* ignore */ }
        }, 15000);
      }
      return true;
    } catch {
      if (href) {
        try { urls.revokeObjectURL(href); } catch { /* ignore */ }
      }
      return false;
    }
  }

  /**
   * @param {{
   *   doc: Document,
   *   win?: any,
   *   container: HTMLElement,
   *   requestCompare: (payload: Record<string, unknown>) => Promise<any>,
   *   onSendToChat?: (markdown: string) => void,
   *   onOpenCitation?: (info: { url: string, jumpUrl: string | null, pageNumber: number | null, sourceId: string, kind: string, title: string }) => void,
   *   isPrivate?: boolean,
   * }} options
   */
  function createResearchComparePanel(options) {
    const { doc, container, requestCompare, onSendToChat, onOpenCitation } = options;
    const win = options.win || globalThis;
    let isPrivate = options.isPrivate === true;
    let busy = false;
    let seqId = 1;
    /** @type {Array<{ id: string, kind: "web_tab" | "pdf_document" | "reader_extract", title: string, url: string, content_text: string, page_label?: string, is_private: boolean, truncated: boolean }>} */
    let sources = [];
    /** @type {Array<{ id: number, title: string, url: string, is_private?: boolean }>} */
    let openTabs = [];
    /** @type {any} */
    let lastPreview = null;
    /** @type {any} */
    let lastReport = null;
    let lastQuestion = "";

    const rootEl = makeEl(doc, "section", "rc-panel", undefined, {
      "data-role": "research-compare-panel",
      "aria-label": "멀티탭 · PDF 리서치 비교",
    });

    const header = makeEl(doc, "div", "rc-head", undefined, {});
    header.appendChild(makeEl(doc, "h2", "rc-title", "리서치 비교"));
    header.appendChild(makeEl(doc, "p", "rc-subtitle muted", "열린 탭과 PDF/문서 발췌를 비교해 근거 인용표와 상충 항목을 정리합니다."));

    const privateNotice = makeEl(
      doc,
      "p",
      "rc-notice rc-notice--warn",
      "비공개(시크릿) 창에서는 리서치 비교와 외부 AI 전달이 차단됩니다.",
      { role: "alert", "data-role": "rc-private-notice" }
    );
    privateNotice.hidden = !isPrivate;

    const statusEl = makeEl(doc, "p", "rc-status muted", "", {
      role: "status",
      "aria-live": "polite",
      "data-role": "rc-status",
    });
    statusEl.hidden = true;

    function setStatus(msg, isError = false) {
      statusEl.textContent = msg || "";
      statusEl.className = isError ? "rc-status rc-status--error" : "rc-status muted";
      statusEl.hidden = !msg;
    }

    // 1. Open tabs picker
    const refreshTabsBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "열린 탭 불러오기", {
      type: "button",
      "data-role": "rc-refresh-tabs",
    });
    const tabListEl = makeEl(doc, "ul", "rc-tab-list", undefined, { "data-role": "rc-tab-list" });
    const tabCard = makeEl(doc, "div", "rc-card", undefined, {});
    tabCard.appendChild(makeEl(doc, "div", "rc-row-between", undefined, {}, ));
    replaceKids(tabCard, [
      (() => {
        const bar = makeEl(doc, "div", "rc-row-between");
        bar.appendChild(makeEl(doc, "strong", "rc-section-label", "열린 웹 탭"));
        bar.appendChild(refreshTabsBtn);
        return bar;
      })(),
      tabListEl,
    ]);

    // 2. Manual / PDF source form
    const kindSel = /** @type {HTMLSelectElement} */ (makeEl(doc, "select", "ui-input", undefined, {
      "aria-label": "자료 종류",
      "data-role": "rc-kind",
    }));
    for (const [val, lbl] of [
      ["web_tab", "웹 탭 발췌"],
      ["pdf_document", "PDF 문서"],
      ["reader_extract", "리더/노트 발췌"],
    ]) {
      const opt = makeEl(doc, "option", undefined, lbl, { value: val });
      kindSel.appendChild(opt);
    }

    const titleIn = /** @type {HTMLInputElement} */ (makeEl(doc, "input", "ui-input", undefined, {
      type: "text",
      placeholder: "자료 제목 (예: RFC 스펙 / 논문 PDF)",
      "aria-label": "자료 제목",
      "data-role": "rc-title",
    }));
    const urlIn = /** @type {HTMLInputElement} */ (makeEl(doc, "input", "ui-input", undefined, {
      type: "url",
      placeholder: "출처 URL (PDF 로컬은 pdf:report.pdf)",
      "aria-label": "출처 URL",
      "data-role": "rc-url",
    }));
    const pageIn = /** @type {HTMLInputElement} */ (makeEl(doc, "input", "ui-input", undefined, {
      type: "text",
      placeholder: "페이지/섹션 표기 (선택, 예: p.12)",
      "aria-label": "페이지 표기",
      "data-role": "rc-page-label",
    }));
    const excerptIn = /** @type {HTMLTextAreaElement} */ (makeEl(doc, "textarea", "ui-input rc-textarea", undefined, {
      rows: "3",
      placeholder: "비교할 핵심 발췌 또는 스펙 텍스트를 붙여넣으세요.",
      "aria-label": "비교 본문 발췌",
      "data-role": "rc-content",
    }));
    const fileInput = /** @type {HTMLInputElement} */ (makeEl(doc, "input", undefined, undefined, {
      type: "file",
      accept: ".txt,.md,.csv,.json",
      "aria-label": "텍스트 파일 불러오기",
      "data-role": "rc-file-input",
    }));
    fileInput.hidden = true;
    const pickFileBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "텍스트 파일 읽기", {
      type: "button",
      "data-role": "rc-pick-file",
    });
    const addSourceBtn = makeEl(doc, "button", "ui-button ui-button--solid ui-button--sm", "자료 추가", {
      type: "submit",
      "data-role": "rc-add-source",
    });

    const manualForm = makeEl(doc, "form", "rc-card rc-form", undefined, { "data-role": "rc-manual-form" });
    const formActions = makeEl(doc, "div", "rc-actions");
    replaceKids(formActions, [pickFileBtn, fileInput, addSourceBtn]);
    replaceKids(manualForm, [
      makeEl(doc, "strong", "rc-section-label", "비교 자료 추가"),
      kindSel,
      titleIn,
      urlIn,
      pageIn,
      excerptIn,
      formActions,
    ]);

    // 3. Added sources + query/topics + Preview & Run
    const sourceListEl = makeEl(doc, "ul", "rc-source-list", undefined, { "data-role": "rc-source-list" });
    const queryIn = /** @type {HTMLInputElement} */ (makeEl(doc, "input", "ui-input", undefined, {
      type: "text",
      placeholder: "비교 질문 (선택, 예: 지연 시간과 보안 차이 비교)",
      "aria-label": "비교 질문",
      "data-role": "rc-query",
    }));
    const topicsIn = /** @type {HTMLInputElement} */ (makeEl(doc, "input", "ui-input", undefined, {
      type: "text",
      placeholder: "핵심 비교 항목 (쉼표 구분, 비우면 자동 추출)",
      "aria-label": "비교 항목",
      "data-role": "rc-topics",
    }));
    const previewBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "전송 전 미리보기", {
      type: "button",
      "data-role": "rc-preview-btn",
    });
    const runBtn = makeEl(doc, "button", "ui-button ui-button--brand ui-button--sm", "비교 실행", {
      type: "button",
      "data-role": "rc-run-btn",
    });
    const previewBox = makeEl(doc, "div", "rc-preview-box", undefined, { "data-role": "rc-preview-box" });
    previewBox.hidden = true;

    const queueCard = makeEl(doc, "div", "rc-card");
    const runActions = makeEl(doc, "div", "rc-actions");
    replaceKids(runActions, [previewBtn, runBtn]);
    replaceKids(queueCard, [
      makeEl(doc, "strong", "rc-section-label", "선택된 비교 자료"),
      sourceListEl,
      queryIn,
      topicsIn,
      runActions,
      previewBox,
    ]);

    // 4. Result area (table, conflicts, citations, exports)
    const tableWrap = makeEl(doc, "div", "rc-table-wrap", undefined, { "data-role": "rc-table" });
    const conflictList = makeEl(doc, "ul", "rc-conflicts", undefined, { "data-role": "rc-conflicts" });
    const citationList = makeEl(doc, "ol", "rc-citations", undefined, { "data-role": "rc-citations" });
    const exportMdBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "Markdown 저장", {
      type: "button",
      "data-role": "rc-export-md",
    });
    const exportCsvBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "CSV 저장", {
      type: "button",
      "data-role": "rc-export-csv",
    });
    const sendChatBtn = makeEl(doc, "button", "ui-button ui-button--solid ui-button--sm", "대화로 보내기", {
      type: "button",
      "data-role": "rc-send-chat",
    });
    const resultCard = makeEl(doc, "div", "rc-card rc-results", undefined, { "data-role": "rc-results" });
    resultCard.hidden = true;
    const exportActions = makeEl(doc, "div", "rc-actions");
    replaceKids(exportActions, [exportMdBtn, exportCsvBtn, sendChatBtn]);
    replaceKids(resultCard, [
      makeEl(doc, "strong", "rc-section-label", "비교 결과 매트릭스"),
      conflictList,
      tableWrap,
      makeEl(doc, "strong", "rc-section-label", "출처 인용"),
      citationList,
      exportActions,
    ]);

    replaceKids(rootEl, [header, privateNotice, statusEl, tabCard, manualForm, queueCard, resultCard]);
    replaceKids(container, [rootEl]);

    function renderTabs() {
      if (isPrivate) {
        replaceKids(tabListEl, [makeEl(doc, "li", "muted", "비공개 창에서는 열린 탭을 불러올 수 없습니다.")]);
        return;
      }
      if (!openTabs.length) {
        replaceKids(tabListEl, [makeEl(doc, "li", "muted", "불러온 열린 웹 탭이 없습니다.")]);
        return;
      }
      const builtRows = openTabs.map((tab) => {
        const li = makeEl(doc, "li", "rc-tab-row");
        const useBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "선택", {
          type: "button",
          "data-role": "rc-use-tab",
          "data-tab-id": String(tab.id),
        });
        useBtn.disabled = busy || isPrivate;
        useBtn.addEventListener("click", () => {
          kindSel.value = "web_tab";
          titleIn.value = String(tab.title || tab.url || "");
          urlIn.value = String(tab.url || "");
          setStatus(`'${titleIn.value}' 탭을 선택했습니다. 비교할 본문 발췌를 입력해 주세요.`);
          if (typeof excerptIn.focus === "function") excerptIn.focus();
        });
        const info = makeEl(doc, "div", "rc-tab-info");
        info.appendChild(makeEl(doc, "span", "rc-tab-title", String(tab.title || "제목 없음")));
        info.appendChild(makeEl(doc, "span", "rc-tab-url muted", String(tab.url || "")));
        replaceKids(li, [info, useBtn]);
        return li;
      });
      replaceKids(tabListEl, builtRows);
    }

    function renderSources() {
      if (!sources.length) {
        replaceKids(sourceListEl, [makeEl(doc, "li", "muted", "추가된 비교 자료가 없습니다.")]);
      } else {
        const nodes = sources.map((src) => {
          const li = makeEl(doc, "li", "rc-source-item", undefined, { "data-source-id": src.id });
          const meta = makeEl(doc, "div", "rc-source-meta");
          meta.appendChild(makeEl(doc, "span", "ui-badge", KIND_LABELS[src.kind] || src.kind));
          meta.appendChild(makeEl(doc, "strong", "rc-source-title", src.title));
          meta.appendChild(makeEl(doc, "span", "muted rc-source-url", `${src.url || ""} · ${src.content_text.length}자`));
          const delBtn = makeEl(doc, "button", "ui-button ui-button--outline ui-button--sm", "제거", {
            type: "button",
            "data-role": "rc-remove-source",
            "data-source-id": src.id,
          });
          delBtn.disabled = busy;
          delBtn.addEventListener("click", () => {
            sources = sources.filter((s) => s.id !== src.id);
            renderSources();
            syncDisabled();
          });
          replaceKids(li, [meta, delBtn]);
          return li;
        });
        replaceKids(sourceListEl, nodes);
      }
    }

    function renderPreview(preview) {
      lastPreview = preview;
      if (!preview) {
        previewBox.hidden = true;
        replaceKids(previewBox, []);
        return;
      }
      previewBox.hidden = false;
      const summary = makeEl(
        doc,
        "p",
        "rc-preview-summary",
        `전송 전 확인: 포함 ${Number(preview.included_count || 0)}건 · 제외 ${Number(preview.excluded_count || 0)}건`
      );
      const list = makeEl(doc, "ul", "rc-preview-list");
      const items = Array.isArray(preview.items) ? preview.items : [];
      replaceKids(
        list,
        items.map((item) => {
          const badge = item.included ? "포함" : "제외";
          const detail = item.included
            ? `[${item.source_id}] ${item.title} (${item.citation_url} · ${item.char_count}자)`
            : `${item.title} — ${item.excluded_reason || "제외됨"}`;
          return makeEl(doc, "li", item.included ? "rc-preview-ok" : "rc-preview-excluded", `[${badge}] ${detail}`);
        })
      );
      replaceKids(previewBox, [summary, list]);
    }

    function renderReport(report) {
      lastReport = report;
      if (!report) {
        resultCard.hidden = true;
        replaceKids(conflictList, []);
        replaceKids(tableWrap, []);
        replaceKids(citationList, []);
        return;
      }
      resultCard.hidden = false;

      const rows = Array.isArray(report.rows) ? report.rows : [];
      const conflicts = rows.filter((r) => r && (r.conflict === true || r.status === "conflict"));
      const conflictItems = conflicts.map((r) =>
        makeEl(doc, "li", "rc-conflict-item", `상충 감지 · ${String(r.topic || "")}: ${String(r.summary || "")}`)
      );
      if (Array.isArray(report.warnings)) {
        for (const w of report.warnings) {
          conflictItems.push(makeEl(doc, "li", "rc-warning-item", String(w || "")));
        }
      }
      replaceKids(conflictList, conflictItems);
      conflictList.hidden = conflictItems.length === 0;

      const table = makeEl(doc, "table", "rc-matrix");
      const thead = makeEl(doc, "thead");
      const headRow = makeEl(doc, "tr");
      replaceKids(headRow, [
        makeEl(doc, "th", undefined, "항목", { scope: "col" }),
        makeEl(doc, "th", undefined, "상태", { scope: "col" }),
        makeEl(doc, "th", undefined, "근거 및 요약", { scope: "col" }),
      ]);
      replaceKids(thead, [headRow]);

      const previewItems = Array.isArray(report.preview?.items) ? report.preview.items : [];
      const included = previewItems.filter((item) => item && item.included);
      const itemBySourceId = new Map();
      const itemByUrl = new Map();
      for (const item of included) {
        if (item.source_id) itemBySourceId.set(String(item.source_id), item);
        if (item.citation_url) itemByUrl.set(String(item.citation_url), item);
      }

      const openCitationEntry = (info) => {
        if (isPrivate) {
          setStatus("비공개(시크릿) 창에서는 출처 열기가 제한됩니다.", true);
          return;
        }
        if (typeof onOpenCitation === "function") {
          onOpenCitation(info);
        }
        if (info.jumpUrl) {
          const pageSuffix = info.pageNumber ? ` (${info.pageNumber}쪽)` : "";
          setStatus(`출처 '${info.title || info.url}'${pageSuffix} 위치로 이동합니다.`);
        } else if (info.pageNumber) {
          setStatus(`로컬 출처 '${info.title || ""}' (${info.pageNumber}쪽)은 웹 URL이 없어 탭으로 열 수 없습니다.`);
        }
      };

      const tbody = makeEl(doc, "tbody");
      const bodyRows = rows.map((row) => {
        const tr = makeEl(doc, "tr", row?.conflict ? "is-conflict" : "");
        const claims = Array.isArray(row?.claims) ? row.claims : [];
        const evidenceCell = makeEl(doc, "td");
        if (claims.length === 0) {
          evidenceCell.textContent = String(row?.summary || "미확인");
        } else {
          const claimNodes = claims.map((c) => {
            const label = String(c?.citation_label || "").trim();
            const excerpt = String(c?.excerpt || "").trim();
            const matched =
              (c?.source_id && itemBySourceId.get(String(c.source_id))) ||
              (c?.citation_url && itemByUrl.get(String(c.citation_url))) ||
              sources.find((s) => s.id === c?.source_id || s.url === c?.citation_url) ||
              null;
            const rawUrl = String(c?.citation_url || matched?.citation_url || matched?.url || "");
            const pageNumber =
              parseCitationPageNumber(label) ??
              parseCitationPageNumber(c?.page_label || matched?.page_label || "");
            const jumpUrl = buildCitationJumpUrl(rawUrl, pageNumber);
            const title = String(c?.title || matched?.title || rawUrl || label);
            const sourceId = String(c?.source_id || matched?.source_id || matched?.id || "");
            const kind = String(c?.kind || matched?.kind || "");

            const line = makeEl(doc, "div", "rc-claim-line");
            if (!isPrivate && (jumpUrl || pageNumber !== null)) {
              const btnLabel = label || (pageNumber ? `p.${pageNumber}` : "출처 열기");
              const jumpBtn = makeEl(doc, "button", "rc-citation-btn", btnLabel, {
                type: "button",
                "data-role": "rc-citation-jump",
                "data-jump-url": jumpUrl || "",
                ...(pageNumber !== null ? { "data-page": String(pageNumber) } : {}),
              });
              jumpBtn.addEventListener("click", () => {
                openCitationEntry({ url: rawUrl, jumpUrl, pageNumber, sourceId, kind, title });
              });
              line.appendChild(jumpBtn);
              if (excerpt) {
                line.appendChild(makeEl(doc, "span", "rc-claim-excerpt", " " + excerpt));
              }
            } else {
              line.textContent = `${label} ${excerpt}`.trim();
            }
            return line;
          });
          replaceKids(evidenceCell, claimNodes);
        }
        replaceKids(tr, [
          makeEl(doc, "td", undefined, String(row?.topic || "")),
          makeEl(doc, "td", undefined, STATUS_LABELS[row?.status] || String(row?.status || "미확인")),
          evidenceCell,
        ]);
        return tr;
      });
      replaceKids(tbody, bodyRows);
      replaceKids(table, [thead, tbody]);
      replaceKids(tableWrap, [table]);

      replaceKids(
        citationList,
        included.map((item) => {
          const rawUrl = String(item.citation_url || "");
          const srcMatch = sources.find((s) => s.id === item.source_id || s.url === rawUrl) || null;
          const pageNumber =
            parseCitationPageNumber(item.page_label || "") ??
            parseCitationPageNumber(srcMatch?.page_label || "") ??
            parseCitationPageNumber(item.title || "");
          const jumpUrl = buildCitationJumpUrl(rawUrl, pageNumber);
          const title = String(item.title || rawUrl || item.source_id || "출처");
          const sourceId = String(item.source_id || "");
          const kind = String(item.kind || srcMatch?.kind || "");
          const li = makeEl(doc, "li", "rc-citation-item");
          if (!isPrivate && (jumpUrl || pageNumber !== null)) {
            const pageTag = pageNumber ? ` p.${pageNumber}` : "";
            const btnText = `[${sourceId}${pageTag}] ${title} (${rawUrl})`;
            const btn = makeEl(doc, "button", "rc-citation-btn", btnText, {
              type: "button",
              "data-role": "rc-citation-jump",
              "data-jump-url": jumpUrl || "",
              ...(pageNumber !== null ? { "data-page": String(pageNumber) } : {}),
            });
            btn.addEventListener("click", () => {
              openCitationEntry({ url: rawUrl, jumpUrl, pageNumber, sourceId, kind, title });
            });
            li.appendChild(btn);
          } else {
            li.textContent = `[${sourceId}] ${title} (${rawUrl})`;
          }
          return li;
        })
      );
    }

    function syncDisabled() {
      const noSources = sources.length === 0;
      const locked = busy || isPrivate;
      privateNotice.hidden = !isPrivate;
      refreshTabsBtn.disabled = locked;
      addSourceBtn.disabled = locked;
      pickFileBtn.disabled = locked;
      previewBtn.disabled = locked || noSources;
      runBtn.disabled = locked || noSources;
      exportMdBtn.disabled = !lastReport;
      exportCsvBtn.disabled = !lastReport;
      sendChatBtn.disabled = locked || !lastReport;
    }

    async function loadOpenTabs() {
      if (isPrivate || busy) return null;
      busy = true;
      syncDisabled();
      try {
        const reply = await requestCompare({ action: "list_tabs" });
        if (reply && reply.ok && Array.isArray(reply.tabs)) {
          openTabs = reply.tabs;
          renderTabs();
          setStatus(`열린 웹 탭 ${openTabs.length}개를 불러왔습니다.`);
          return openTabs;
        }
        if (reply && typeof reply.error === "string" && reply.error.includes("비공개")) {
          isPrivate = true;
          renderTabs();
        }
        setStatus((reply && reply.error) || "열린 탭 목록을 불러오지 못했습니다.", true);
        return null;
      } catch (err) {
        setStatus(err instanceof Error ? err.message : "열린 탭 조회 중 오류가 발생했습니다.", true);
        return null;
      } finally {
        busy = false;
        syncDisabled();
      }
    }

    function addManualSource() {
      if (isPrivate) return false;
      const kind = VALID_KINDS.has(kindSel.value) ? kindSel.value : "pdf_document";
      const title = String(titleIn.value || "").trim() || `자료 ${sources.length + 1}`;
      const url = String(urlIn.value || "").trim() || (kind === "pdf_document" ? "pdf:local" : "");
      const content = String(excerptIn.value || "").trim();
      const pageLabel = String(pageIn.value || "").trim();
      if (!content) {
        setStatus("비교할 본문 발췌 텍스트를 입력해 주세요.", true);
        return false;
      }
      if (kind !== "pdf_document" && !url) {
        setStatus("웹/리더 자료는 http:// 또는 https:// 출처 URL이 필요합니다.", true);
        return false;
      }
      if (sources.length >= MAX_SOURCES) {
        setStatus(`비교 자료는 최대 ${MAX_SOURCES}개까지 추가할 수 있습니다.`, true);
        return false;
      }
      const next = {
        id: `src-${seqId++}`,
        kind: /** @type {"web_tab" | "pdf_document" | "reader_extract"} */ (kind),
        title,
        url,
        content_text: content,
        ...(pageLabel ? { page_label: pageLabel } : {}),
        is_private: false,
        truncated: false,
      };
      sources = [...sources, next];
      titleIn.value = "";
      urlIn.value = "";
      pageIn.value = "";
      excerptIn.value = "";
      renderSources();
      syncDisabled();
      setStatus(`'${title}' 자료를 비교 목록에 추가했습니다.`);
      return true;
    }

    function parseTopics() {
      return String(topicsIn.value || "")
        .split(/[,\n]/)
        .map((s) => s.trim())
        .filter(Boolean)
        .slice(0, 24);
    }

    async function runAction(mode) {
      if (isPrivate || busy || !sources.length) return null;
      busy = true;
      syncDisabled();
      try {
        const question = String(queryIn.value || "").trim();
        const topics = parseTopics();
        /** @type {Record<string, unknown>} */
        const payload = {
          action: mode,
          sources,
          ...(mode === "compare" && question ? { question } : {}),
          ...(mode === "compare" && topics.length ? { topics } : {}),
        };
        const reply = await requestCompare(payload);
        if (!reply || !reply.ok) {
          if (reply && typeof reply.error === "string" && reply.error.includes("비공개")) {
            isPrivate = true;
          }
          setStatus((reply && reply.error) || "리서치 비교 요청을 처리하지 못했습니다.", true);
          return null;
        }
        if (mode === "preview") {
          renderPreview(reply.preview);
          setStatus(`전송 전 미리보기 완료: 포함 ${reply.preview?.included_count || 0}건`);
          return reply.preview;
        }
        lastQuestion = question;
        if (reply.report?.preview) renderPreview(reply.report.preview);
        renderReport(reply.report);
        setStatus(`리서치 비교 완료: ${Array.isArray(reply.report?.rows) ? reply.report.rows.length : 0}개 항목`);
        return reply.report;
      } catch (err) {
        setStatus(err instanceof Error ? err.message : "리서치 비교 중 오류가 발생했습니다.", true);
        return null;
      } finally {
        busy = false;
        syncDisabled();
      }
    }

    refreshTabsBtn.addEventListener("click", () => {
      void loadOpenTabs();
    });
    pickFileBtn.addEventListener("click", () => {
      if (!isPrivate && !busy) fileInput.click();
    });
    fileInput.addEventListener("change", async () => {
      const picked = fileInput.files && fileInput.files[0];
      if (!picked) return;
      try {
        const text = typeof picked.text === "function" ? await picked.text() : "";
        if (text) {
          excerptIn.value = text.slice(0, 65536);
          if (!titleIn.value.trim()) titleIn.value = String(picked.name || "로컬 문서");
          if (kindSel.value !== "pdf_document" && !urlIn.value.trim()) {
            kindSel.value = "pdf_document";
            urlIn.value = `pdf:${String(picked.name || "local")}`;
          }
          setStatus(`'${picked.name}' 내용을 불러왔습니다. '자료 추가'를 눌러 목록에 넣으세요.`);
        }
      } catch {
        setStatus("선택한 파일을 읽지 못했습니다.", true);
      } finally {
        try { fileInput.value = ""; } catch { /* ignore */ }
      }
    });
    manualForm.addEventListener("submit", (ev) => {
      ev.preventDefault?.();
      addManualSource();
    });
    previewBtn.addEventListener("click", () => {
      void runAction("preview");
    });
    runBtn.addEventListener("click", () => {
      void runAction("compare");
    });
    exportMdBtn.addEventListener("click", () => {
      if (!lastReport) return;
      const md = buildCompareMarkdown(lastReport, lastQuestion);
      const ok = triggerDownload(doc, win, md, "text/markdown;charset=utf-8", "naru-research-compare.md");
      setStatus(ok ? "Markdown 보고서를 저장했습니다." : "이 화면에서는 파일을 저장할 수 없습니다.", !ok);
    });
    exportCsvBtn.addEventListener("click", () => {
      if (!lastReport) return;
      const csv = buildCompareCsv(lastReport);
      const ok = triggerDownload(doc, win, csv, "text/csv;charset=utf-8", "naru-research-compare.csv");
      setStatus(ok ? "CSV 보고서를 저장했습니다." : "이 화면에서는 파일을 저장할 수 없습니다.", !ok);
    });
    sendChatBtn.addEventListener("click", () => {
      if (isPrivate || !lastReport) return;
      const md = buildCompareMarkdown(lastReport, lastQuestion);
      if (typeof onSendToChat === "function") onSendToChat(md);
      setStatus("비교 결과를 대화 입력창으로 보냈습니다.");
    });

    renderTabs();
    renderSources();
    syncDisabled();

    return {
      el: rootEl,
      loadOpenTabs,
      addSource: (src) => {
        if (!src || typeof src !== "object") return false;
        titleIn.value = String(src.title || "");
        urlIn.value = String(src.url || "");
        kindSel.value = VALID_KINDS.has(src.kind) ? src.kind : "pdf_document";
        pageIn.value = String(src.page_label || "");
        excerptIn.value = String(src.content_text || "");
        return addManualSource();
      },
      preview: () => runAction("preview"),
      compare: () => runAction("compare"),
      getSources: () => sources.slice(),
      getLastReport: () => lastReport,
      getLastPreview: () => lastPreview,
    };
  }

  const exported = Object.freeze({
    sanitizeCsvCell,
    parseCitationPageNumber,
    buildCitationJumpUrl,
    buildCompareMarkdown,
    buildCompareCsv,
    createResearchComparePanel,
  });

  if (typeof globalThis !== "undefined") {
    /** @type {any} */ (globalThis).NaruResearchComparePanel = exported;
  }
  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  }
})();
