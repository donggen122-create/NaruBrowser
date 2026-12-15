// DOM renderer for the v1 agent conversation (docs/CEF_R2_AGENT_RUNTIME.md 8.3).
// The turns come from session-model.js. Every dynamic string goes through textContent / setAttribute.
// Works as a classic script (global NaruSessionView) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const M = r.NaruSessionModel || (nodeRequire ? nodeRequire("./session-model.js") : null);
  const MD = r.NaruMarkdown || (nodeRequire ? nodeRequire("./markdown.js") : null);
  const VISUAL = r.NaruVisual || (nodeRequire ? nodeRequire("./visual-block.js") : null);
  const DRAFT = r.NaruDraft || (nodeRequire ? nodeRequire("./draft-preview.js") : null);
  const ICONS = r.NaruIcons || (nodeRequire ? nodeRequire("./ui-icons.js") : null);
  const MENU = r.NaruMenu || (nodeRequire ? nodeRequire("./ui-menu.js") : null);
  const FILE_URL = "https://naru-api.localhost/v1/session-file";
  const FLASH_MS = 1500;

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const arr = (value) => (Array.isArray(value) ? value : []);

  function h(doc, tag, spec = {}, kids = []) {
    const el = doc.createElement(tag);
    if (spec.cls) el.className = spec.cls;
    if (spec.text !== undefined) el.textContent = spec.text;
    for (const [name, value] of Object.entries(spec.attrs || {})) el.setAttribute(name, value);
    for (const [name, fn] of Object.entries(spec.on || {})) el.addEventListener(name, fn);
    for (const kid of kids) el.appendChild(kid);
    return el;
  }
  function setText(el, text) { if (el.textContent !== text) el.textContent = text; }
  function svgIcon(doc, name, size = 16) { return ICONS ? ICONS.icon(doc, name, { size }) : h(doc, "span", { cls: "ui-icon" }); }
  // session-model.js names a tool line's icon by a glyph; the kit draws it as a line icon.
  const GLYPH_ICONS = { "≡": "eye", "+": "file", "✎": "pencil", "⚙": "sparkle", "▦": "list", "?": "ask", "✔": "check", "‹›": "terminal", "⌨": "text", "❐": "tab", "⌖": "globe", "↕": "globe", "▣": "image", "◍": "globe", "…": "sparkle", "⑂": "branch" };
  const toolIcon = (doc, glyph) => svgIcon(doc, GLYPH_ICONS[glyph] || "sparkle");
  function reconcile(parent, nodes) {
    nodes.forEach((node, index) => { if (parent.children[index] !== node) parent.insertBefore(node, parent.children[index] || null); });
    while (parent.children.length > nodes.length) parent.removeChild(parent.children[parent.children.length - 1]);
  }

  const USER_LINES = 20; // a longer user message is cut with "더 보기"
  const WRAP_COLUMNS = 80; // a rough line width: the real wrap is the browser's, the cut itself is CSS
  const CHIP_TEXT = 60;
  const CHIP_TIP = 300;
  const ANNOTATION_LABEL = 40;
  const IMAGE_EXT = /\.(png|jpe?g|gif|webp)$/i;
  const OPEN_WITH_NAME = /^.+\.(txt|md|csv|json|pdf|hwp|hwpx|doc|docx|ppt|pptx|xls|xlsx|rtf|odt|ods|odp|png|jpe?g|webp|gif|bmp|tiff?|avif|mp3|wav|m4a|ogg|flac|mp4|webm|mov)$/i;

  // True when the text needs more than USER_LINES lines (a line break, or about WRAP_COLUMNS characters, makes one).
  function isLongText(text) {
    let lines = 0;
    for (const line of str(text).split("\n")) { lines += Math.max(1, Math.ceil(Array.from(line).length / WRAP_COLUMNS)); if (lines > USER_LINES) return true; }
    return false;
  }
  const clip = (text, count) => { const list = Array.from(str(text).replace(/\s+/g, " ").trim()); return list.length > count ? list.slice(0, count).join("") + "…" : list.join(""); };
  const hostOf = (url) => { const found = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)/i.exec(str(url)); return found ? found[1].replace(/^.*@/, "") : ""; };
  const fmtCount = (n) => String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ","); // 5000 -> "5,000", as the chip of the composer shows it

  // The one place that decides whether an address written in an answer is a file of the session (docs/CEF_R5B_OUTPUTS.md 1):
  // a relative path below artifacts/ (not artifacts/tab-previews/) or, for an image (opts.image), below tmp/. Returns the
  // path without a leading "./", or null for anything else: a scheme, an absolute or UNC path, "..", a backslash, a query.
  function sessionFilePath(src, opts = {}) {
    const raw = typeof src === "string" ? src : "";
    if (!raw || raw.length > (opts.fileName ? 1024 : 400) || /[\\:?\u0000-\u001f\u007f]/.test(raw)) return null;
    if (!opts.fileName && raw.includes("#")) return null; // fragments in Markdown URLs, literal characters in disk paths
    const path = raw.startsWith("./") ? raw.slice(2) : raw;
    const parts = path.split("/");
    if (parts.length < 2 || parts.some((part) => part === "" || part === "." || part === ".." || /[. ]$/.test(part))) return null;
    if (parts[0] === "artifacts") { if (parts[1].toLowerCase() === "tab-previews") return null; }
    else if (parts[0] === "tmp") { if (opts.image !== true) return null; }
    else return null;
    if (opts.image === true && !IMAGE_EXT.test(path)) return null;
    return path;
  }
  const domainOf = (url) => hostOf(url).replace(/:\d+$/, "").toLowerCase().replace(/^www\./, "");

  const fileUrl = (conversationId, path) => `${FILE_URL}?conversation=${encodeURIComponent(conversationId)}&path=${encodeURIComponent(path).replace(/%2F/gi, "/")}`;

  const imagePreviewable = (path) => typeof path === "string" && IMAGE_EXT.test(path) && sessionFilePath(path, { fileName: true }) === path;

  function loadImagePreview(img, note, conversationId, path, current) {
    if (!conversationId || !imagePreviewable(path) || !current()) return;
    const isCurrentImage = () => current() && img.getAttribute("src") !== null;
    img.addEventListener("load", () => {
      if (!isCurrentImage()) return;
      img.hidden = false;
      note.hidden = true;
      setText(note, "");
    });
    img.addEventListener("error", () => {
      if (!isCurrentImage()) return;
      img.hidden = true;
      img.removeAttribute("src");
      note.hidden = false;
      setText(note, "이미지를 불러오지 못했습니다.");
    });
    img.setAttribute("src", fileUrl(conversationId, path));
  }

  const PREVIEW_BYTES = 64 * 1024;
  const PREVIEW_JSON_BYTES = 512 * 1024; // JSON escapes may use more bytes than the extracted text.
  const PREVIEW_EXT = /\.(txt|md|csv|json)$/i;
  const textPreviewable = (path) => typeof path === "string" && PREVIEW_EXT.test(path) && sessionFilePath(path, { fileName: true }) === path;

  async function readLimited(response, limit) {
    const output = new Uint8Array(limit);
    let size = 0;
    let truncated = false;
    if (response.body) {
      const reader = response.body.getReader();
      try {
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          const take = Math.min(limit - size, value.length);
          output.set(value.subarray(0, take), size);
          size += take;
          if (take < value.length) {
            truncated = true;
            await reader.cancel();
            break;
          }
        }
      } finally { reader.releaseLock(); }
    }
    return { bytes: output.subarray(0, size), truncated };
  }

  async function readTextPreview(win, conversationId, path, signal) {
    const unavailable = { text: "", note: "본문을 불러오지 못했습니다." };
    if (!conversationId || !textPreviewable(path) || signal?.aborted || typeof win?.fetch !== "function") return unavailable;
    try {
      const response = await win.fetch(`${fileUrl(conversationId, path)}&format=text-preview`, { method: "GET", redirect: "error", cache: "no-store", signal });
      if (signal?.aborted || !response?.ok) return unavailable;
      const { bytes, truncated } = await readLimited(response, PREVIEW_BYTES);
      if (bytes.includes(0)) return { text: "", note: "바이너리 파일이라 본문을 볼 수 없습니다." };
      try {
        // With a truncated response the incomplete last character stays in the decoder.
        const text = new TextDecoder("utf-8", { fatal: true }).decode(bytes, { stream: truncated });
        return { text, note: truncated ? "앞부분 64KiB만 표시했습니다." : "" };
      } catch { return { text: "", note: "UTF-8 텍스트가 아니어서 본문을 볼 수 없습니다." }; }
    } catch { return unavailable; }
  }

  async function readPreviewJson(win, conversationId, path, format, signal) {
    if (!conversationId || signal?.aborted || typeof win?.fetch !== "function") return null;
    try {
      const response = await win.fetch(`${fileUrl(conversationId, path)}&format=${format}`, { method: "GET", redirect: "error", cache: "no-store", signal });
      if (signal?.aborted || !response) return null;
      const { bytes, truncated } = await readLimited(response, PREVIEW_JSON_BYTES);
      if (signal?.aborted || truncated) return null;
      const answer = JSON.parse(new TextDecoder("utf-8").decode(bytes));
      return answer && typeof answer === "object" ? { ok: response.ok, answer } : null;
    } catch { return null; }
  }

  const PDF_EXT = /\.pdf$/i;
  const pdfPreviewable = (path) => typeof path === "string" && PDF_EXT.test(path) && sessionFilePath(path, { fileName: true }) === path;
  const PREVIEW_BUSY = "다른 문서를 읽는 중입니다. 잠시 후 다시 시도해 주세요.";
  const PDF_ERRORS = {
    not_found: "이 대화의 PDF 파일을 찾을 수 없습니다.",
    file_too_large: "파일이 너무 커서 PDF 본문을 볼 수 없습니다.",
    pdf_not_pdf: "PDF 형식이 아니어서 본문을 볼 수 없습니다.",
    pdf_encrypted: "암호로 보호된 PDF라 본문을 볼 수 없습니다.",
    pdf_corrupt: "PDF가 손상되었거나 지원하지 않는 형식이라 본문을 읽지 못했습니다.",
    pdf_timeout: "PDF 본문을 읽는 데 시간이 너무 오래 걸려 중단했습니다.",
    pdf_busy: PREVIEW_BUSY,
    pdf_unavailable: "PDF를 읽는 구성 요소를 사용할 수 없습니다.",
  };
  const PDF_FAILED = { text: "", note: "PDF 본문을 불러오지 못했습니다." };
  const PDF_NO_TEXT = { text: "", note: "PDF에서 추출할 수 있는 글자가 없습니다. 스캔한 이미지로 된 문서일 수 있습니다." };
  const pageCount = (value) => (Number.isInteger(value) && value >= 0 ? value : 0);

  // The core extracts bounded plain text in a helper process and reports page counts alongside it.
  async function readPdfPreview(win, conversationId, path, signal) {
    if (!pdfPreviewable(path)) return PDF_FAILED;
    const result = await readPreviewJson(win, conversationId, path, "pdf-text", signal);
    if (!result) return PDF_FAILED;
    const { ok, answer } = result;
    if (answer.ok !== true || !ok) {
      const code = str(answer.error);
      return Object.hasOwn(PDF_ERRORS, code) ? { text: "", note: PDF_ERRORS[code] } : PDF_FAILED;
    }
    if (answer.noText === true) return PDF_NO_TEXT;
    let text = str(answer.text);
    let cut = answer.cut === true;
    if (text.length > PREVIEW_BYTES) {
      text = text.slice(0, PREVIEW_BYTES);
      if (/[\ud800-\udbff]$/.test(text)) text = text.slice(0, -1);
      cut = true;
    }
    if (!text.trim()) return PDF_NO_TEXT;
    const pages = pageCount(answer.pages);
    const pagesRead = pageCount(answer.pagesRead);
    const pagesFailed = pageCount(answer.pagesFailed);
    const notes = [];
    if (cut) notes.push("앞부분 64KiB만 표시했습니다.");
    if (pagesRead < pages) notes.push(`전체 ${pages}쪽 중 앞 ${pagesRead}쪽만 읽었습니다.`);
    if (pagesFailed > 0) notes.push(`${pagesFailed}쪽은 읽지 못했습니다.`);
    return { text, note: notes.join(" ") };
  }

  const DOCUMENT_FORMATS = {
    docx: { name: "Word 문서", scope: "본문과 표의 글을 표시합니다. 머리말, 꼬리말, 이미지와 서식은 생략합니다." },
    hwpx: { name: "한글 문서", scope: "본문과 표의 글을 표시합니다. 이미지와 서식은 생략합니다." },
    pptx: { name: "PowerPoint 문서", scope: "보이는 슬라이드의 글을 표시합니다. 이미지, 발표자 노트와 서식은 생략합니다." },
    xlsx: { name: "Excel 문서", scope: "보이는 시트의 저장된 셀 값을 표시합니다. 숨긴 행·열과 차트는 생략합니다. 수식은 다시 계산하지 않습니다." },
  };
  function documentPreviewFormat(path) {
    if (typeof path !== "string" || sessionFilePath(path, { fileName: true }) !== path) return null;
    const ext = /[^/]+\.(docx|hwpx|pptx|xlsx)$/i.exec(path)?.[1];
    return ext ? DOCUMENT_FORMATS[ext.toLowerCase()] : null;
  }
  const documentPreviewable = (path) => !!documentPreviewFormat(path);

  async function readDocumentPreview(win, conversationId, path, signal) {
    const unavailable = { text: "", note: "문서 본문을 불러오지 못했습니다." };
    const format = documentPreviewFormat(path);
    if (!format) return unavailable;
    const result = await readPreviewJson(win, conversationId, path, "document-text", signal);
    if (!result) return unavailable;
    const { ok, answer } = result;
    if (answer.ok !== true || !ok) {
      const notes = {
        not_found: "이 대화의 문서 파일을 찾을 수 없습니다.",
        file_too_large: "16MiB를 넘는 문서는 본문을 미리 볼 수 없습니다.",
        document_busy: PREVIEW_BUSY,
        document_empty: `${format.name}에서 표시할 수 있는 글을 찾지 못했습니다.`,
        document_content_too_large: `${format.name}의 내용이 추출 한도를 넘어 본문을 읽지 못했습니다.`,
        document_invalid: `${format.name}가 손상되었거나 지원하는 형식이 아니어서 본문을 읽지 못했습니다.`,
      };
      const code = str(answer.error);
      return Object.hasOwn(notes, code) ? { text: "", note: notes[code] } : unavailable;
    }
    const text = str(answer.text);
    if (!text.trim()) return unavailable;
    return { text, note: answer.cut === true ? `앞부분 64KiB만 표시했습니다. ${format.scope}` : format.scope };
  }

  const FILE_TEXT_PREVIEWS = {
    text: { canRead: textPreviewable, read: readTextPreview, label: "본문 미리보기", loading: "불러오는 중…" },
    pdf: { canRead: pdfPreviewable, read: readPdfPreview, label: "PDF 본문 미리보기", loading: "PDF 본문을 읽는 중…" },
    document: { canRead: documentPreviewable, read: readDocumentPreview, label: "문서 본문 미리보기", loading: "문서 본문을 읽는 중…" },
  };

  // Chromium reissues a cross-origin download without the built-in page's initiator.
  // Read through the normal authenticated file route first, then hand a local blob to Downloads.
  function bindFileDownload(doc, win, link, id, path, current) {
    let pending = false;
    let error;
    link.addEventListener("click", async (event) => {
      event.preventDefault();
      if (pending || !current()) return;
      pending = true;
      link.setAttribute("aria-busy", "true");
      if (error) error.hidden = true;
      try {
        const response = await win.fetch(fileUrl(id, path), { redirect: "error", cache: "no-store" });
        if (!response.ok) throw new Error("file");
        const bytes = await response.blob();
        if (!current()) return;
        const url = win.URL.createObjectURL(bytes.slice(0, bytes.size, "application/octet-stream"));
        try {
          const save = doc.createElement("a");
          save.setAttribute("download", link.getAttribute("download"));
          save.setAttribute("href", url);
          save.click();
        } finally { win.setTimeout(() => win.URL.revokeObjectURL(url), 1000); }
      } catch {
        if (current() && link.parentNode) {
          if (!error) {
            error = doc.createElement("span");
            error.setAttribute("role", "alert");
            error.className = "notice is-error";
            error.textContent = "파일을 내려받지 못했습니다. 다시 시도해 주세요.";
            link.parentNode.appendChild(error);
          }
          error.hidden = false;
        }
      } finally {
        pending = false;
        link.removeAttribute("aria-busy");
      }
    });
  }

  function stampLabel(ts, now) {
    const d = new Date(ts);
    const t = new Date(now);
    const pad = (n) => String(n).padStart(2, "0");
    const clock = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
    return d.toDateString() === t.toDateString() ? `오늘 ${clock}` : `${d.getMonth() + 1}월 ${d.getDate()}일 ${clock}`;
  }

  // Both a transcript card and the conversation's file list use the same editor.
  const pendingArtifactEdits = new WeakMap();

  /**
   * @param {any} doc
   * @param {any} ctrl
   * @param {any} opts
   */
  function createArtifactEditor(doc, ctrl, opts) {
    const { kind, id, path, name, entryKind = "file", tag = "div", current, onBusy, onCancel, onSuccess } = opts;
    const renaming = kind === "rename";
    const folder = entryKind === "folder";
    const input = renaming ? h(doc, "input", {
      cls: "artifact-edit-input",
      attrs: { type: "text", "aria-label": name + "의 새 이름", autocomplete: "off", maxlength: "255", dir: "auto", "data-role": "conversation-file-name-input" },
    }) : null;
    if (input) input.value = name;
    const controlsRole = renaming ? "conversation-file-name" : "conversation-file-trash";
    const save = h(doc, "button", {
      cls: "ui-button ui-button--sm", text: renaming ? "저장" : "휴지통으로 옮기기",
      attrs: { type: "button", "data-role": controlsRole + (renaming ? "-save" : "-confirm") },
    });
    const cancel = h(doc, "button", {
      cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": controlsRole + "-cancel" },
    });
    const note = h(doc, "p", {
      cls: "artifact-edit-note",
      text: renaming ? (folder ? "이름을 바꿔도 이전 대화에 적힌 폴더와 그 안의 파일 경로는 자동으로 바뀌지 않습니다."
        : "이름을 바꿔도 이전 대화에 적힌 파일 경로는 자동으로 바뀌지 않습니다.")
        : "'" + path + "' 파일을 이 대화의 휴지통으로 옮길까요? '대화 파일 → 휴지통'에서 원래 자리로 복원할 수 있습니다.",
      attrs: { dir: "auto", "data-role": renaming ? "conversation-file-rename-note" : "conversation-file-trash-question" },
    });
    const problem = h(doc, "p", { cls: "artifact-edit-note is-error", attrs: { role: "alert", dir: "auto", "data-role": "conversation-file-" + kind + "-error" } });
    problem.hidden = true;
    const label = input || h(doc, "span", { cls: "ui-row-label", text: name, attrs: { dir: "auto", title: path } });
    const el = h(doc, tag, {
      cls: "artifact-edit",
      attrs: { role: "group", "aria-label": name + (renaming ? " 이름 변경" : " 휴지통으로 옮기기 확인"), "data-role": "conversation-file-" + kind + "-form" },
    }, [h(doc, "div", { cls: "artifact-edit-controls" }, [svgIcon(doc, entryKind), label, save, cancel]), note, problem]);
    let busy = false;
    let composing = false;
    const focus = () => (input || cancel).focus();
    const stopKey = (event) => { event.preventDefault?.(); event.stopPropagation?.(); };
    const dismiss = () => { if (!busy && current()) onCancel(); };
    const showError = (message) => {
      setText(problem, message);
      problem.hidden = !message;
    };
    function setBusy(value) {
      busy = value;
      if (input) input.disabled = value;
      save.disabled = value;
      cancel.disabled = value;
      if (typeof onBusy === "function") onBusy();
    }

    async function submit() {
      if (busy || composing || !current()) return null;
      const value = input?.value.trim();
      if (renaming && value === name) { dismiss(); return null; }
      if (renaming && !value) { showError("새 이름을 입력해 주세요."); focus(); return null; }
      // The same path can be shown in more than one row or surface in this document.
      let pending = pendingArtifactEdits.get(doc);
      if (!pending) { pending = new Set(); pendingArtifactEdits.set(doc, pending); }
      const key = JSON.stringify([id, path]);
      if (pending.has(key)) { showError(`이 ${folder ? "폴더" : "파일"}의 다른 작업이 끝난 뒤 다시 시도해 주세요.`); focus(); return null; }
      pending.add(key);
      showError("");
      setBusy(true);
      let reply = null;
      /** @type {any} */
      const command = { type: "ai_session_artifact_" + kind, conversation_id: id, path, ...(renaming ? { name: value } : {}) };
      if (renaming && folder) command.entry_kind = "folder";
      try { reply = await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)); }
      catch { reply = null; }
      finally { pending.delete(key); }
      if (!current()) return reply;
      if (reply?.ok) { onSuccess(reply, value); return reply; }
      setBusy(false);
      showError(str(reply?.error) || (renaming ? `${folder ? "폴더" : "파일"} 이름을 바꾸지 못했습니다.` : "파일을 휴지통으로 옮기지 못했습니다."));
      focus();
      return reply;
    }

    input?.addEventListener("compositionstart", () => { composing = true; });
    input?.addEventListener("compositionend", () => { composing = false; });
    input?.addEventListener("keydown", (event) => {
      if (composing || event.isComposing || event.keyCode === 229) { event.stopPropagation?.(); return; }
      if (event.key === "Enter") { stopKey(event); return submit(); }
      if (event.key === "Escape") { stopKey(event); dismiss(); }
    });
    el.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || composing || event.isComposing || event.keyCode === 229) return;
      stopKey(event);
      dismiss();
    });
    save.addEventListener("click", submit);
    cancel.addEventListener("click", dismiss);
    return { el, get busy() { return busy; }, focus() { focus(); input?.select?.(); } };
  }

  // ---- session view ---------------------------------------------------------------------------

  // opts: { win, now, scroller, clipboard, emptyText, openSettings(section), onArtifactEdit(id, path, kind) }
  function createSessionView(doc, ctrl, opts = {}) {
    const win = opts.win || root;
    const now = opts.now || (() => Date.now());
    const clipboard = () => opts.clipboard || (r.navigator && r.navigator.clipboard) || null;

    const openTurns = new Map(); // turn key -> user's choice
    const openLines = new Map(); // line/group key -> user's choice
    const openUsage = new Set(); // turn keys whose token details are open
    const fullTexts = new Map(); // tool result row id -> full output
    const cache = new Map(); // turn key -> { sig, el, tick }
    const expandedUsers = new Set(); // user bubbles opened with "더 보기"
    let lastSnap = null;
    let lastLive = null;
    let hold = null;
    let timer = null;
    let model = null;
    let modelKey = null;
    let sourcesKey = "[]";
    let conversationId = null;
    let editableArtifacts = false;
    let fileEdit = null;
    let busyOutput = new Set();
    let editing = null; // the open editor of a user message: { rowId, conversationId, revision, box, area, busy, asking, ... }
    let archivedNow = false;
    let editNotice = null; // a refusal that has no editor left to show it (the record was rewritten meanwhile)
    let pendingScroll = null; // { conversationId, rowId, fromRevision }: the edited message, to scroll to once the new rows are in
    let seenKey = null; // conversation and revision the per-row memories (fullTexts, expandedUsers) belong to
    const editButtons = new Map(); // row id -> the "고치기" button drawn last
    const branching = new Set(); // answer row ids whose branch is being made (the button is disabled meanwhile)
    let branchNotice = null; // { conversationId, rowId, text }: the refusal of a branch, shown near its button
    let ordinaryNow = false; // the shown conversation is an ordinary one (no routine, subagent or read-only conversation)
    let searchSourceAllowed = false;
    let seenFeedbackRevision = null; // session.feedback_revision of the last state drawn
    const feedbackPending = new Set(); // "<conversation>:<answer row id>" while its private mark is being saved
    let feedbackNotice = null; // { conversationId, rowId, text }: why a mark was not saved, shown near its buttons
    let remember = null; // the open "기억하기" editor: { conversationId, kind, rowId, at, shown, draft, busy, error, revision }
    let rememberNote = null; // { conversationId, kind, rowId, text }: "기억했습니다." shown next to the button after a save
    // A request from memory settings or transcript search. Wait for the normal session read to finish before resolving it.
    let sourceRequest = null;
    let sourceMark = null;
    const SOURCE_WAIT_MS = 15000;
    const SOURCE_MARK_MS = 2500;
    const SOURCE_MISSING = "기억의 출처 메시지를 찾지 못했습니다. 고쳐졌거나 지워졌을 수 있습니다.";
    const SEARCH_MATCH_MISSING = "검색에서 찾은 글의 위치를 확인할 수 없습니다. 대화가 바뀌었거나 글이 지워졌을 수 있습니다.";

    // `emptyText: ""`: the page shows its own empty screen (shell-frame.js) and this line says nothing.
    const empty = h(doc, "p", { cls: "empty", text: typeof opts.emptyText === "string" ? opts.emptyText : "대화를 시작해 보세요.", attrs: { "data-role": "session-empty" } });
    const list = h(doc, "ol", { cls: "session-turns", attrs: { "data-role": "session-turns" } });
    const tail = h(doc, "div", { cls: "session-tail", attrs: { "data-role": "session-tail" } });
    const el = h(doc, "div", { cls: "session-view", attrs: { "data-role": "session-view" } }, [empty, list, tail]);
    el.hidden = true;

    const store = M.createRowStore({
      send: (command) => ctrl.send(command),
      schedule: (fn, ms) => win.setTimeout(fn, ms),
      onChange: () => { if (lastSnap) render(lastSnap); },
    });

    // ---- small widgets ----

    const EDIT_FAILED = "고치지 못했습니다.";
    const BRANCH_FAILED = "분기하지 못했습니다.";

    function copyButton(getText, label = "복사") {
      const btn = h(doc, "button", { cls: "ui-button ui-button--icon ui-button--sm session-copy", attrs: { type: "button", "data-role": "session-copy", "aria-label": label, title: label } });
      const show = (name, text) => {
        while (btn.children.length) btn.removeChild(btn.children[0]);
        btn.appendChild(svgIcon(doc, name));
        btn.setAttribute("aria-label", text);
        btn.setAttribute("title", text);
      };
      show("copy", label);
      btn.addEventListener("click", async () => {
        const text = getText();
        const clip = clipboard();
        if (!text || !clip || typeof clip.writeText !== "function") return;
        try { await clip.writeText(text); } catch { return; }
        show("check", "복사됨");
        win.setTimeout(() => show("copy", label), FLASH_MS);
      });
      return btn;
    }

    // "여기서 분기" under a finished answer (docs/CEF_R9_SESSIONS.md 2): a new conversation with everything up to this answer.
    // The core makes it the conversation shown; a refusal is told next to the button.
    function branchButton(rowId) {
      const label = "여기서 분기";
      const btn = h(doc, "button", { cls: "ui-button ui-button--icon ui-button--sm session-branch" + (branching.has(rowId) ? " is-busy" : ""), attrs: { type: "button", "data-role": "session-branch", "aria-label": label, title: label } }, [svgIcon(doc, "branch")]);
      btn.disabled = branching.has(rowId);
      const press = async () => {
        if (branching.has(rowId)) return;
        const from = conversationId;
        branching.add(rowId);
        branchNotice = null;
        cache.clear();
        if (lastSnap) render(lastSnap);
        let reply = null;
        try { reply = await ctrl.send({ type: "ai_session_branch", conversation_id: from, row_id: rowId }); } catch { reply = null; }
        branching.delete(rowId);
        if (!(reply && reply.ok)) branchNotice = { conversationId: from, rowId, text: `${BRANCH_FAILED} ${str(reply && reply.error)}`.trim() };
        cache.clear();
        if (lastSnap) render(lastSnap);
      };
      btn.addEventListener("click", () => { press(); });
      return btn;
    }

    // "도움 됨" / "개선 필요" under a finished answer: a private note of the user, kept by the core in the folder of this
    // conversation (ai_session_feedback). The same choice pressed again takes the mark back. Nothing goes to the model.
    // What a button shows is what the core confirmed, never a guess: a failure leaves the mark as it was.
    const FEEDBACK_CHOICES = [["helpful", "도움 됨"], ["improve", "개선 필요"]];
    const FEEDBACK_FAILED = "평가를 저장하지 못했습니다.";
    function feedbackGroup(rowId, answerAt) {
      const current = store.feedback(rowId);
      const buttons = FEEDBACK_CHOICES.map(([value, label]) => {
        const on = current === value;
        const btn = h(doc, "button", { cls: "ui-button ui-button--sm session-feedback-choice", text: label, attrs: { type: "button", "aria-pressed": String(on), title: on ? `${label} 취소` : label, "data-role": `session-feedback-${value}`, "data-row": String(rowId) } });
        btn.addEventListener("click", () => { sendFeedback(rowId, answerAt, store.feedback(rowId) === value ? null : value, value); });
        return btn;
      });
      return h(doc, "span", { cls: "session-feedback", attrs: { role: "group", "aria-label": "이 답 평가", "data-role": "session-feedback" } }, buttons);
    }

    // `value`: what to ask for (null takes the mark back); `pressed`: the choice whose button was pressed.
    // The core changes the mark only if the answer is still the one at `answerAt` and still has the mark this view saw (`seen`);
    // otherwise it changes nothing and answers the mark the answer really has, which is shown at once (no error: the view was out of date).
    async function sendFeedback(rowId, answerAt, value, pressed) {
      const cid = conversationId;
      const key = `${cid}:${rowId}`;
      if (!cid || feedbackPending.has(key)) return;
      const revision = store.revision();
      const seen = store.feedback(rowId);
      feedbackPending.add(key);
      feedbackNotice = null;
      let reply = null;
      try { reply = await ctrl.send({ type: "ai_session_feedback", conversation_id: cid, row_id: rowId, answer_at: answerAt, ...(seen ? { seen } : {}), ...(value ? { value } : {}) }); } catch { reply = null; }
      feedbackPending.delete(key);
      // Another conversation is shown now, or the record was rewritten (row ids are reused): the rows are read again from the core.
      if (cid !== conversationId || store.revision() !== revision) return;
      const confirmed = reply && reply.ok && (reply.feedback === null || reply.feedback === "helpful" || reply.feedback === "improve");
      if (confirmed) store.setFeedback(rowId, reply.feedback);
      else feedbackNotice = { conversationId: cid, rowId, text: `${FEEDBACK_FAILED} ${str(reply && reply.error)}`.trim() };
      cache.clear();
      if (lastSnap) render(lastSnap);
      // The buttons were drawn again: the keyboard stays on the choice that was pressed.
      if (typeof el.querySelector === "function") { const again = el.querySelector(`[data-role="session-feedback-${pressed}"][data-row="${rowId}"]`); if (again && typeof again.focus === "function") again.focus(); }
    }

    // "기억하기" under a finished answer or a plain text message of the user: the user opens an editor with the visible text,
    // may change it, and only "저장" writes a memory item (ai_memory_add) whose source is the stored row. "취소" writes nothing.
    // The editor belongs to the conversation and the record it was opened in: it is closed when either changes, so a draft is
    // never saved from another conversation. Nothing goes to the model or a provider.
    const MEMORY_MAX = 500;
    const SHOWN_START = 300;
    const REMEMBER_FAILED = "기억하지 못했습니다.";
    const REMEMBER_DONE = "기억했습니다.";
    const REMEMBER_STALE = "대화가 바뀌어 저장하지 않았습니다. 다시 열어 주세요.";
    const chars = (text) => Array.from(text).length;
    const firstChars = (text, n) => Array.from(text).slice(0, n).join("");
    const isNum = (value) => typeof value === "number" && Number.isFinite(value);
    const sameRemember = (kind, rowId, state) => !!state && state.kind === kind && state.rowId === rowId;
    // The elements are drawn again on every change: `wantFocus` ("text" or "button:<kind>:<row>") names what gets the keyboard
    // after the next drawing; the element that matches is remembered while it is built and focused once it is in the page.
    /** @type {string | null} */
    let wantFocus = null;
    /** @type {any} */
    let focusTarget = null;
    /** @param {string | null} [focus] */
    function repaint(focus = null) {
      wantFocus = focus;
      focusTarget = null;
      cache.clear();
      if (lastSnap) render(lastSnap);
      if (focusTarget && typeof focusTarget.focus === "function") focusTarget.focus();
      wantFocus = null;
      focusTarget = null;
    }

    function rememberButton(kind, rowId, at, text) {
      const btn = h(doc, "button", { cls: "ui-button ui-button--sm session-remember", text: "기억하기", attrs: { type: "button", title: "이 내용을 기억하기", "data-role": "session-remember", "data-row": String(rowId), "data-kind": kind } });
      if (wantFocus === `button:${kind}:${rowId}`) focusTarget = btn;
      btn.addEventListener("click", () => {
        if (remember && remember.busy) return;
        remember = { conversationId, kind, rowId, at, shown: firstChars(text, SHOWN_START), draft: firstChars(text, MEMORY_MAX), busy: false, error: "", revision: revisionOf(lastSnap) };
        rememberNote = null;
        repaint("text");
      });
      return btn;
    }

    function rememberEditorEl() {
      const st = remember;
      const input = h(doc, "textarea", { cls: "memory-input session-remember-input", attrs: { rows: "4", maxlength: String(MEMORY_MAX * 2), "aria-label": "기억할 내용", "data-role": "remember-text" } });
      input.value = st.draft;
      if (wantFocus === "text") focusTarget = input;
      const counter = h(doc, "span", { cls: "muted memory-count", attrs: { "data-role": "remember-count" } });
      const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "remember-error" } });
      error.hidden = !st.error;
      setText(error, st.error);
      const save = h(doc, "button", { cls: "ui-button ui-button--sm", text: "저장", attrs: { type: "button", "data-role": "remember-save" } });
      const cancel = h(doc, "button", { cls: "ui-button ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "remember-cancel" } });
      const sync = () => {
        setText(counter, `${chars(input.value)} / ${MEMORY_MAX}`);
        save.disabled = st.busy || input.value.trim() === "";
        cancel.disabled = st.busy;
        input.disabled = st.busy;
      };
      input.addEventListener("input", () => { st.draft = input.value; sync(); });
      cancel.addEventListener("click", () => {
        if (st.busy || remember !== st) return;
        remember = null;
        repaint(`button:${st.kind}:${st.rowId}`);
      });
      save.addEventListener("click", () => { submitRemember(st, input); });
      sync();
      return h(doc, "div", { cls: "memory-editor session-remember-editor", attrs: { "data-role": "session-remember-editor" } }, [input, h(doc, "div", { cls: "memory-editor-bar" }, [counter, h(doc, "div", { cls: "row-actions" }, [cancel, save])]), error]);
    }

    async function submitRemember(st, input) {
      if (remember !== st || st.busy) return;
      const text = input.value.trim();
      st.draft = input.value;
      if (!text) return;
      if (chars(text) > MEMORY_MAX) { st.error = `기억은 ${MEMORY_MAX}자까지 저장할 수 있습니다.`; repaint("text"); return; }
      // The conversation or the record is another one now: nothing is sent.
      if (st.conversationId !== conversationId || st.revision !== revisionOf(lastSnap)) { remember = null; rememberNote = null; repaint(); return; }
      st.busy = true;
      st.error = "";
      repaint();
      let reply = null;
      try { reply = await ctrl.send({ type: "ai_memory_add", text, source: { kind: "row", conversation_id: st.conversationId, row_id: st.rowId, row_at: st.at, role: st.kind, shown_start: st.shown } }); } catch { reply = null; }
      if (remember !== st) return; // closed meanwhile (another conversation or an edit): the screen shows nothing about it
      if (st.conversationId !== conversationId) { remember = null; repaint(); return; }
      if (reply && reply.ok) {
        remember = null;
        rememberNote = { conversationId: st.conversationId, kind: st.kind, rowId: st.rowId, text: REMEMBER_DONE };
        repaint(`button:${st.kind}:${st.rowId}`);
        return;
      }
      st.busy = false;
      st.error = `${REMEMBER_FAILED} ${str(reply && reply.error)}`.trim();
      repaint("text");
    }

    // The editor (when open for this row) and the line that says it was saved.
    function rememberExtras(kind, rowId) {
      const out = [];
      if (sameRemember(kind, rowId, remember)) out.push(rememberEditorEl());
      else if (rememberNote && rememberNote.conversationId === conversationId && sameRemember(kind, rowId, rememberNote)) out.push(h(doc, "p", { cls: "ui-notice-text session-remember-status", text: rememberNote.text, attrs: { role: "status", "data-role": "session-remember-status" } }));
      return out;
    }

    function branchNoticeEl(text) {
      return h(doc, "p", { cls: "ui-notice-text session-branch-error", text, attrs: { role: "alert", "data-role": "session-branch-error" } });
    }

    // The line a branch leaves at the start of the new conversation: "<title>에서 분기", the title opening the source
    // conversation while it is in the list (and not put away), plain text otherwise.
    function branchLine(mark) {
      const text = str(mark.title) || "원본 대화";
      const open = sourceOpenable(mark.parentId);
      const name = open
        ? h(doc, "button", { cls: "ui-link session-branch-link", text, attrs: { type: "button", "data-role": "session-branched-from", title: "원본 대화 열기" }, on: { click: () => { ctrl.send({ type: "ai_select_conversation", id: mark.parentId }); } } })
        : h(doc, "span", { cls: "session-branch-title", text, attrs: { "data-role": "session-branched-from" } });
      return h(doc, "div", { cls: "ui-stamp session-branch-line", attrs: { "data-role": "session-branch-line" } }, [name, h(doc, "span", { text: "에서 분기" })]);
    }

    // The line of a turn that the result of a routine started: the name of the routine, and the way to the run
    // (the result itself is in the conversation of that run).
    function routineResultLine(from) {
      const kids = [h(doc, "span", { text: `루틴 '${from.name || "이름 없음"}'의 결과가 도착했습니다`, attrs: { dir: "auto", "data-role": "session-routine-result-text" } })];
      if (sourceOpenable(from.runConversationId)) {
        kids.push(h(doc, "button", { cls: "ui-link session-branch-link", text: "실행 보기", attrs: { type: "button", "data-role": "session-routine-run", title: "그 실행의 대화 열기" }, on: { click: () => { ctrl.send({ type: "ai_select_conversation", id: from.runConversationId }); } } }));
      }
      return h(doc, "div", { cls: "ui-stamp session-branch-line session-routine-result", attrs: { "data-role": "session-routine-result" } }, kids);
    }

    function sourceOpenable(id) {
      const list_ = lastSnap && lastSnap.ai && lastSnap.ai.workspace ? arr(lastSnap.ai.workspace.conversations) : [];
      return !!id && list_.some((item) => item && item.id === id && !item.archived);
    }

    // ---- subagents (docs/CEF_R13_SUBAGENTS.md 2.6 and 2.9) ----

    // The conversation of a subagent is in no list of conversations; the core names it among `workspace.subagents`.
    function agentOpenable(id) {
      return subagentOpenable(lastSnap && lastSnap.ai && lastSnap.ai.workspace, id);
    }
    const modelName = (model) => { const text = str(model); const cut = text.indexOf("/"); return cut >= 0 ? text.slice(cut + 1) : text; };
    function subagentDoneLine(notice) {
      const title = `하위 에이전트 '${notice.description}'`;
      const text = notice.status === "waiting_approval" ? `${title}의 승인을 기다립니다` : `${title}이 끝났습니다`;
      const kids = [h(doc, "span", { text, attrs: { dir: "auto", "data-role": "subagent-done-text" } })];
      if (agentOpenable(notice.taskId)) {
        kids.push(h(doc, "button", { cls: "ui-link session-branch-link", text: "대화 보기", attrs: { type: "button", "data-role": "subagent-done-open", "data-task": notice.taskId }, on: { click: () => { ctrl.send({ type: "ai_select_conversation", id: notice.taskId }); } } }));
      }
      return h(doc, "div", { cls: "ui-stamp session-branch-line session-subagent-done", attrs: { "data-role": "subagent-done", "data-status": notice.status } }, kids);
    }

    // One subagent: its description, model and time, and under them what it is doing or what came of it. A press
    // shows its conversation. `ticks` collects what repaints the time while the subagent runs.
    function agentEl(line, ticks) {
      const agent = line.agent;
      const going = agent.status === "running";
      const meta = h(doc, "span", { cls: "session-agent-meta", attrs: { "data-role": "agent-meta" } });
      const paintMeta = (at) => {
        const end = going ? at : agent.finishedAt;
        const time = typeof agent.startedAt === "number" && typeof end === "number" ? M.formatDuration(Math.max(0, end - agent.startedAt)) : "";
        setText(meta, [modelName(agent.model), time].filter(Boolean).join(" · "));
      };
      paintMeta(now());
      if (going && typeof agent.startedAt === "number") ticks.push(paintMeta);
      const activity = agent.activity || (going ? "생각 중" : agent.status === "failed" ? "실패" : agent.status === "stopped" ? "중단됨" : "");
      const kids = [
        h(doc, "span", { cls: "session-agent-top" }, [
          h(doc, "span", { cls: "session-agent-name" + (going ? " is-shimmer" : ""), text: agent.description, attrs: { dir: "auto", "data-role": "agent-name" } }),
          meta,
        ]),
        ...(activity ? [h(doc, "span", { cls: "session-agent-activity", text: activity, attrs: { dir: "auto", "data-role": "agent-activity" } })] : []),
      ];
      const label = `${agent.description} · ${AGENT_STATUS[agent.status] || ""}`;
      const row = agentOpenable(agent.taskId)
        ? h(doc, "button", { cls: "session-agent", attrs: { type: "button", "data-role": "agent-open", title: "하위 에이전트의 대화 열기", "aria-label": label }, on: { click: () => { ctrl.send({ type: "ai_select_conversation", id: agent.taskId }); } } }, kids)
        : h(doc, "div", { cls: "session-agent", attrs: { "data-role": "agent-static" } }, kids);
      return h(doc, "li", { cls: "session-agent-line", attrs: { "data-role": "agent-line", "data-status": agent.status, "data-task": agent.taskId } }, [row]);
    }

    // The block is always open: there is nothing behind its title but the lines of its subagents.
    function agentsEl(block, ticks) {
      const head = h(doc, "div", { cls: "session-line-row", attrs: { "data-role": "agents-head" } }, [
        h(doc, "span", { cls: "session-icon", attrs: { "aria-hidden": "true" } }, [toolIcon(doc, block.icon)]),
        h(doc, "span", { cls: "session-title" + (block.phase === "present" ? " is-shimmer" : ""), text: block.title, attrs: { "data-role": "agents-title", title: block.title } }),
      ]);
      const inner = h(doc, "ol", { cls: "session-group-list session-agents", attrs: { "data-role": "agents-lines" } }, block.calls.map((call) => agentEl(call, ticks)));
      return h(doc, "li", { cls: "session-line is-agents", attrs: { "data-role": "tool-agents", "data-phase": block.phase } }, [head, inner]);
    }

    function images(list_, cls) {
      const box = h(doc, "div", { cls, attrs: { "data-role": "session-images" } });
      for (const image of list_) {
        box.appendChild(h(doc, "img", { cls: "session-thumb", attrs: { src: fileUrl(conversationId, image.path), alt: image.path.split("/").pop() || "이미지", loading: "lazy", "data-role": "session-image" } }));
      }
      return box;
    }

    // A card: head (file, +N −M, copy) and a body with line numbers. The numbers follow the hunk headers.
    function diffPanel(panel) {
      const lines = panel.patch.split("\n");
      if (lines.length && lines[lines.length - 1] === "") lines.pop();
      const pre = h(doc, "pre", { cls: "session-diff ui-diff-body", attrs: { "data-role": "diff-body", tabindex: "0", "aria-label": `${panel.path} 변경 내용` } });
      let oldNo = 0;
      let newNo = 0;
      let inHunk = false;
      for (const line of lines) {
        const kind = line.startsWith("@@") ? "hunk" : line.startsWith("+") && !line.startsWith("+++") ? "add" : line.startsWith("-") && !line.startsWith("---") ? "del" : "ctx";
        const hunk = kind === "hunk" ? /^@@ -(\d+)(?:,\d+)? \+(\d+)/.exec(line) : null;
        let num = "";
        if (hunk) { oldNo = Number(hunk[1]); newNo = Number(hunk[2]); inHunk = true; }
        else if (inHunk && kind === "add") { num = String(newNo); newNo += 1; }
        else if (inHunk && kind === "del") { num = String(oldNo); oldNo += 1; }
        else if (inHunk && kind === "ctx") { num = String(newNo); newNo += 1; oldNo += 1; }
        pre.appendChild(h(doc, "span", { cls: `ui-diff-line diff-line is-${kind}`, attrs: { "data-diff": kind } }, [
          h(doc, "span", { cls: "ui-diff-num", text: num, attrs: { "aria-hidden": "true" } }),
          h(doc, "span", { cls: "ui-diff-code", text: line === "" ? " " : line }),
        ]));
      }
      const name = h(doc, "span", { cls: "ui-card-name session-diff-name", text: M.baseName(panel.path) || panel.path, attrs: { title: panel.path } });
      const plus = h(doc, "span", { cls: "ui-diff-add diff-count is-add", text: `+${panel.added}` });
      const minus = h(doc, "span", { cls: "ui-diff-del diff-count is-del", text: `\u2212${panel.removed}` });
      const end = h(doc, "span", { cls: "ui-card-end" }, [plus, minus, copyButton(() => panel.patch, "diff 복사")]);
      const head = h(doc, "div", { cls: "ui-card-head session-diff-head" }, [svgIcon(doc, "file"), name, end]);
      const kids = [head, pre];
      if (panel.truncated) kids.push(h(doc, "p", { cls: "session-note muted", text: "diff가 길어서 일부만 보여 줍니다." }));
      return h(doc, "div", { cls: "ui-card session-panel is-diff", attrs: { "data-role": "line-panel", "data-panel": "diff" } }, kids);
    }

    const OUTPUT_STATES = { running: "실행 중", done: "완료", error: "오류", stopped: "중단됨" };

    // Output panel; for a repl call (panel.type "repl") the redacted code ("> " prefix) comes first.
    // The elapsed time / token estimate is the title of the code line.
    function outputPanel(panel) {
      const full = panel.rowId !== null ? fullTexts.get(panel.rowId) : undefined;
      const text = full !== undefined ? full : panel.text;
      const head = h(doc, "div", { cls: "session-output-head" }, [
        h(doc, "strong", { text: "출력" }),
        h(doc, "span", { cls: `session-output-state is-${panel.state}`, text: OUTPUT_STATES[panel.state] || "", attrs: { "data-role": "output-state" } }),
      ]);
      const pre = h(doc, "pre", { cls: "session-output", text, attrs: { "data-role": "output-body", tabindex: "0" } });
      const kids = [head, pre];
      if (panel.type === "repl") {
        const attrs = { "data-role": "repl-code", tabindex: "0" };
        if (panel.meta) attrs.title = panel.meta;
        kids.unshift(h(doc, "pre", { cls: "session-code", text: `> ${panel.code}`, attrs }));
      }
      if (full === undefined && panel.truncated && panel.rowId !== null) {
        const btn = h(doc, "button", { cls: "ui-button ui-button--sm", text: busyOutput.has(panel.rowId) ? "불러오는 중..." : "전체 출력 보기", attrs: { type: "button", "data-role": "full-output" } });
        btn.disabled = busyOutput.has(panel.rowId);
        btn.addEventListener("click", async () => {
          if (busyOutput.has(panel.rowId)) return;
          busyOutput.add(panel.rowId);
          btn.disabled = true;
          setText(btn, "불러오는 중...");
          const reply = await ctrl.send({ type: "ai_session_row", conversation_id: conversationId, id: panel.rowId });
          busyOutput.delete(panel.rowId);
          const row = reply && reply.ok && reply.row && typeof reply.row === "object" ? reply.row : null;
          if (!row) { btn.disabled = false; setText(btn, "불러오지 못했습니다. 다시 시도"); return; }
          const parts = arr(row.content).filter((part) => part && part.type === "text").map((part) => str(part.text));
          fullTexts.set(panel.rowId, parts.join("\n"));
          cache.clear();
          if (lastSnap) render(lastSnap);
        });
        kids.push(btn);
      }
      return h(doc, "div", { cls: "session-panel is-output", attrs: { "data-role": "line-panel", "data-panel": panel.type } }, kids);
    }

    function errorPanel(panel) {
      return h(doc, "div", { cls: "session-panel is-error", attrs: { "data-role": "line-panel", "data-panel": "error" } }, [
        h(doc, "strong", { cls: "session-output-state is-error", text: "오류" }),
        h(doc, "pre", { cls: "session-output", text: panel.text, attrs: { "data-role": "output-body" } }),
      ]);
    }

    // Answers of ask_user_question: the question and, under it, the answer.
    function questionsPanel(panel) {
      const items = panel.items.map((item) => {
        const kids = [h(doc, "p", { cls: "session-q-text", text: item.question, attrs: { "data-role": "question-text" } })];
        if (item.answer !== null) kids.push(h(doc, "p", { cls: "session-q-answer", text: `→ ${item.answer}`, attrs: { "data-role": "question-answer" } }));
        return h(doc, "li", { cls: "session-q" }, kids);
      });
      return h(doc, "div", { cls: "session-panel is-questions", attrs: { "data-role": "line-panel", "data-panel": "questions" } }, [h(doc, "ol", { cls: "session-q-list" }, items)]);
    }

    function confirmPanel(panel) {
      const kids = [];
      if (panel.title) kids.push(h(doc, "strong", { text: panel.title, attrs: { "data-role": "line-confirm-title" } }));
      if (panel.message) kids.push(h(doc, "p", { cls: "session-note", text: panel.message, attrs: { "data-role": "line-confirm-message" } }));
      return h(doc, "div", { cls: "session-panel is-confirm", attrs: { "data-role": "line-panel", "data-panel": "confirm" } }, kids);
    }

    // One tool line. `streaming` = the steps item it belongs to is still streaming.
    function lineEl(line, streaming) {
      const open0 = () => (openLines.has(line.key) ? openLines.get(line.key) : line.expand === "open" || (line.expand === "default" && streaming));
      const expandable = (line.expand === "default" || line.expand === "open" || line.expand === "manual") && !!line.panel;
      const titleCls = "session-title" + (line.phase === "present" ? " is-shimmer" : "");
      const kids = [
        h(doc, "span", { cls: "session-icon", attrs: line.iconKind ? { "aria-hidden": "true", "data-icon": line.iconKind } : { "aria-hidden": "true" } }, [toolIcon(doc, line.icon)]),
        h(doc, "span", { cls: titleCls, text: line.title, attrs: { "data-role": "line-title", title: line.title } }),
      ];
      if (line.stats) {
        kids.push(h(doc, "span", { cls: "session-stats", attrs: { "data-role": "line-stats" } }, [
          h(doc, "span", { cls: "diff-count is-add", text: `+${line.stats.added}` }),
          ...(line.stats.removed === null ? [] : [h(doc, "span", { cls: "diff-count is-del", text: `-${line.stats.removed}` })]),
        ]));
      }
      if (line.error) kids.push(h(doc, "span", { cls: "ui-badge ui-badge--danger session-badge is-error", text: "오류", attrs: { "data-role": "line-badge" } }));
      const attrs = { "data-role": "tool-line", "data-tool": line.name, "data-phase": line.phase, "data-state": line.error ? "error" : line.waiting ? "suspended" : line.phase };
      const li = h(doc, "li", { cls: "session-line", attrs });
      let panel = null;
      if (expandable) {
        const arrow = h(doc, "span", { cls: "session-arrow", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, "chevron-right")]);
        const head = h(doc, "button", { cls: "session-line-row", attrs: { type: "button", "aria-expanded": "false", "data-role": "line-toggle" } }, [...kids, arrow]);
        panel = line.panel.type === "diff" ? diffPanel(line.panel)
          : line.panel.type === "output" || line.panel.type === "repl" ? outputPanel(line.panel)
            : line.panel.type === "questions" ? questionsPanel(line.panel)
              : line.panel.type === "confirm" ? confirmPanel(line.panel) : errorPanel(line.panel);
        const apply = () => { const open = open0(); head.setAttribute("aria-expanded", String(open)); panel.hidden = !open; li.className = "session-line" + (open ? " is-open" : ""); };
        head.addEventListener("click", () => { openLines.set(line.key, !open0()); apply(); });
        li.appendChild(head);
        li.appendChild(panel);
        apply();
      } else {
        li.appendChild(h(doc, "div", { cls: "session-line-row", attrs: { "data-role": "line-static" } }, kids));
      }
      if (line.fix) {
        const tip = line.fix.server ? `설정에서 ${line.fix.server} 서버 연결 확인` : "설정에서 MCP 서버 연결 확인";
        const fix = h(doc, "button", { cls: "session-fix", text: "설정에서 다시 연결", attrs: { type: "button", title: tip, "data-role": "tool-open-settings", "data-reason": line.fix.reason } });
        fix.addEventListener("click", () => { if (typeof opts.openSettings === "function") opts.openSettings("mcp"); });
        li.appendChild(fix);
      }
      if (line.images.length) li.appendChild(images(line.images, "session-line-images"));
      return li;
    }

    function groupEl(group, streaming) {
      const open0 = () => !!openLines.get(group.key);
      const arrow = h(doc, "span", { cls: "session-arrow", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, "chevron-right")]);
      const head = h(doc, "button", { cls: "session-line-row", attrs: { type: "button", "aria-expanded": "false", "data-role": "group-toggle" } }, [
        h(doc, "span", { cls: "session-icon", attrs: { "aria-hidden": "true" } }, [toolIcon(doc, group.icon)]),
        h(doc, "span", { cls: "session-title" + (group.phase === "present" ? " is-shimmer" : ""), text: group.title, attrs: { "data-role": "group-title", title: group.title } }),
        arrow,
      ]);
      const inner = h(doc, "ol", { cls: "session-group-list", attrs: { "data-role": "group-lines" } }, group.calls.map((call) => lineEl(call, streaming)));
      const li = h(doc, "li", { cls: "session-line is-group", attrs: { "data-role": "tool-group", "data-phase": group.phase } }, [head, inner]);
      const apply = () => { const open = open0(); head.setAttribute("aria-expanded", String(open)); inner.hidden = !open; li.className = "session-line is-group" + (open ? " is-open" : ""); };
      head.addEventListener("click", () => { openLines.set(group.key, !open0()); apply(); });
      apply();
      return li;
    }

    // Assistant text (answer and in-process notes) goes through the Markdown renderer; code blocks copy through the clipboard.
    function markdown(text, streaming, saveTable, opts) {
      const clip = clipboard();
      const copy = clip && typeof clip.writeText === "function" ? (code) => clip.writeText(code) : undefined;
      const allowDraftActions = Boolean(opts && opts.allowDraftActions === true);
      return MD.renderMarkdown(doc, text, { streaming, copy, saveTable, resolveImage: sessionImage, resolveLink: sessionLink, citation: citationBadge, setTimeout: (fn, ms) => win.setTimeout(fn, ms), visual: VISUAL ? (html) => VISUAL.create(doc, { html, complete: !streaming, win, theme: visualTheme }) : undefined, draft: DRAFT && !streaming ? (lang, code, closed) => DRAFT.fromFence(doc, lang, code, closed, { withActions: allowDraftActions }) : undefined });
    }
    // One table of a finished answer as a local CSV download (a blob URL, revoked right after; nothing leaves the page).
    function saveCsv(csv, name) {
      const url = win.URL.createObjectURL(new win.Blob([csv], { type: "text/csv;charset=utf-8" }));
      try {
        const save = doc.createElement("a");
        save.setAttribute("download", name);
        save.setAttribute("href", url);
        save.click();
      } finally { win.setTimeout(() => win.URL.revokeObjectURL(url), 1000); }
    }
    // The colours a visual may follow (docs/CEF_R5B_OUTPUTS.md, "visual"): what the page itself is drawn with now.
    function visualTheme() {
      const view = win && typeof win.getComputedStyle === "function" && doc.documentElement ? win.getComputedStyle(doc.documentElement) : null;
      const read = (name) => (view && typeof view.getPropertyValue === "function" ? String(view.getPropertyValue(name) || "").trim() : "");
      const dark = !!(win && typeof win.matchMedia === "function" && win.matchMedia("(prefers-color-scheme: dark)").matches);
      return { scheme: dark ? "dark" : "light", bg: read("--canvas"), fg: read("--ink"), muted: read("--muted"), line: read("--line"), accent: read("--link"), panel: read("--surface") };
    }

    // An image in an answer is shown only when it is a file of this session (sessionFilePath). Remote images are never loaded.
    function sessionImage(src) {
      const path = conversationId ? sessionFilePath(src, { image: true }) : null;
      return path ? fileUrl(conversationId, path) : null;
    }

    // A link in an answer to a file of this session: an image opens in a new tab, anything else is downloaded.
    function sessionLink(dest) {
      const path = conversationId ? sessionFilePath(dest) : null;
      if (!path) return null;
      const id = conversationId;
      return { url: fileUrl(id, path), image: IMAGE_EXT.test(path), name: M.baseName(path),
        bindDownload: link => bindFileDownload(doc, win, link, id, path, () => conversationId === id) };
    }

    // ---- citations (docs/CEF_R5B_OUTPUTS.md 3) ----

    let sources = new Map(); // id -> { id, url, title }: the sources of every tool result of the conversation
    let openCite = null;
    const knownSources = (ids) => {
      const known = [];
      for (const id of arr(ids)) { const source = sources.get(id); if (source && known.indexOf(source) === -1) known.push(source); }
      return known;
    };
    const closeCite = () => { if (openCite) { openCite.card.hidden = true; openCite.badge.setAttribute("aria-expanded", "false"); openCite = null; } };
    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("pointerdown", (event) => {
        const target = event && event.target;
        if (openCite && !(target && (openCite.card.contains(target) || openCite.badge.contains(target)))) closeCite();
      });
    }

    // The badge after a cited sentence: the domain of the first known source and "+N" for the others; null when no id is known.
    function citationBadge(ids) {
      const known = knownSources(ids);
      if (!known.length) return null;
      let at = 0;
      const badge = h(doc, "button", { cls: "session-cite-badge", text: domainOf(known[0].url) + (known.length > 1 ? ` +${known.length - 1}` : ""), attrs: { type: "button", "aria-expanded": "false", "aria-haspopup": "dialog", "data-role": "citation-badge" } });
      const title = h(doc, "strong", { cls: "session-cite-title", attrs: { "data-role": "citation-title" } });
      const url = h(doc, "span", { cls: "session-cite-url", attrs: { "data-role": "citation-url" } });
      const link = h(doc, "a", { cls: "session-cite-link", attrs: { target: "_blank", rel: "noopener noreferrer", "data-role": "citation-open" } }, [title, url]);
      const card = h(doc, "div", { cls: "ui-card session-cite-card", attrs: { role: "dialog", "aria-label": "출처", "data-role": "citation-card" } }, [link]);
      card.hidden = true;
      const count = h(doc, "span", { cls: "session-cite-count", attrs: { "data-role": "citation-count" } });
      const paint = () => {
        const source = known[at];
        setText(title, source.title || domainOf(source.url));
        setText(url, source.url);
        link.setAttribute("href", source.url);
        setText(count, `${at + 1}/${known.length}`);
      };
      if (known.length > 1) {
        const step = (delta, name, label, flip) => h(doc, "button", { cls: "ui-button ui-button--icon ui-button--sm" + (flip ? " is-flip" : ""), attrs: { type: "button", "aria-label": label, title: label, "data-role": name }, on: { click: () => { at = (at + delta + known.length) % known.length; paint(); } } }, [svgIcon(doc, "chevron-right")]);
        card.appendChild(h(doc, "div", { cls: "session-cite-nav" }, [step(-1, "citation-prev", "이전 출처", true), count, step(1, "citation-next", "다음 출처", false)]));
      }
      paint();
      badge.addEventListener("click", () => {
        if (openCite && openCite.card === card) { closeCite(); return; }
        closeCite();
        card.hidden = false;
        badge.setAttribute("aria-expanded", "true");
        openCite = { card, badge };
      });
      card.addEventListener("keydown", (event) => { if (event.key === "Escape") { closeCite(); badge.focus(); } });
      badge.addEventListener("keydown", (event) => { if (event.key === "Escape") closeCite(); });
      return h(doc, "span", { cls: "session-cite", attrs: { "data-role": "citation" } }, [badge, card]);
    }

    // The answer for the clipboard: a citation becomes [sentence](address of the first known source).
    const answerText = (text) => MD.citationsToLinks(text, (ids) => { const known = knownSources(ids); return known.length ? known[0].url : null; });

    // ---- what the turn made (docs/CEF_R5B_OUTPUTS.md 2) ----

    // One file of the card: an anchor that acts like a file link of the answer (an image opens in a new tab, anything else
    // is downloaded), and a "…" menu with "파일 복사" (files of artifacts/ only), "경로 복사" and "폴더에서 보기".
    function fileRow(file, status, withMark) {
      const fileConversation = conversationId;
      const name = M.baseName(file.path) || file.path;
      const image = IMAGE_EXT.test(file.path);
      const preview = h(doc, "span", { cls: "session-file-preview", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, image ? "image" : "file")]);
      if (image) {
        const thumb = h(doc, "img", { cls: "session-file-thumb", attrs: { src: fileUrl(conversationId, file.path), alt: "", loading: "lazy", "data-role": "file-thumb" } });
        thumb.addEventListener("error", () => { if (Array.prototype.indexOf.call(preview.children, thumb) !== -1) preview.removeChild(thumb); });
        preview.appendChild(thumb);
      }
      const kids = [preview, h(doc, "span", { cls: "session-file-name", text: name, attrs: { dir: "auto", "data-role": "file-name" } })];
      if (withMark) kids.push(h(doc, "span", { cls: "ui-badge session-file-mark" + (file.created ? " is-new" : ""), text: file.created ? "새 파일" : file.changeUnknown ? "변경됨" : "수정됨", attrs: { "data-role": "file-mark" } }));
      const attrs = { href: fileUrl(conversationId, file.path), title: file.path, "data-role": "file-open" };
      if (image) { attrs.target = "_blank"; attrs.rel = "noopener noreferrer"; } else attrs.download = name;
      const open = h(doc, "a", { cls: "session-file-open", attrs }, kids);
      if (!image) bindFileDownload(doc, win, open, fileConversation, file.path, () => conversationId === fileConversation);
      const row = h(doc, "div", { cls: "session-file-row", attrs: { "data-role": "file-row", "data-created": String(file.created), "data-path": file.path } }, [open]);
      const more = h(doc, "button", { cls: "ui-button ui-button--icon ui-button--sm session-file-more", attrs: { type: "button", "aria-label": `${name} 메뉴`, title: "더 보기", "data-role": "file-menu-button" } }, [svgIcon(doc, "dots")]);
      row.appendChild(more);
      if (MENU) {
        const items = [];
        if (activeArtifact(file.path)) items.push({ id: "copy-file", label: "파일 복사", icon: "copy", dataRole: "file-menu-copy-file", onSelect: () => copyFile(fileConversation, file.path, status) });
        items.push(
          { id: "copy-path", label: "경로 복사", icon: "copy", dataRole: "file-menu-copy", onSelect: () => copyPath(file.path, status) },
          { id: "reveal", label: "폴더에서 보기", icon: "folder", dataRole: "file-menu-reveal", onSelect: () => revealFile(file.path, status) },
        );
        if (activeArtifact(file.path) && OPEN_WITH_NAME.test(name)) items.push({ id: "open-with", label: "다른 앱으로 열기…", icon: "external", dataRole: "file-menu-open-with", onSelect: () => openWith(fileConversation, file.path, status) });
        if (textPreviewable(file.path)) items.push({ id: "preview", label: FILE_TEXT_PREVIEWS.text.label, icon: "file", dataRole: "file-menu-preview", onSelect: () => previewFile(row, fileConversation, file.path) });
        if (pdfPreviewable(file.path)) items.push({ id: "pdf-preview", label: FILE_TEXT_PREVIEWS.pdf.label, icon: "file", dataRole: "file-menu-pdf-preview", onSelect: () => previewFile(row, fileConversation, file.path, "pdf") });
        if (documentPreviewable(file.path)) items.push({ id: "document-preview", label: FILE_TEXT_PREVIEWS.document.label, icon: "file", dataRole: "file-menu-document-preview", onSelect: () => previewFile(row, fileConversation, file.path, "document") });
        if (imagePreviewable(file.path)) items.push({ id: "image-preview", label: "이미지 미리보기", icon: "image", dataRole: "file-menu-image-preview", onSelect: () => openImagePreview(more, fileConversation, file.path, name) });
        if (editableArtifacts && activeArtifact(file.path)) items.push(
          { id: "rename", label: "이름 변경", icon: "pencil", dataRole: "file-menu-rename", onSelect: () => editFile("rename", row, more, status, fileConversation, file.path, name) },
          { id: "trash", label: "휴지통으로 옮기기", icon: "trash", dataRole: "file-menu-trash", danger: true, onSelect: () => editFile("trash", row, more, status, fileConversation, file.path, name) },
        );
        const menu = MENU.create(doc, {
          trigger: more, placement: "bottom-end", label: "파일 메뉴", dataRole: "file-menu", win,
          items,
        });
        row.appendChild(menu.panel);
        more.addEventListener("click", () => menu.toggle());
        row.addEventListener("contextmenu", (event) => {
          event.preventDefault();
          menu.open();
        });
      }
      return row;
    }

    const currentFileRow = (row, cid, path) => cid === conversationId && editableArtifacts && activeArtifact(path) && list.contains(row);

    function closeFileEdit(restoreFocus) {
      const edit = fileEdit;
      if (!edit) return;
      fileEdit = null;
      if (edit.editor.el.parentNode === edit.row) edit.row.removeChild(edit.editor.el);
      if (restoreFocus && currentFileRow(edit.row, edit.cid, edit.path)) edit.opener.focus();
    }

    function editFile(kind, row, opener, status, cid, path, name) {
      if (!currentFileRow(row, cid, path) || fileEdit?.editor.busy) return;
      closeFileEdit(false);
      closePreview(row);
      status.hidden = true;
      const editor = createArtifactEditor(doc, ctrl, {
        kind, id: cid, path, name,
        current: () => fileEdit?.editor === editor && currentFileRow(row, cid, path),
        onCancel: () => closeFileEdit(true),
        onSuccess(reply, newName) {
          closeFileEdit(true);
          const renamed = str(reply.renamed?.path) || path.slice(0, path.lastIndexOf("/") + 1) + newName;
          setText(status, kind === "rename" ? "파일 이름을 바꿨습니다. 현재 경로는 '" + renamed + "'입니다."
            : "'" + path + "' 파일을 휴지통으로 옮겼습니다. '대화 파일 → 휴지통'에서 복원할 수 있습니다.");
          status.hidden = false;
          opts.onArtifactEdit?.(cid, path, kind);
        },
      });
      fileEdit = { editor, row, opener, cid, path };
      row.appendChild(editor.el);
      editor.focus();
    }

    // ---- side preview of a generated image (png jpeg webp gif), read only, on a click ----
    // One pane for the view, holding one passive <img> of the trusted session-file route of the current conversation.
    // Never HTML/SVG/iframe, never another origin. Selecting another image replaces it; a conversation switch or destroy closes it.

    let imagePane = null;

    function closeImagePreview(restoreFocus) {
      const cur = imagePane;
      if (!cur) return;
      imagePane = null; // handlers of this pane check `imagePane === cur` and do nothing after this
      cur.img.removeAttribute("src");
      if (cur.panel.parentNode === el) el.removeChild(cur.panel);
      el.className = "session-view";
      if (restoreFocus && cur.opener && cur.opener.isConnected !== false && typeof cur.opener.focus === "function") cur.opener.focus();
    }

    function openImagePreview(opener, cid, path, name) {
      if (!cid || cid !== conversationId || !imagePreviewable(path)) return;
      closeImagePreview(false);
      const title = h(doc, "p", { cls: "session-image-preview-title", text: name, attrs: { dir: "auto", title: path, "data-role": "image-preview-title" } });
      const close = h(doc, "button", { cls: "ui-button ui-button--sm", text: "닫기", attrs: { type: "button", "aria-label": "이미지 미리보기 닫기", "data-role": "image-preview-close" } });
      const note = h(doc, "p", { cls: "session-note muted", text: "불러오는 중…", attrs: { role: "status", "data-role": "image-preview-note" } });
      const img = h(doc, "img", { cls: "session-image-preview-img", attrs: { alt: name, decoding: "async", "data-role": "image-preview-img" } });
      img.hidden = true;
      const head = h(doc, "div", { cls: "session-image-preview-head" }, [title, close]);
      const panel = h(doc, "aside", { cls: "ui-card session-image-preview", attrs: { role: "complementary", "aria-label": `이미지 미리보기: ${name}`, tabindex: "-1", "data-role": "image-preview", "data-path": path } }, [head, note, img]);
      const mine = { cid, panel, img, note, opener };
      imagePane = mine;
      const current = () => imagePane === mine && conversationId === cid && panel.parentNode === el;
      close.addEventListener("click", () => { if (imagePane === mine) closeImagePreview(true); });
      panel.addEventListener("keydown", (event) => {
        if (event.key !== "Escape" || imagePane !== mine) return;
        if (event.preventDefault) event.preventDefault();
        closeImagePreview(true);
      });
      el.appendChild(panel);
      el.className = "session-view has-image-preview";
      loadImagePreview(img, note, cid, path, current);
      if (typeof close.focus === "function") close.focus();
    }

    function destroy() {
      closeFileEdit(false);
      closeImagePreview(false);
      if (timer !== null) { win.clearTimeout(timer); timer = null; }
      lastSnap = null; // a late render timer has nothing to draw
      sourceRequest = null;
      clearSourceMark();
    }

    // ---- Read-only file preview in the card, on a click ----

    const previews = new WeakMap();

    function closePreview(row) {
      const cur = previews.get(row);
      if (!cur) return;
      previews.delete(row);
      if (cur.abort) { try { cur.abort.abort(); } catch { /* already finished */ } }
      if (cur.panel.parentNode === row) row.removeChild(cur.panel);
    }

    async function previewFile(row, cid, path, kind = "text") {
      if (!cid || cid !== conversationId) return;
      const { canRead, read, loading } = FILE_TEXT_PREVIEWS[kind];
      if (!canRead(path)) return;
      closePreview(row);
      const text = h(doc, "pre", { cls: "session-file-preview-text", attrs: { dir: "auto", "data-role": "file-preview-text" } });
      const note = h(doc, "p", { cls: "session-note muted", text: loading, attrs: { role: "status", "data-role": "file-preview-note" } });
      const close = h(doc, "button", { cls: "ui-button ui-button--sm", text: "닫기", attrs: { type: "button", "data-role": "file-preview-close" } });
      const panel = h(doc, "div", { cls: "session-file-preview-box", attrs: { "data-role": "file-preview", ...(kind === "text" ? {} : { "data-kind": kind }) } }, [text, note, close]);
      const abort = typeof AbortController === "function" ? new AbortController() : null;
      const mine = { panel, abort };
      previews.set(row, mine);
      close.addEventListener("click", () => closePreview(row));
      row.appendChild(panel);
      const result = await read(typeof win.fetch === "function" ? win : root, cid, path, abort?.signal);
      if (previews.get(row) !== mine || conversationId !== cid || panel.parentNode !== row) return;
      setText(text, result.text);
      setText(note, result.note);
      note.hidden = !result.note;
    }

    // The path is relative to the session folder: the page does not know the absolute path.
    async function copyPath(path, status) {
      const clip = clipboard();
      if (!clip || typeof clip.writeText !== "function") return;
      try { await clip.writeText(path); } catch { setText(status, "경로를 복사하지 못했습니다."); status.hidden = false; return; }
      setText(status, "경로를 복사했습니다.");
      status.hidden = false;
    }

    // "파일 복사": the core puts the file of artifacts/ on the Windows clipboard as a file object (one path, copy), for a
    // paste in the file explorer. Only for the conversation the card was drawn for while it is still the one shown.
    const activeArtifact = (path) => !!lastSnap && (!lastSnap.ai?.sidePanel || lastSnap.ai.sidePanel.canUseActiveArtifacts) && typeof path === "string" && path.startsWith("artifacts/") && sessionFilePath(path, { fileName: true }) === path;
    let copyingFile = false;
    async function copyFile(cid, path, status) {
      const fail = (message) => { setText(status, message || "파일을 복사하지 못했습니다."); status.hidden = false; };
      if (!cid || cid !== conversationId || !activeArtifact(path)) { fail("이 대화의 파일을 찾을 수 없습니다."); return; }
      if (copyingFile) return;
      copyingFile = true;
      let reply;
      try { reply = await ctrl.send({ type: "ai_session_copy_file", conversation_id: cid, path }); } catch { reply = null; } finally { copyingFile = false; }
      if (reply && reply.ok) { setText(status, "파일을 복사했습니다."); status.hidden = false; return; }
      fail(reply && typeof reply.error === "string" && reply.error ? reply.error : "");
    }

    let choosingApp = false;
    async function openWith(cid, path, status) {
      if (choosingApp || cid !== conversationId || !activeArtifact(path) || !OPEN_WITH_NAME.test(M.baseName(path))) return;
      choosingApp = true;
      status.hidden = true;
      try {
        const reply = await ctrl.query({ type: "ai_session_open_with", conversation_id: cid, path });
        if (cid === conversationId && activeArtifact(path) && !reply?.ok) {
          setText(status, reply?.error || "앱 선택 창을 열지 못했습니다.");
          status.hidden = false;
        }
      } finally { choosingApp = false; }
    }

    async function revealFile(path, status) {
      const reply = await ctrl.send({ type: "ai_session_reveal", conversation_id: conversationId, path });
      if (reply && reply.ok) { status.hidden = true; setText(status, ""); return; }
      setText(status, reply && typeof reply.error === "string" && reply.error ? reply.error : "폴더를 열지 못했습니다.");
      status.hidden = false;
    }

    // Under the last answer of an ended turn: one new file, or the list of changes.
    function filesCard(files, artifactLimitReached) {
      const status = h(doc, "p", { cls: "session-note muted session-file-status", attrs: { role: "status", "data-role": "file-status" } });
      status.hidden = true;
      const single = files.length === 1 && files[0].created;
      const title = single ? (files[0].observed ? "새 파일" : "만든 파일") : `파일 ${files.length}개 변경`;
      const kids = [h(doc, "p", { cls: "session-files-title", text: title, attrs: { "data-role": "file-card-title" } })];
      if (single) kids.push(fileRow(files[0], status, false));
      else kids.push(h(doc, "div", { cls: "session-file-list", attrs: { "data-role": "file-list" } }, files.map((file) => fileRow(file, status, true))));
      if (artifactLimitReached) kids.push(h(doc, "p", { cls: "session-note muted", text: "자동 확인 결과가 표시 한도(200개)에 도달했습니다. 전체 목록은 대화 파일에서 확인하세요.", attrs: { "data-role": "file-card-limit" } }));
      kids.push(status);
      return h(doc, "section", { cls: "ui-card session-files " + (single ? "is-single" : "is-list"), attrs: { "aria-label": title, "data-role": "file-card", "data-kind": single ? "created" : "changed" } }, kids);
    }

    // One chip of a sent message: a file (image: a small preview from the session-file route), a folder, a tab or a selection.
    function attachmentChip(item) {
      const type = item.type;
      let icon = "file";
      let label = item.name;
      let tip = "";
      let href = "";
      let thumb = false;
      const kids = [];
      if (type === "file") {
        const path = str(item.path).replace(/^\.\//, "");
        const isImage = /^image\//i.test(str(item.mimeType)) || IMAGE_EXT.test(item.name) || IMAGE_EXT.test(path);
        const isPdf = /^application\/pdf$/i.test(str(item.mimeType)) || /\.pdf$/i.test(item.name);
        icon = item.pastedText ? "text" : isImage ? "image" : isPdf ? "pdf" : "file";
        if (item.pastedText) { label = `붙여 넣은 글 · ${fmtCount(item.pastedText.characterCount)}자`; tip = item.pastedText.preview; }
        else tip = item.name;
        if (path && isImage && conversationId) {
          href = fileUrl(conversationId, path);
          thumb = true;
          kids.push(h(doc, "img", { cls: "ui-chip-thumb", attrs: { src: href, alt: item.name, loading: "lazy", "data-role": "session-chip-image" } }));
        }
      } else if (type === "directory") { icon = "folder"; tip = item.path; }
      else if (type === "tab") {
        icon = "tab";
        tip = item.url;
        if (/^https?:\/\//i.test(item.url)) href = item.url;
      } else if (type === "selection") {
        icon = "text";
        label = clip(item.text || item.name || "선택한 글", CHIP_TEXT);
        tip = Array.from(item.text).slice(0, CHIP_TIP).join("");
        // A quote of an earlier answer (docs/CEF_R5_CONTEXT.md 5.2): "답변 인용 · <first 40 characters>", the comment in the tip.
        if (item.sourceKind === "chat") {
          label = `답변 인용 · ${clip(item.text, ANNOTATION_LABEL)}`;
          if (item.comment) tip += `\n\n코멘트: ${Array.from(item.comment).slice(0, CHIP_TIP).join("")}`;
        }
      }
      if (!label) label = type === "selection" ? "선택한 글" : type === "tab" ? hostOf(item.url) || "탭" : "첨부";
      if (!thumb) kids.push(h(doc, "span", { cls: "attach-icon", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, icon)]));
      kids.push(h(doc, "span", { cls: "ui-chip-name", text: label, attrs: { dir: "auto", "data-role": "session-chip-label" } }));
      if (type === "tab" && hostOf(item.url)) kids.push(h(doc, "span", { cls: "ui-chip-sub attach-sub", text: hostOf(item.url), attrs: { dir: "ltr" } }));
      const attrs = { "data-role": "session-chip", "data-kind": type === "file" && item.pastedText ? "pasted" : type };
      if (type === "selection" && item.sourceKind === "chat") attrs["data-source"] = "chat";
      if (tip) attrs.title = tip;
      const inner = href
        ? h(doc, "a", { cls: "attach-chip-link", attrs: { href, target: "_blank", rel: "noopener noreferrer", "data-role": "session-chip-link" } }, kids)
        : h(doc, "span", { cls: "attach-chip-body" }, kids);
      return h(doc, "li", { cls: "ui-chip is-sent" + (thumb ? " ui-chip--image" : ""), attrs }, [inner]);
    }

    function userBubble(entry, cls, attrs = {}, key = "") {
      const files = arr(entry.attachments);
      const text = h(doc, "div", { cls: "message-text session-text", text: entry.text, attrs: { "data-role": "session-user-text" } });
      const kids = [text];
      const long = isLongText(entry.text);
      let expand = null;
      if (long) {
        const open0 = () => expandedUsers.has(key);
        const more = h(doc, "button", { cls: "session-more", attrs: { type: "button", "data-role": "session-user-more", "aria-expanded": "false" } });
        const apply = () => { const open = open0(); more.setAttribute("aria-expanded", String(open)); setText(more, open ? "접기" : "더 보기"); text.className = "message-text session-text" + (open ? "" : " is-clamped"); };
        more.addEventListener("click", () => { if (open0()) expandedUsers.delete(key); else expandedUsers.add(key); apply(); });
        expand = () => { expandedUsers.add(key); apply(); };
        apply();
        kids.push(more);
      }
      if (entry.images && entry.images.length) kids.push(images(entry.images, "session-user-images"));
      // A message with only attachments has no empty bubble: the chips stand alone.
      const bubble = entry.text.trim() === "" && files.length && !(entry.images && entry.images.length) ? null : h(doc, "div", { cls: "session-bubble" }, kids);
      const parts = [];
      if (files.length) parts.push(h(doc, "ul", { cls: "attach-chips session-chips", attrs: { "aria-label": "첨부", "data-role": "session-chips" } }, files.map(attachmentChip)));
      if (bubble) parts.push(bubble);
      const wrap = h(doc, "div", { cls: cls + (files.length ? " has-chips" : ""), attrs: { "data-role": "session-user", ...attrs } }, parts);
      return { wrap, bubble, expand };
    }

    function steeringEl(entry) {
      const { wrap } = userBubble(entry, "session-user is-steering", { "data-steering-state": entry.state, "data-role": "session-steering" }, `${entry.key}`);
      return wrap;
    }

    // ---- one turn ----

    function usageDetails(turn) {
      const { requests, unreported, tokens } = turn.usage;
      const fields = [
        ["input", "입력(캐시 제외)"], ["output", "출력"],
        ["cacheRead", "캐시 읽기"], ["cacheWrite", "캐시 쓰기"], ["totalTokens", "공급자 보고 합계"],
      ];
      const format = (n) => n.toLocaleString("ko-KR");
      const line = (text) => h(doc, "p", { cls: "ui-caption", text });
      const panelId = `session-usage-${turn.key}`;
      const panel = h(doc, "div", { attrs: { id: panelId, "data-role": "session-usage-panel" } });
      function fill() {
        panel.appendChild(line(`모델 요청 ${format(requests)}건(저장된 응답 기준) · 사용량 미보고 ${format(unreported)}건`));
        for (const [field, label] of fields) {
          const { sum, reported } = tokens[field];
          const coverage = reported < requests ? ` (${format(reported)}건 보고)` : "";
          panel.appendChild(line(sum === null ? `${label} 미보고` : `${label} ${format(BigInt(sum))}토큰${coverage}`));
        }
      }
      const button = h(doc, "button", {
        cls: "ui-fold session-fold-head", attrs: { type: "button", "aria-controls": panelId, "data-role": "session-usage-toggle" },
      }, [
        h(doc, "span", { text: "토큰 사용량" }),
        h(doc, "span", { cls: "session-arrow", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, "chevron-right")]),
      ]);
      const wrap = h(doc, "div", { attrs: { "data-role": "session-usage" } }, [button, panel]);
      const apply = () => {
        const open = openUsage.has(turn.key);
        if (open && !panel.children.length) fill();
        wrap.className = "session-fold" + (open ? " is-open" : "");
        button.setAttribute("aria-expanded", String(open));
        panel.hidden = !open;
      };
      button.addEventListener("click", () => {
        if (openUsage.has(turn.key)) openUsage.delete(turn.key);
        else openUsage.add(turn.key);
        apply();
      });
      apply();
      return wrap;
    }

    function turnEl(turn, stamp, showUsage) {
      /** @type {any} */
      const refs = { user: null, answer: null, expandUser: null };
      const li = h(doc, "li", { cls: "session-turn", attrs: { "data-role": "session-turn", "data-turn": turn.key, "data-running": String(turn.running) } });
      for (const mark of arr(turn.branches)) li.appendChild(branchLine(mark));
      if (turn.divider) li.appendChild(h(doc, "p", { cls: "ui-stamp session-divider", text: stampLabel(turn.divider.ts, stamp), attrs: { "data-role": "session-divider" } }));
      if (turn.routineResult) li.appendChild(routineResultLine(turn.routineResult));
      if (turn.user) {
        const { wrap, bubble, expand } = userBubble(turn.user, "session-user", {}, `u:${turn.key}`);
        refs.user = wrap;
        if (editing && editing.rowId === turn.user.id) {
          // The chips stay as they are; the bubble gives its place to the editor.
          if (bubble) wrap.removeChild(bubble);
          wrap.className += " is-editing";
          wrap.appendChild(editing.box);
        } else {
          refs.expandUser = expand;
          const actions = h(doc, "span", { cls: "session-user-actions" + (bubble ? "" : " is-inline"), attrs: { "data-role": "session-user-actions" } });
          if (canEdit(turn)) actions.appendChild(editButton(turn));
          if (bubble) actions.appendChild(copyButton(() => turn.user.text));
          if (canRememberUser(turn)) actions.appendChild(rememberButton("user", turn.user.id, turn.user.timestamp, turn.user.text));
          if (actions.children.length) (bubble || wrap).appendChild(actions);
        }
        li.appendChild(wrap);
        if (canRememberUser(turn)) for (const node of rememberExtras("user", turn.user.id)) li.appendChild(node);
      }

      let tick = null;
      const agentTicks = []; // the times of the subagents that are running
      const fold = turn.fold;
      if (fold.exists || turn.body.length) {
        const rows = []; // { el, alwaysVisible }
        const body = h(doc, "div", { cls: "session-fold-body", attrs: { "data-role": "fold-body" } });
        for (const entry of turn.body) {
          if (entry.type === "subagent-done") { rows.push({ el: subagentDoneLine(entry), alwaysVisible: true }); continue; }
          if (entry.type === "steering") { const node = steeringEl(entry); rows.push({ el: node, alwaysVisible: true }); continue; }
          if (entry.type === "content") { rows.push({ el: h(doc, "div", { cls: "session-note", attrs: { "data-role": "session-note" } }, [markdown(entry.text, turn.running, undefined, { allowDraftActions: false })]), alwaysVisible: false }); continue; }
          const streaming = entry.status === "streaming";
          const holder = h(doc, "ol", { cls: "session-lines", attrs: { "data-role": "session-lines" } });
          for (const line of entry.lines) holder.appendChild(line.type === "agents" ? agentsEl(line, agentTicks) : line.type === "group" ? groupEl(line, streaming) : lineEl(line, streaming));
          if (entry.lines.length) rows.push({ el: holder, alwaysVisible: false });
        }
        for (const row of rows) body.appendChild(row.el);
        const foldEl = h(doc, "section", { cls: "session-fold", attrs: { "data-role": "session-fold" } });
        if (fold.headerVisible) {
          const open0 = () => (openTurns.has(turn.key) ? openTurns.get(turn.key) : fold.defaultOpen);
          const label = h(doc, "span", { cls: "session-fold-label" + (fold.running ? " is-shimmer" : ""), attrs: { "data-role": "fold-label" } });
          const arrow = h(doc, "span", { cls: "session-arrow", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, "chevron-right")]);
          const head = h(doc, "button", { cls: "ui-fold session-fold-head", attrs: { type: "button", "aria-expanded": "false", "data-role": "fold-toggle" } }, [label, arrow]);
          const apply = () => {
            const open = open0();
            head.setAttribute("aria-expanded", String(open));
            foldEl.className = "session-fold" + (open ? " is-open" : "");
            for (const row of rows) row.el.hidden = !open && !row.alwaysVisible; // steering and subagent notices stay visible
          };
          head.addEventListener("click", () => { openTurns.set(turn.key, !open0()); apply(); });
          tick = (at) => setText(label, M.foldHeader(fold, at));
          tick(stamp);
          apply();
          foldEl.appendChild(head);
        }
        foldEl.appendChild(body);
        li.appendChild(foldEl);
      }

      if (turn.answer) {
        const answer = h(doc, "div", { cls: "session-answer", attrs: { "data-role": "session-answer" } }, [
          h(doc, "div", { cls: "session-text session-md", attrs: { "data-role": "session-answer-text" } }, [markdown(turn.answer.text, turn.running, turn.running ? undefined : saveCsv, { allowDraftActions: !turn.running })]),
        ]);
        if (!turn.running && arr(turn.files).length) answer.appendChild(filesCard(turn.files, turn.artifactLimitReached));
        if (!turn.running) {
          const meta = h(doc, "div", { cls: "ui-meta session-answer-meta", attrs: { "data-role": "session-answer-meta" } });
          if (typeof fold.endTs === "number") meta.appendChild(h(doc, "span", { cls: "session-answer-time", text: stampLabel(fold.endTs, stamp), attrs: { "data-role": "session-answer-time" } }));
          meta.appendChild(copyButton(() => answerText(turn.answer.text))); // shown on hover or focus, after the time so the time does not move
          if (canFeedback(turn)) meta.appendChild(feedbackGroup(turn.feedbackRowId, turn.feedbackAt));
          if (canBranch(turn)) meta.appendChild(branchButton(turn.answerRowId));
          if (canRememberAnswer(turn)) meta.appendChild(rememberButton("assistant", turn.rememberRowId, turn.rememberAt, turn.answer.text));
          answer.appendChild(meta);
          if (canRememberAnswer(turn)) for (const node of rememberExtras("assistant", turn.rememberRowId)) answer.appendChild(node);
          if (branchNotice && branchNotice.conversationId === conversationId && branchNotice.rowId === turn.answerRowId) answer.appendChild(branchNoticeEl(branchNotice.text));
          if (canFeedback(turn) && feedbackNotice && feedbackNotice.conversationId === conversationId && feedbackNotice.rowId === turn.feedbackRowId) answer.appendChild(h(doc, "p", { cls: "ui-notice-text session-branch-error", text: feedbackNotice.text, attrs: { role: "alert", "data-role": "session-feedback-error" } }));
        }
        li.appendChild(answer);
        refs.answer = answer;
      }
      if (showUsage) li.appendChild(usageDetails(turn));
      // The app was restarted while this turn was running, and the run went on (docs/CEF_R9_SESSIONS.md 5).
      if (agentTicks.length) {
        const foldTick = tick;
        tick = (at) => { if (foldTick) foldTick(at); for (const paint of agentTicks) paint(at); };
      }
      if (turn.restarts) li.appendChild(h(doc, "p", { cls: "ui-stamp session-restarted", text: "앱을 다시 시작해 이어서 실행했습니다.", attrs: { "data-role": "session-restarted" } }));
      if (turn.budgetNotice) li.appendChild(h(doc, "div", { cls: "ui-notice ui-notice--quiet session-error", attrs: { role: "status", "data-role": "session-turn-budget-notice" } }, [
        svgIcon(doc, "info"),
        h(doc, "p", { cls: "ui-notice-text", text: turn.budgetNotice }),
      ]));
      if (turn.error) {
        const aborted = turn.error.kind === "aborted";
        const box = h(doc, "div", { cls: "ui-notice session-error" + (aborted ? " ui-notice--quiet" : ""), attrs: { role: "alert", "data-role": "session-error", "data-kind": turn.error.kind } }, [
          svgIcon(doc, aborted ? "info" : "warning"),
          h(doc, "div", { cls: "ui-notice-text" }, [
            h(doc, "strong", { text: aborted ? "작업이 중단되었습니다" : "응답을 마치지 못했습니다" }),
            h(doc, "p", { cls: "session-error-text", text: turn.error.message }),
          ]),
        ]);
        if (turn.error.retry) box.appendChild(retryButton());
        li.appendChild(box);
      }
      return { el: li, tick, refs };
    }

    // ---- go to a saved message ----

    function clearSourceMark() {
      if (!sourceMark) return;
      const { node, attribute, timer } = sourceMark;
      sourceMark = null;
      try { win.clearTimeout(timer); } catch { /* nothing to cancel */ }
      node.removeAttribute("aria-current");
      node.removeAttribute(attribute);
      if (node.style) node.style.outline = "";
    }

    // Row ids can be reused after editing. The row's time must also match, and search checks the role.
    function focusSource(target) {
      if (!target || typeof target.conversationId !== "string" || target.conversationId === "" || !isNum(target.rowId) || !isNum(target.at)) return false;
      clearSourceMark();
      showEditNotice("");
      sourceRequest = { ...target, since: now(), seen: false };
      if (lastSnap) render(lastSnap);
      return true;
    }

    function memorySourceRole(turn, request) {
      if (turn.user && turn.user.id === request.rowId && turn.user.timestamp === request.at && turn.user.steered !== true) return "user";
      if (turn.answer && !turn.running && turn.rememberRowId === request.rowId && turn.rememberAt === request.at) return "assistant";
      return null;
    }

    // Called by render once the shown state is known. true = the view scrolled to the message (no scroll to the end).
    function settleSource() {
      const req = sourceRequest;
      if (!req) return false;
      if (now() - req.since > SOURCE_WAIT_MS) { sourceRequest = null; return false; }
      if (conversationId === req.conversationId) req.seen = true;
      else if (req.seen) { sourceRequest = null; return false; }
      // The conversation is not on screen yet, or its record is still being read: ask nothing, wait for the next state.
      if (conversationId !== req.conversationId || store.behind()) return false;
      sourceRequest = null;
      const isSearch = req.kind === "search";
      let refs = null;
      let role = null;
      if ((isSearch ? searchSourceAllowed : ordinaryNow) && model) {
        for (const turn of model.turns) {
          if (isSearch) {
            const source = M.transcriptSource(turn, req.role);
            if (source?.rowId !== req.rowId || source.at !== req.at) continue;
            role = req.role;
          } else {
            role = memorySourceRole(turn, req);
            if (!role) continue;
          }
          refs = cache.get(turn.key)?.refs;
          break;
        }
      }
      const node = role === "user" ? refs?.user : refs?.answer;
      if (!node) { showEditNotice(isSearch ? SEARCH_MATCH_MISSING : SOURCE_MISSING); return false; }
      showEditNotice("");
      if (isSearch && role === "user") refs.expandUser?.();
      node.setAttribute("tabindex", "-1");
      node.setAttribute("aria-current", "true");
      const attribute = isSearch ? "data-search-match" : "data-memory-source";
      node.setAttribute(attribute, "true");
      if (node.style) node.style.outline = "2px solid currentColor";
      if (typeof node.scrollIntoView === "function") node.scrollIntoView({ block: "center" });
      try { node.focus({ preventScroll: true }); } catch { /* not focusable here */ }
      sourceMark = { node, attribute, timer: win.setTimeout(clearSourceMark, SOURCE_MARK_MS) };
      return true;
    }

    // ---- editing a user message in place (docs/CEF_R9_SESSIONS.md 1.1) ----

    // Not for a message that has no row id yet, nor in an archived conversation. A steering message and a queued
    // message are not drawn by turnEl (the queue has its own editor), and the old structure never reaches this view.
    // What the drawing of a turn depends on besides the turn: its branch button, the refusal near it, and whether the
    // conversations its branch lines name can be opened.
    // Whether the conversations of the subagents of a turn can be opened (a line is a button only then).
    const agentsKey = (turn) => {
      const out = [];
      for (const entry of arr(turn.body)) {
        if (entry.type === "subagent-done") out.push(agentOpenable(entry.taskId) ? 1 : 0);
        for (const line of arr(entry.lines)) if (line.type === "agents") for (const call of line.calls) out.push(agentOpenable(call.agent.taskId) ? 1 : 0);
      }
      return out.join("");
    };
    const branchKey = (turn) => `${turn.answerRowId !== undefined && branching.has(turn.answerRowId)}|${branchNotice && branchNotice.rowId === turn.answerRowId ? branchNotice.text : ""}|${arr(turn.branches).map((mark) => sourceOpenable(mark.parentId)).join(",")}|${agentsKey(turn)}`;
    // A finished answer with a row of its own, not in a conversation that is put away.
    const canBranch = (turn) => !!turn.answer && !turn.running && typeof turn.answerRowId === "number" && !archivedNow && !lastSnap?.ai?.sidePanel?.sideChat;
    // A finished answer of an ordinary conversation, written to the record as a whole (not a failed or stopped one), not put away.
    const canFeedback = (turn) => !!turn.answer && !turn.running && typeof turn.feedbackRowId === "number" && typeof turn.feedbackAt === "number" && ordinaryNow && !archivedNow && !lastSnap?.ai?.sidePanel?.sideChat;
    const feedbackKey = (turn) => `${typeof turn.feedbackRowId === "number" ? store.feedback(turn.feedbackRowId) || "" : ""}|${feedbackNotice && feedbackNotice.rowId === turn.feedbackRowId ? feedbackNotice.text : ""}`;
    // "기억하기": a finished answer that is one stored row, or a plain text message of the user that is a stored row of its own
    // (no image, no attachment, not a steering message). Never a tool line, a hidden note, a queued or a streaming message,
    // and only in an ordinary conversation that is not put away.
    const rememberHere = () => ordinaryNow && !archivedNow && !lastSnap?.ai?.sidePanel?.sideChat;
    const canRememberAnswer = (turn) => !!turn.answer && !turn.running && isNum(turn.rememberRowId) && isNum(turn.rememberAt) && str(turn.answer.text).trim() !== "" && rememberHere();
    const canRememberUser = (turn) => {
      const user = turn.user;
      return !!user && !turn.running && isNum(user.id) && isNum(user.timestamp) && str(user.text).trim() !== "" && arr(user.images).length === 0 && arr(user.attachments).length === 0 && user.steered !== true && rememberHere();
    };
    const rememberKey = (turn) => {
      const one = (kind, rowId) => `${sameRemember(kind, rowId, remember) ? `open:${remember.busy}:${remember.error}` : ""}${rememberNote && rememberNote.conversationId === conversationId && sameRemember(kind, rowId, rememberNote) ? "done" : ""}`;
      return `${canRememberAnswer(turn) ? one("assistant", turn.rememberRowId) : "-"}|${canRememberUser(turn) ? one("user", turn.user.id) : "-"}`;
    };
    const canEdit = (turn) => !!turn.user && typeof turn.user.id === "number" && !archivedNow;
    // What a message may be sent with when its text is empty: a file, a folder or a selection (a tab alone is not enough).
    const keepsContent = (user) => arr(user.attachments).some((item) => item && (item.type === "file" || item.type === "directory" || item.type === "selection"));
    const revisionOf = (snap) => { const value = snap && snap.ai && snap.ai.session ? snap.ai.session.transcript_revision : 0; return typeof value === "number" ? value : 0; };

    function editButton(turn) {
      const btn = h(doc, "button", { cls: "ui-button ui-button--icon ui-button--sm session-edit", attrs: { type: "button", "data-role": "session-edit", "aria-label": "고치기", title: "고치기" } }, [svgIcon(doc, "pencil")]);
      btn.addEventListener("click", () => openEditor(turn));
      editButtons.set(turn.user.id, btn);
      return btn;
    }

    function showEditNotice(text) {
      if (!editNotice) return;
      editNotice.hidden = !text;
      const line = editNotice.children[1] ? editNotice.children[1].children[0] : null;
      if (line) setText(line, text || "");
    }

    // Closes the editor. `repaint`: draw the bubble again (not needed when a render follows anyway); `focus`: back to its icon.
    function closeEditor(repaint, focus) {
      const open = editing;
      if (!open) return;
      editing = null;
      cache.clear();
      if (repaint && lastSnap) render(lastSnap);
      if (focus) { const btn = editButtons.get(open.rowId); if (btn) btn.focus(); }
    }

    function openEditor(turn) {
      if (!canEdit(turn)) return;
      closeEditor(false, false);
      showEditNotice("");
      const user = turn.user;
      const ed = { rowId: user.id, conversationId, revision: revisionOf(lastSnap), busy: false, asking: false, error: "", later: 0 };
      const sendable = () => ed.area.value.trim() !== "" || keepsContent(user);
      const area = h(doc, "textarea", { cls: "ui-input session-edit-text", attrs: { rows: "3", placeholder: "메시지 고치기", "aria-label": "메시지 고치기", "data-role": "session-edit-text" } });
      area.value = user.text;
      const error = h(doc, "p", { cls: "ui-notice-text session-edit-error", attrs: { role: "alert", "data-role": "session-edit-error" } });
      const busy = h(doc, "p", { cls: "ui-meta session-edit-busy", text: "고치는 중...", attrs: { role: "status", "data-role": "session-edit-busy" } });
      const question = h(doc, "p", { cls: "session-edit-question", attrs: { role: "alert", "data-role": "session-edit-confirm-text" } });
      const confirmSend = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--solid", text: "고쳐서 보내기", attrs: { type: "button", "data-role": "session-edit-confirm-send" } });
      const confirmCancel = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: "취소", attrs: { type: "button", "data-role": "session-edit-confirm-cancel" } });
      const ask = h(doc, "div", { cls: "session-edit-confirm", attrs: { "data-role": "session-edit-confirm" } }, [question, h(doc, "div", { cls: "ui-card-actions" }, [confirmCancel, confirmSend])]);
      const cancel = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: "취소", attrs: { type: "button", "data-role": "session-edit-cancel" } });
      const send = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--solid", text: "보내기", attrs: { type: "button", "data-role": "session-edit-send" } });
      const actions = h(doc, "div", { cls: "ui-card-actions session-edit-actions", attrs: { "data-role": "session-edit-actions" } }, [cancel, send]);
      const box = h(doc, "div", { cls: "session-edit-box", attrs: { "data-role": "session-editor" } }, [area, error, busy, ask, actions]);
      Object.assign(ed, { box, area });

      function paint() {
        area.disabled = ed.busy || ed.asking;
        area.setAttribute("aria-busy", String(ed.busy));
        error.hidden = !ed.error;
        setText(error, ed.error);
        busy.hidden = !ed.busy;
        ask.hidden = !ed.asking;
        actions.hidden = ed.asking;
        setText(question, ed.asking ? `이 메시지 뒤의 대화 ${ed.later}개가 지워집니다.` : "");
        cancel.disabled = ed.busy;
        send.disabled = ed.busy || !sendable();
        confirmSend.disabled = ed.busy;
        confirmCancel.disabled = ed.busy;
      }
      async function submit(confirmed) {
        if (editing !== ed || ed.busy || !sendable()) return;
        if (!confirmed) {
          // Turns after the turn of this message: they are deleted with it, so the user is asked once.
          const later = M.countLaterTurns(store.rows(), ed.rowId);
          if (later > 0) { ed.later = later; ed.asking = true; paint(); confirmSend.focus(); return; }
        }
        ed.busy = true;
        ed.error = "";
        paint();
        let reply = null;
        try { reply = await ctrl.send({ type: "ai_session_edit_message", conversation_id: ed.conversationId, row_id: ed.rowId, text: area.value }); } catch { reply = null; }
        if (editing !== ed) return; // the conversation was switched meanwhile
        ed.busy = false;
        const rewritten = revisionOf(lastSnap) !== ed.revision; // the record changed although the reply may say otherwise: the rows are read again
        if (reply && reply.ok) {
          if (typeof reply.row_id === "number") pendingScroll = { conversationId: ed.conversationId, rowId: reply.row_id, fromRevision: ed.revision };
          closeEditor(true, false);
          return;
        }
        ed.asking = false;
        ed.error = str(reply && reply.error) || EDIT_FAILED;
        if (rewritten) { closeEditor(true, false); showEditNotice(ed.error); return; } // the message is no longer where the editor stood
        paint();
        area.focus();
      }
      area.addEventListener("input", () => { if (ed.error) { ed.error = ""; } paint(); });
      area.addEventListener("change", () => paint());
      area.addEventListener("keydown", (event) => {
        if (event.isComposing || event.keyCode === 229) return; // IME in progress: its Enter picks a candidate
        if (event.key === "Enter" && !event.shiftKey) { if (event.preventDefault) event.preventDefault(); if (!event.repeat) submit(false); } // a held key sends nothing
        else if (event.key === "Escape") { if (event.preventDefault) event.preventDefault(); if (!ed.busy) closeEditor(true, true); }
      });
      // Escape on a button of the editor: out of the question first, then out of the editor.
      box.addEventListener("keydown", (event) => {
        if (event.target === area || event.key !== "Escape" || ed.busy) return;
        if (event.preventDefault) event.preventDefault();
        if (ed.asking) { ed.asking = false; paint(); area.focus(); } else closeEditor(true, true);
      });
      // A key held down while the question appears must not confirm it: repeats of the key never press the button.
      confirmSend.addEventListener("keydown", (event) => { if (event.repeat && (event.key === "Enter" || event.key === " ") && event.preventDefault) event.preventDefault(); });
      confirmSend.addEventListener("click", () => { submit(true); });
      confirmCancel.addEventListener("click", () => { if (ed.busy) return; ed.asking = false; paint(); area.focus(); });
      cancel.addEventListener("click", () => { if (!ed.busy) closeEditor(true, true); });
      send.addEventListener("click", () => { submit(false); });
      paint();
      editing = ed;
      cache.clear();
      if (lastSnap) render(lastSnap);
      area.focus();
      if (typeof area.setSelectionRange === "function") { const end = area.value.length; area.setSelectionRange(end, end); }
    }

    function retryButton() {
      return h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline session-retry-button", text: "다시 시도", attrs: { type: "button", "data-role": "session-retry" }, on: { click: () => ctrl.send({ type: "ai_session_continue", conversation_id: conversationId }) } });
    }

    // ---- bottom lines ----

    const running = h(doc, "div", { cls: "session-running", attrs: { role: "status", "data-role": "session-running" } });
    // The two quiet notices keep their text in the node that carries the role; the box around it holds the icon.
    const quiet = (icon, text, cls) => h(doc, "div", { cls: "ui-notice ui-notice--quiet " + cls }, [svgIcon(doc, icon), text]);
    const retryLine = h(doc, "p", { cls: "ui-notice-text session-retry-line", attrs: { role: "status", "data-role": "session-retrying" } });
    const interrupted = h(doc, "p", { cls: "ui-notice-text session-interrupted", text: "중단됨 - 대신 무엇을 할까요?", attrs: { "data-role": "session-interrupted" } });
    const retryBox = quiet("spinner", retryLine, "session-retry-box");
    const interruptedBox = quiet("info", interrupted, "session-interrupted-box");
    const bottomError = h(doc, "div", { cls: "ui-notice session-error", attrs: { role: "alert", "data-role": "session-error-bottom" } });
    for (const node of [running, retryLine, retryBox, interrupted, interruptedBox, bottomError]) node.hidden = true;
    // After a stop by the user the interruption line also offers the retry.
    const interruptedRetry = retryButton();
    interruptedRetry.hidden = true;
    interruptedBox.appendChild(interruptedRetry);
    editNotice = h(doc, "div", { cls: "ui-notice session-error", attrs: { role: "alert", "data-role": "session-edit-notice" } }, [svgIcon(doc, "warning"), h(doc, "div", { cls: "ui-notice-text" }, [h(doc, "p", { cls: "session-error-text" })])]);
    editNotice.hidden = true;
    for (const node of [running, retryBox, interruptedBox, bottomError, editNotice]) tail.appendChild(node);
    let runningKey = null;

    function paintRunning(value) {
      running.hidden = !value;
      if (!value) { runningKey = null; while (running.children.length) running.removeChild(running.children[0]); return; }
      const key = JSON.stringify([value.kind, value.title, value.icon, value.tail ? value.tail.calls.map((c) => [c.key, c.title, c.phase, c.hasResult]) : null]);
      if (key === runningKey) return;
      runningKey = key;
      while (running.children.length) running.removeChild(running.children[0]);
      const label = h(doc, "span", { cls: "session-title is-shimmer", text: value.title, attrs: { "data-role": "running-title" } });
      const icon = h(doc, "span", { cls: "session-icon", attrs: { "aria-hidden": "true" } }, [toolIcon(doc, value.icon)]);
      if (value.tail) {
        const arrow = h(doc, "span", { cls: "session-arrow", attrs: { "aria-hidden": "true" } }, [svgIcon(doc, "chevron-right")]);
        const head = h(doc, "button", { cls: "session-line-row", attrs: { type: "button", "aria-expanded": String(!!openLines.get("running-tail")), "data-role": "running-toggle" } }, [icon, label, arrow]);
        const inner = h(doc, "ol", { cls: "session-group-list", attrs: { "data-role": "running-lines" } }, value.tail.calls.map((call) => lineEl(call, true)));
        inner.hidden = !openLines.get("running-tail");
        head.addEventListener("click", () => { const open = !openLines.get("running-tail"); openLines.set("running-tail", open); head.setAttribute("aria-expanded", String(open)); inner.hidden = !open; });
        running.appendChild(head);
        running.appendChild(inner);
      } else {
        running.appendChild(h(doc, "div", { cls: "session-line-row" }, [icon, label]));
      }
    }

    // ---- render ----

    function schedule() {
      if (timer !== null) return;
      timer = win.setTimeout(() => { timer = null; if (lastSnap) render(lastSnap, true); }, 1000);
    }

    function render(snap, fromTimer = false) {
      lastSnap = snap;
      const ai = snap.ai;
      const session = ai.session;
      conversationId = ai.workspace.active_id;
      editableArtifacts = !!conversationId && session?.id === conversationId &&
        !arr(ai.workspace.subagents).some((item) => item.id === conversationId) &&
        (!ai.sidePanel || ai.sidePanel.canUseActiveArtifacts === true) &&
        (!ctrl.canEditArtifacts || ctrl.canEditArtifacts(conversationId));
      if (fileEdit && (!editableArtifacts || fileEdit.cid !== conversationId)) closeFileEdit(false);
      if (imagePane && imagePane.cid !== conversationId) closeImagePreview(false);
      if (!session || !conversationId) { closeImagePreview(false); el.hidden = true; return; }
      el.hidden = false;
      const revision = typeof session.transcript_revision === "number" ? session.transcript_revision : 0;
      const feedbackRevision = typeof session.feedback_revision === "number" ? session.feedback_revision : null;
      store.sync(conversationId, session.last_row_id, revision, feedbackRevision);
      // A mark changed (here or in another view): an error shown about an earlier try is out of date.
      if (feedbackRevision !== seenFeedbackRevision) { seenFeedbackRevision = feedbackRevision; if (feedbackNotice) { feedbackNotice = null; cache.clear(); } }
      // Row ids are positions in the record: after an edit new rows reuse them, so what is remembered per row id is dropped.
      const stateKey = `${conversationId}#${revision}`;
      if (stateKey !== seenKey) {
        if (seenKey !== null) { fullTexts.clear(); expandedUsers.clear(); openUsage.clear(); cache.clear(); lastLive = null; }
        if (seenKey !== null && !seenKey.startsWith(`${conversationId}#`)) { pendingScroll = null; showEditNotice(""); }
        seenKey = stateKey;
      }
      const conv = arr(ai.workspace.conversations).find((item) => item.id === conversationId);
      const archived = !!(conv && conv.archived);
      if (archived !== archivedNow) { archivedNow = archived; cache.clear(); }
      // Only an ordinary conversation takes marks: not a routine's home or run, a subagent's, or one that is only read.
      const ordinary = !!conv && !conv.routine_home && !conv.routine_run && !conv.subagent && conv.migrated !== false;
      searchSourceAllowed = ordinary && !conv.private && !conv.incognito && !conv.ephemeral &&
        !conv.side_chat_parent_id && conv.trigger?.type !== "sidechat";
      if (ordinary !== ordinaryNow) { ordinaryNow = ordinary; cache.clear(); }
      if (branchNotice && branchNotice.conversationId !== conversationId) { branchNotice = null; cache.clear(); }
      if (editing && editing.conversationId !== conversationId) { editing = null; cache.clear(); }
      if (feedbackNotice && feedbackNotice.conversationId !== conversationId) { feedbackNotice = null; cache.clear(); }
      // The editor belongs to the conversation and the record it was opened in (row ids are reused after an edit).
      if (remember && (remember.conversationId !== conversationId || remember.revision !== revision || !rememberHere())) { remember = null; cache.clear(); }
      if (rememberNote && rememberNote.conversationId !== conversationId) { rememberNote = null; cache.clear(); }
      let effective = session;
      if (session.live) lastLive = session.live;
      else if (store.behind() && lastLive) effective = { ...session, live: lastLive };
      else lastLive = null;

      const stamp = now();
      const key = `${conversationId}|${store.version()}|${JSON.stringify(effective)}`;
      if (key !== modelKey) {
        model = M.buildSessionModel({ rows: store.rows(), session: effective, now: stamp });
        modelKey = key;
        sources = new Map(arr(model.sources).map((source) => [source.id, source]));
        sourcesKey = JSON.stringify(model.sources);
      }

      // The message being edited is gone (the record was rewritten, or the conversation was archived): no editor stands in its place.
      if (editing && !editing.busy && !store.behind() && (editing.revision !== revision || archivedNow || !model.turns.some((turn) => turn.user && turn.user.id === editing.rowId))) {
        if (editing.error) showEditNotice(editing.error); // a refusal the editor can no longer show
        editing = null;
        cache.clear();
      }
      const scroll = opts.scroller;
      const following = !scroll || scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 80;

      const live = new Set();
      const nodes = [];
      const ticks = [];
      for (const turn of model.turns) {
        const showUsage = !!turn.usage && ordinaryNow && !ai.sidePanel?.sideChat;
        const sig = `${conversationId}|${sourcesKey}|${archivedNow}|${branchKey(turn)}|${feedbackKey(turn)}|${rememberKey(turn)}|${showUsage}|${editableArtifacts}|${ai.sidePanel?.canUseActiveArtifacts}|${JSON.stringify(turn)}`;
        let entry = cache.get(turn.key);
        if (!entry || entry.sig !== sig) { entry = { sig, ...turnEl(turn, stamp, showUsage) }; cache.set(turn.key, entry); }
        live.add(turn.key);
        nodes.push(entry.el);
        if (entry.tick && turn.fold.running && turn.fold.endTs === null) ticks.push(entry.tick);
      }
      // A branch row with no turn after it (a branch no message followed yet) stands on its own at the end.
      arr(model.tailBranches).forEach((mark, index) => {
        const key = `branch:${mark.id}:${index}`;
        const sig = `${conversationId}|${sourceOpenable(mark.parentId)}|${JSON.stringify(mark)}`;
        let entry = cache.get(key);
        if (!entry || entry.sig !== sig) { entry = { sig, el: h(doc, "li", { cls: "session-turn", attrs: { "data-role": "session-branch-row" } }, [branchLine(mark)]) }; cache.set(key, entry); }
        live.add(key);
        nodes.push(entry.el);
      });
      for (const stale of [...cache.keys()]) if (!live.has(stale)) cache.delete(stale);
      reconcile(list, nodes);
      if (fileEdit && !currentFileRow(fileEdit.row, fileEdit.cid, fileEdit.path)) closeFileEdit(false);
      for (const tick of ticks) tick(stamp);
      empty.hidden = !model.empty;

      // While rows are still being fetched the indicator would be a guess: keep what is on screen.
      const held = store.behind() ? { ...(hold || { key: "", since: stamp, value: null }), waitMs: 0 } : M.holdIndicator(hold, model.indicator, stamp);
      hold = { key: held.key, since: held.since, value: held.value };
      paintRunning(held.value);
      retryLine.hidden = !model.retry;
      retryBox.hidden = !model.retry;
      setText(retryLine, model.retry ? `다시 시도 중... ${model.retry.attempt}/${model.retry.max}` : "");
      interrupted.hidden = !model.interrupted;
      interruptedBox.hidden = !model.interrupted;
      interruptedRetry.hidden = !model.interruptedRetry;
      const err = model.sessionError;
      bottomError.hidden = !err;
      while (bottomError.children.length) bottomError.removeChild(bottomError.children[0]);
      if (err) {
        bottomError.appendChild(svgIcon(doc, "warning"));
        bottomError.appendChild(h(doc, "div", { cls: "ui-notice-text" }, [h(doc, "p", { cls: "session-error-text", text: err.message })]));
        if (err.retry) bottomError.appendChild(retryButton());
      }

      // After an edit: the edited message, once the rows of the new revision are in (not before, the old rows may hold the same id).
      let scrolled = false;
      if (pendingScroll && pendingScroll.conversationId === conversationId && revision !== pendingScroll.fromRevision && !store.behind()) {
        const target = model.turns.find((turn) => turn.user && turn.user.id === pendingScroll.rowId);
        const found = target ? cache.get(target.key) : null;
        if (found && typeof found.el.scrollIntoView === "function") { found.el.scrollIntoView({ block: "nearest" }); scrolled = true; }
        pendingScroll = null;
      }
      if (settleSource()) scrolled = true;
      if (scroll && following && !scrolled) scroll.scrollTop = scroll.scrollHeight;
      if (ticks.length || held.waitMs > 0) schedule();
      void fromTimer;
    }

    return { el, render, destroy, store, openTurns, openLines, model: () => model, focusSource };
  }

  // ---- dock above the composer: todo pill + queued follow-ups --------------------------------
  //
  // A queued follow-up can be changed or taken out while it waits (docs/CEF_CUTOVER.md 2.2 and 7):
  // "고치기" turns its line into a text field ("저장" / Enter, "취소" / Escape),
  // "빼기" removes it. Only the text changes; what is attached to the message stays. "지금 보내기" sends it at the
  // next opportunity, a handle moves it (drag, or ArrowUp / ArrowDown on the focused handle) when two or more wait,
  // and after a stop the paused line with "이어서" stands above the list (docs/CEF_R9_SESSIONS.md 3).

  const AGENT_STATUS = { running: "실행 중", waiting_approval: "승인 대기 중", completed: "끝남", failed: "실패", stopped: "중단됨" };
  function subagentOpenable(workspace, id) {
    return !!id && arr(workspace && workspace.subagents).some((item) => item && item.id === id);
  }

  function createSubagentPopover(doc, ctrl) {
    const pill = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm todo-pill", attrs: { type: "button", "aria-expanded": "false", "data-role": "subagent-pill" } });
    const groups = [
      { title: "실행 중", role: "subagent-popover-running" },
      { title: "끝남", role: "subagent-popover-completed" },
    ].map(({ title, role }) => {
      const list = h(doc, "ul", { cls: "todo-list" });
      return { list, el: h(doc, "section", { attrs: { "aria-label": title, "data-role": role } }, [h(doc, "strong", { text: title }), list]) };
    });
    const pop = h(doc, "div", { cls: "todo-popover subagent-popover", attrs: { role: "region", "aria-label": "하위 에이전트", "data-role": "subagent-popover" } }, [
      h(doc, "strong", { text: "하위 에이전트" }), ...groups.map((group) => group.el),
    ]);
    const el = h(doc, "div", { cls: "subagent-pills-wrap", attrs: { "data-role": "subagent-pills" } }, [pill, pop]);
    el.hidden = true;
    pop.hidden = true;
    let currentId = "";
    let listKey = "";
    function setOpen(open) {
      pop.hidden = !open;
      pill.setAttribute("aria-expanded", String(open));
    }
    pill.addEventListener("click", () => { setOpen(pop.hidden); });
    el.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || pop.hidden) return;
      event.preventDefault();
      event.stopPropagation?.();
      setOpen(false);
      pill.focus();
    });
    if (typeof doc.addEventListener === "function") doc.addEventListener("click", (event) => {
      if (!pop.hidden && !el.contains(event.target)) setOpen(false);
    });

    function render(session, workspace) {
      const id = str(workspace && workspace.active_id);
      if (id !== currentId) { currentId = id; setOpen(false); }
      const { byTask } = M.normalizeSubagents(session);
      const agents = [...byTask.values()];
      const active = agents.filter((item) => M.subagentIsActive(item.status));
      el.hidden = !agents.length || (!active.length && session.status !== "running" && session.status !== "suspended");
      if (el.hidden) { setOpen(false); return; }
      setText(pill, `하위 에이전트 ${active.length}/${agents.length}개`);
      const lists = [active, agents.filter((item) => !M.subagentIsActive(item.status))];
      const key = JSON.stringify(lists.map((list) => list.map(({ taskId, status, description }) => [taskId, status, description, subagentOpenable(workspace, taskId)])));
      if (key === listKey) return;
      listKey = key;
      const focusedTask = pop.contains(doc.activeElement) ? doc.activeElement.getAttribute("data-task") : null;
      let focusAfter = null;
      groups.forEach(({ list, el: group }, index) => {
        group.hidden = lists[index].length === 0;
        reconcile(list, lists[index].map(({ taskId, status, description }) => {
          const label = description || "하위 에이전트";
          const children = [h(doc, "span", { cls: "ui-row-label", text: label, attrs: { dir: "auto", title: label } }),
            h(doc, "span", { text: AGENT_STATUS[status] })];
          const row = subagentOpenable(workspace, taskId)
            ? h(doc, "button", { cls: "session-agent subagent-popover-row", attrs: { type: "button", "data-role": "subagent-popover-open", "data-task": taskId, "data-status": status }, on: { click: () => { setOpen(false); pill.focus(); ctrl.send({ type: "ai_select_conversation", id: taskId }); } } }, children)
            : h(doc, "div", { cls: "subagent-popover-row", attrs: { "data-status": status } }, children);
          if (taskId === focusedTask && row.tagName === "BUTTON") focusAfter = row;
          return h(doc, "li", {}, [row]);
        }));
      });
      if (focusedTask && !pop.hidden) (focusAfter || pill).focus();
    }
    return { el, render };
  }

  const TODO_ICONS = { pending: "circle", in_progress: "spinner", completed: "check", cancelled: "close" };
  const TODO_LABELS = { pending: "대기", in_progress: "진행 중", completed: "완료", cancelled: "취소됨" };

  function createDock(doc, ctrl, opts = {}) {
    const ring = h(doc, "span", { cls: "todo-ring", attrs: { "aria-hidden": "true", "data-role": "todo-ring" } });
    const label = h(doc, "span", { cls: "todo-label", attrs: { "data-role": "todo-label" } });
    const pill = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm todo-pill", attrs: { type: "button", "aria-expanded": "false", "aria-haspopup": "true", "data-role": "todo-pill" } }, [ring, label]);
    const popList = h(doc, "ul", { cls: "todo-list", attrs: { "data-role": "todo-list" } });
    const pop = h(doc, "div", { cls: "todo-popover", attrs: { role: "region", "aria-label": "할 일", "data-role": "todo-popover" } }, [h(doc, "strong", { text: "할 일" }), popList]);
    pop.hidden = true;
    const wrap = h(doc, "div", { cls: "todo-wrap", attrs: { "data-role": "todo" } }, [pill, pop]);
    const queuedList = h(doc, "ol", { cls: "queued-list", attrs: { "data-role": "queued-list", "aria-label": "대기 중인 메시지" } });
    const queuedError = h(doc, "p", { cls: "composer-note is-error queued-error", attrs: { role: "alert", "data-role": "queued-error" } });
    queuedError.hidden = true;
    // Drawn with the list row of ui.css, right above the composer box and as wide as it (composer.css).
    const resume = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline queued-button", text: "이어서", attrs: { type: "button", "data-role": "queued-resume" }, on: {
      click: () => queueCommand({ type: "ai_session_continue" }, "이어서 보내지 못했습니다."),
    } });
    const paused = h(doc, "div", { cls: "queued-paused", attrs: { role: "status", "data-role": "queued-paused" } }, [h(doc, "span", { cls: "queued-paused-text", text: "중단해서 대기열이 멈췄습니다", attrs: { "data-role": "queued-paused-text" } }), resume]);
    paused.hidden = true;
    const queuedBox = h(doc, "div", { cls: "queued-box", attrs: { "data-role": "queued" } }, [h(doc, "p", { cls: "queued-title", text: "대기 중인 메시지" }), paused, queuedList, queuedError]);
    const subagents = createSubagentPopover(doc, ctrl);
    const pills = h(doc, "div", { cls: "session-pills" }, [wrap, subagents.el]);
    const el = h(doc, "section", { cls: "session-dock", attrs: { "data-role": "session-dock" } }, [pills, queuedBox]);
    el.hidden = true;
    let hovering = false;
    let pinned = false;
    let itemsKey = null;
    const QUEUED_TEXT_LIMIT = 256000; // the limit of a message of a v1 conversation (docs/CEF_R5_CONTEXT.md 6.2)
    const entries = new Map(); // timestamp -> entry; an open editor survives the state pushes
    let queuedNow = [];
    let conversationNow = "";
    let queueBusy = false; // one change at a time: the other buttons wait
    let pausedNow = false; // the session was stopped by the user and the messages wait (queue_paused)
    let dragging = null; // timestamp of the item whose handle is being dragged
    let pendingFocus = null; // { timestamp, key }: the control that held the focus before a command disabled it
    const focus = (node) => { if (node && typeof node.focus === "function") node.focus(); };
    function showQueuedError(text) { setText(queuedError, text || ""); queuedError.hidden = !text; }
    // Sends a queue command for the conversation shown; the core's refusal (a message that was sent meanwhile) is shown as it is.
    async function queueCommand(command, fallback, refocus) {
      if (queueBusy) return { ok: false, error: "" };
      if (refocus) pendingFocus = refocus;
      queueBusy = true;
      paintQueued();
      let reply;
      try { reply = await ctrl.send({ ...command, conversation_id: conversationNow }); }
      catch (error) { reply = { ok: false, error: `${fallback}: ${error && error.message ? error.message : error}` }; }
      queueBusy = false;
      showQueuedError(reply && reply.ok ? "" : str(reply && reply.error) || fallback);
      paintQueued();
      return reply || { ok: false, error: fallback };
    }
    // Where the item goes: before the item with `before` (null = the end). Nothing is sent when it would stay where it is.
    function moveItem(timestamp, before, refocusKey) {
      const at = queuedNow.findIndex((item) => item.timestamp === timestamp);
      const next = at >= 0 && queuedNow[at + 1] ? queuedNow[at + 1].timestamp : null;
      if (at < 0 || before === timestamp || before === next) return Promise.resolve({ ok: true });
      return queueCommand({ type: "ai_session_queue_move", timestamp, before_timestamp: before }, "옮기지 못했습니다.", refocusKey ? { timestamp, key: refocusKey } : null);
    }
    function markDrop(entry, side) {
      if (side) entry.row.setAttribute("data-drop", side); else if (entry.row.getAttribute("data-drop") !== null) entry.row.removeAttribute("data-drop");
    }
    function clearDrops() { for (const other of entries.values()) markDrop(other, ""); }
    function makeEntry(timestamp) {
      /** @type {any} */
      const entry = { timestamp, editing: false, item: null };
      const number = h(doc, "span", { cls: "queued-number", attrs: { "aria-hidden": "true", "data-role": "queued-number" } });
      const text = h(doc, "span", { cls: "ui-row-label queued-text", attrs: { dir: "auto", "data-role": "queued-text" } });
      const meta = h(doc, "span", { cls: "queued-meta", attrs: { "data-role": "queued-attachments" } });
      const input = h(doc, "input", { cls: "queued-input", attrs: { type: "text", maxlength: String(QUEUED_TEXT_LIMIT), "aria-label": "대기 중인 메시지 고치기", "data-role": "queued-edit-text" } });
      const close = () => { entry.editing = false; paintQueued(); focus(edit); };
      async function saveEdit() {
        const next = input.value.trim();
        if (!next) { showQueuedError("메시지를 입력하세요."); return; }
        if (Array.from(next).length > QUEUED_TEXT_LIMIT) { showQueuedError("메시지는 256,000자까지 보낼 수 있습니다."); return; }
        const reply = await queueCommand({ type: "ai_session_queue_update", timestamp, text: next }, "고치지 못했습니다.");
        if (reply.ok) close();
      }
      const edit = h(doc, "button", { cls: "ui-button ui-button--sm queued-button", text: "고치기", attrs: { type: "button", "data-role": "queued-edit" }, on: {
        click: () => { entry.editing = true; input.value = entry.item ? entry.item.text : ""; showQueuedError(""); paintQueued(); focus(input); },
      } });
      const sendNow = h(doc, "button", { cls: "ui-button ui-button--sm queued-button", text: "지금 보내기", attrs: { type: "button", title: "차례를 기다리지 않고 다음 기회에 보냅니다", "data-role": "queued-send-now" }, on: {
        click: () => queueCommand({ type: "ai_session_queue_send_now", timestamp }, "지금 보내지 못했습니다."),
      } });
      const handle = h(doc, "button", { cls: "ui-button ui-button--sm queued-button queued-handle", attrs: { type: "button", draggable: "true", "data-role": "queued-handle" } }, [h(doc, "span", { text: "\u22ee\u22ee", attrs: { "aria-hidden": "true" } })]);
      handle.addEventListener("keydown", (event) => {
        if (event.isComposing || event.keyCode === 229 || handle.disabled) return;
        if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
        if (event.preventDefault) event.preventDefault();
        const at = queuedNow.findIndex((item) => item.timestamp === timestamp);
        if (at < 0) return;
        if (event.key === "ArrowUp") { if (at > 0) moveItem(timestamp, queuedNow[at - 1].timestamp, "handle"); }
        else if (at < queuedNow.length - 1) moveItem(timestamp, queuedNow[at + 2] ? queuedNow[at + 2].timestamp : null, "handle");
      });
      handle.addEventListener("dragstart", (event) => {
        if (queueBusy || entry.editing) { if (event.preventDefault) event.preventDefault(); return; }
        dragging = timestamp;
        const transfer = event.dataTransfer;
        if (transfer) { transfer.effectAllowed = "move"; if (typeof transfer.setData === "function") transfer.setData("text/plain", String(timestamp)); }
      });
      handle.addEventListener("dragend", () => { dragging = null; clearDrops(); });
      // The upper half of a row drops before it, the lower half after it.
      const dropSide = (event) => {
        const box = typeof entry.row.getBoundingClientRect === "function" ? entry.row.getBoundingClientRect() : null;
        return box && typeof event.clientY === "number" && event.clientY > box.top + box.height / 2 ? "after" : "before";
      };
      const dropTarget = (side) => {
        if (side === "before") return timestamp;
        const at = queuedNow.findIndex((item) => item.timestamp === timestamp);
        return at >= 0 && queuedNow[at + 1] ? queuedNow[at + 1].timestamp : null;
      };
      const rowEvents = {
        dragover: (event) => {
          if (dragging === null || queueBusy) return;
          if (event.preventDefault) event.preventDefault();
          if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
          clearDrops();
          if (dragging !== timestamp) markDrop(entry, dropSide(event));
        },
        drop: (event) => {
          if (dragging === null) return;
          if (event.preventDefault) event.preventDefault();
          const moved = dragging;
          dragging = null;
          clearDrops();
          if (moved === timestamp || queueBusy) return;
          moveItem(moved, dropTarget(dropSide(event)), "handle");
        },
      };
      const remove = h(doc, "button", { cls: "ui-button ui-button--sm queued-button", text: "빼기", attrs: { type: "button", "data-role": "queued-remove" }, on: {
        click: () => queueCommand({ type: "ai_session_queue_remove", timestamp }, "빼지 못했습니다."),
      } });
      const save = h(doc, "button", { cls: "ui-button ui-button--sm queued-button", text: "저장", attrs: { type: "button", "data-role": "queued-edit-save" }, on: { click: () => saveEdit() } });
      const cancel = h(doc, "button", { cls: "ui-button ui-button--sm queued-button", text: "취소", attrs: { type: "button", "data-role": "queued-edit-cancel" }, on: { click: () => { showQueuedError(""); close(); } } });
      input.addEventListener("keydown", (event) => {
        if (event.isComposing || event.keyCode === 229) return; // IME in progress
        if (event.key === "Enter") { if (event.preventDefault) event.preventDefault(); saveEdit(); }
        else if (event.key === "Escape") { if (event.preventDefault) event.preventDefault(); showQueuedError(""); close(); }
      });
      const view = h(doc, "span", { cls: "queued-view", attrs: { "data-role": "queued-view" } }, [text, meta, sendNow, edit, remove]);
      const editor = h(doc, "span", { cls: "queued-editor", attrs: { "data-role": "queued-editor" } }, [input, save, cancel]);
      editor.hidden = true;
      entry.row = h(doc, "li", { cls: "ui-row ui-row-static queued-item", attrs: { "data-role": "queued-item", "data-timestamp": String(timestamp) } }, [handle, number, view, editor]);
      for (const [name, fn] of Object.entries(rowEvents)) entry.row.addEventListener(name, fn);
      Object.assign(entry, { number, text, meta, input, edit, remove, sendNow, handle, save, cancel, view, editor });
      return entry;
    }
    // Text first, then "첨부 N개"; with no text the message reads "첨부가 있는 메시지" (docs/CEF_R5_CONTEXT.md 6.3).
    function paintQueued() {
      const live = new Set(queuedNow.map((item) => item.timestamp));
      for (const key of [...entries.keys()]) if (!live.has(key)) entries.delete(key);
      const rows = [];
      queuedNow.forEach((item, index) => {
        let entry = entries.get(item.timestamp);
        if (!entry) { entry = makeEntry(item.timestamp); entries.set(item.timestamp, entry); }
        entry.item = item;
        const empty = item.text.trim() === "";
        const shown = empty ? "첨부가 있는 메시지" : item.text;
        setText(entry.number, `${index + 1}.`);
        setText(entry.text, shown);
        entry.text.setAttribute("title", shown);
        setText(entry.meta, !empty && item.files > 0 ? ` · 첨부 ${item.files}개` : "");
        entry.meta.hidden = empty || item.files === 0;
        entry.edit.setAttribute("aria-label", `대기 중인 메시지 고치기: ${shown}`);
        entry.remove.setAttribute("aria-label", `대기 중인 메시지 빼기: ${shown}`);
        entry.sendNow.setAttribute("aria-label", `대기 중인 메시지 지금 보내기: ${shown}`);
        entry.handle.setAttribute("aria-label", `대기 메시지 순서 바꾸기: ${shown}`);
        entry.handle.hidden = queuedNow.length < 2;
        entry.view.hidden = entry.editing;
        entry.editor.hidden = !entry.editing;
        for (const control of [entry.edit, entry.remove, entry.sendNow, entry.handle, entry.save, entry.cancel]) control.disabled = queueBusy;
        entry.input.disabled = queueBusy;
        rows.push(entry.row);
      });
      reconcile(queuedList, rows);
      paused.hidden = !pausedNow;
      resume.disabled = queueBusy;
      if (queuedNow.length === 0) showQueuedError("");
      // A disabled control loses the focus and a moved row may lose it too: it goes back once the command is done.
      if (pendingFocus && !queueBusy) {
        const target = entries.get(pendingFocus.timestamp);
        const key = pendingFocus.key;
        pendingFocus = null;
        if (target && target[key]) focus(target[key]);
      }
    }
    const paintPop = () => { const open = hovering || pinned; pop.hidden = !open || wrap.hidden; pill.setAttribute("aria-expanded", String(open)); };
    pill.addEventListener("mouseenter", () => { hovering = true; paintPop(); });
    pill.addEventListener("mouseleave", () => { hovering = false; paintPop(); });
    pill.addEventListener("focus", () => { hovering = true; paintPop(); });
    pill.addEventListener("blur", () => { hovering = false; paintPop(); });
    pill.addEventListener("click", () => { pinned = !pinned; paintPop(); });
    pill.addEventListener("keydown", (event) => { if (event.key === "Escape") { pinned = false; hovering = false; paintPop(); } });
    pop.addEventListener("mouseenter", () => { hovering = true; paintPop(); });
    pop.addEventListener("mouseleave", () => { hovering = false; paintPop(); });

    function render(snap) {
      const session = snap && snap.ai ? snap.ai.session : null;
      const pillModel = M.todoPill(session);
      const queued = session ? arr(session.queued).filter((item) => item && typeof item === "object").map((item) => ({ timestamp: item.timestamp, text: str(item.text), files: arr(item.attachments).filter((file) => file && typeof file === "object").length })) : [];
      const workspace = snap && snap.ai && snap.ai.workspace ? snap.ai.workspace : null;
      conversationNow = workspace ? str(workspace.active_id) : "";
      pausedNow = !!session && session.queue_paused === true;
      wrap.hidden = !pillModel;
      if (pillModel) {
        setText(label, `할 일 ${pillModel.done}/${pillModel.total}`);
        const percent = Math.round((pillModel.done / pillModel.total) * 100);
        ring.setAttribute("data-percent", String(percent));
        if (ring.style && typeof ring.style.setProperty === "function") ring.style.setProperty("--pct", `${percent}%`);
        const key = JSON.stringify(pillModel.items);
        if (key !== itemsKey) {
          itemsKey = key;
          reconcile(popList, pillModel.items.map((item) => h(doc, "li", { cls: `todo-item is-${item.status}`, attrs: { "data-role": "todo-item", "data-status": item.status } }, [
            h(doc, "span", { cls: "todo-icon", attrs: { role: "img", "aria-label": TODO_LABELS[item.status] } }, [svgIcon(doc, TODO_ICONS[item.status] || "circle")]),
            h(doc, "span", { cls: "todo-text", text: item.content }),
          ])));
        }
      } else { pinned = false; hovering = false; itemsKey = null; }
      paintPop();
      subagents.render(session, workspace);
      pills.hidden = !pillModel && subagents.el.hidden;
      queuedBox.hidden = queued.length === 0;
      queuedNow = queued;
      paintQueued();
      el.hidden = pills.hidden && queued.length === 0;
    }
    return { el, render, visible: () => !el.hidden };
  }

  const api = { createSessionView, createDock, createArtifactEditor, fileUrl, bindFileDownload, sessionFilePath, FILE_TEXT_PREVIEWS, imagePreviewable, loadImagePreview, stampLabel, isLongText, USER_LINES };
  r.NaruSessionView = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
