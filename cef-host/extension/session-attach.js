// Chips of the v1 agent composer: files, images, PDFs, pasted text, folders, the current tab, other tabs (the "@"
// menu and the "+" menu) and the selected text (docs/CEF_R5_CONTEXT.md 2, 3, 4, 5.1, 6.1). The chips live in this
// screen's memory, per conversation, and never in the shared state; ai_send carries them (9.1).
// The "+" button is made here; its menu is put together by the composer (ai-view.js), which adds the entries of
// `menuItems()` to the permission and project entries (docs/CEF_UI_OVERHAUL.md 6.1).
// Every dynamic string goes through textContent / setAttribute.
// Works as a classic script (global NaruSessionAttach) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const DEFAULT_SETTINGS = { kinds: ["text", "image"], max_file_bytes: 33554432, max_items: 32, paste_chars: 5000 };
  const MAX_MESSAGE_CHARS = 256000;
  const TEXT_EXTS = ["css", "csv", "env", "htm", "html", "js", "json", "jsonl", "jsx", "log", "markdown", "md", "mjs", "py", "sh", "sql", "toml", "ts", "tsx", "tsv", "txt", "xml", "yaml", "yml", "rs", "java", "c", "cpp", "h", "go", "ps1"];
  const CLAUDE_TEXT_EXTS = ["txt", "md", "csv", "tsv", "json", "xml", "yaml", "yml", "log", "html", "css", "js", "ts", "py", "rs", "java", "c", "cpp", "h", "go", "sh", "ps1", "sql"];
  const CLAUDE_FILE_BYTES = 1048576;
  const CLAUDE_ATTACHMENTS = 5;
  const IMAGE_EXTS = ["gif", "jpeg", "jpg", "png", "webp"];
  const IMAGE_MIMES = { "image/png": "png", "image/jpeg": "jpg", "image/webp": "webp", "image/gif": "gif" };
  const VIDEO_EXTS = ["avi", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "ogv", "webm"];
  const OFFICE_EXTS = ["doc", "docx", "docm", "ppt", "pptx", "pptm", "xls", "xlsx", "xlsm"];
  // Only formats listed by the core can be attached as extracted text.
  const DOCUMENT_EXTS = ["docx", "pptx", "xlsx", "hwpx"];
  const OLD_WORD_EXTS = ["doc", "docm"];
  const OLD_SHEET_EXTS = ["xls", "xlsm"];
  const PASTED_NAME = "붙여넣은-글.txt";
  const PREVIEW_CHARS = 80;
  const SELECTION_TIP_CHARS = 300;
  const RETRY_MS = 300;
  // Response annotations (docs/CEF_R5_CONTEXT.md 5.2): the cut of the quoted text and of the comment, the most one message
  // carries, the characters of the chip name and of its tip, and the wait between a selection change and the button.
  const ANNOTATION_CHARS = 4000;
  const ANNOTATION_MAX = 10;
  const ANNOTATION_LABEL_CHARS = 40;
  const ANNOTATION_TIP_CHARS = 300;
  const ANNOTATION_QUOTE_CHARS = 200;
  const ANNOTATION_DEBOUNCE_MS = 120;
  const ANSWER_ROLE = "session-answer-text";
  const MENU_MAX = 50;
  const CURRENT_TIP = "보내면 이 탭의 제목과 주소가 AI에게 전달됩니다. 페이지 내용은 AI가 필요할 때 직접 읽습니다.";
  const FOLDER_TIP = "이 대화에서 AI가 이 폴더의 파일을 읽을 수 있게 됩니다.";
  const ORDER = { "current-tab": 0, tab: 1, selection: 2, pinned: 2, region: 2, annotation: 3, folder: 4, file: 5 };

  const TRANSLATION_LANGUAGES = new Map([["ko", "한국어"], ["en", "영어"], ["ja", "일본어"], ["zh-Hans", "중국어 간체"], ["fr", "프랑스어"], ["es", "스페인어"], ["de", "독일어"]]);

  const MSG = {
    office: "Office 문서는 아직 읽을 수 없어 첨부할 수 없습니다.",
    oldSlides: "PowerPoint 파일은 .pptx 형식으로 저장한 뒤 첨부해 주세요.",
    slideTip: "슬라이드 본문을 발표 순서대로 텍스트로 첨부합니다. 숨긴 슬라이드, 발표자 노트와 이미지는 제외됩니다.",
    oldSheets: "Excel 파일은 .xlsx 형식으로 저장한 뒤 첨부해 주세요.",
    sheetTip: "보이는 시트의 저장된 셀 값을 셀 위치와 함께 텍스트로 첨부합니다. 지원하는 날짜·시간 서식은 날짜와 시각으로 표시합니다. 그 밖의 숫자와 수식은 파일에 저장된 값을 사용합니다. 숨긴 시트·행·열, 메모, 이미지와 매크로는 제외됩니다.",
    oldWord: "Word 문서는 .docx 형식만 글로 추출해 첨부할 수 있습니다.",
    docxTip: "Word 문서에서 본문 글만 추출해 일반 텍스트로 첨부합니다. 원본 파일, 서식, 그림, 메모, 매크로는 보내지 않습니다.",
    docxWorking: "글을 추출하는 중…",
    docxSub: (n) => `추출한 글 · ${String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",")}자`,
    video: "동영상은 아직 첨부할 수 없습니다.",
    pdf: "PDF는 아직 첨부할 수 없습니다.",
    empty: "비어 있는 파일입니다.",
    // A dropped folder gives the page no path (docs/CEF_R5_CONTEXT.md 2.2): the folder window of the menu does.
    folder: "폴더는 '추가' 메뉴의 '폴더 첨부'로 붙여 주세요.",
    folderFailed: "폴더 고르기 창을 열지 못했습니다.",
    pasteFailed: "붙여 넣은 글을 첨부하지 못했습니다. 입력란에 그대로 넣습니다.",
    uploading: "파일을 올리는 중입니다. 끝난 뒤에 보내 주세요.",
    uploadFailed: "파일을 올리지 못했습니다.",
    claudeFile: "Claude에는 선택한 글·코드 파일만 첨부할 수 있습니다.",
    annotationMax: `답변 인용은 한 메시지에 ${ANNOTATION_MAX}개까지 붙일 수 있습니다.`,
    annotationCut: "고른 글이 길어 앞 4,000자만 담깁니다.",
    noTabs: "멘션할 수 있는 탭이 없습니다.",
    tabsFailed: "탭 목록을 불러오지 못했습니다.",
    tooLong: "메시지는 256,000자까지 보낼 수 있습니다.",
    translateAsk: (language) => `첨부한 원문을 ${language}로 번역해 주세요.`,
    translateLabel: "번역 요청 작성",
    skillsLoading: "스킬 목록을 불러오는 중입니다.",
    skillsFailed: "스킬 목록을 불러오지 못했습니다.",
    skillsNone: "사용할 수 있는 스킬이 없습니다.",
    skillsNoMatch: "맞는 스킬이 없습니다.",
  };
  const documentTypes = {
    docx: { label: "Word(.docx)", tip: MSG.docxTip },
    pptx: { label: "PowerPoint(.pptx)", tip: MSG.slideTip },
    xlsx: { label: "Excel(.xlsx)", tip: MSG.sheetTip },
    hwpx: { label: "한글(.hwpx)", tip: "한글 문서의 본문과 표를 문서 순서대로 추출해 텍스트로 첨부합니다." },
  };
  const unsupported = (kinds) => {
    const documents = DOCUMENT_EXTS.filter(ext => kinds.includes(ext));
    if (documents.length === 0) return kinds.includes("pdf") ? "이미지, PDF, 글·코드 파일만 첨부할 수 있습니다." : "이미지와 글·코드 파일만 첨부할 수 있습니다.";
    const labels = ["이미지", ...(kinds.includes("pdf") ? ["PDF"] : []), ...documents.map(ext => documentTypes[ext].label), "글·코드 파일"];
    return labels.join(", ") + "을 첨부할 수 있습니다.";
  };
  const tooBig = (bytes) => `파일은 ${Math.floor(bytes / 1048576)}MB까지 첨부할 수 있습니다.`;
  const tooMany = (max) => `첨부는 한 메시지에 ${max}개까지 붙일 수 있습니다.`;

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const arr = (value) => (Array.isArray(value) ? value : []);
  const isObj = (value) => !!value && typeof value === "object" && !Array.isArray(value);
  const posInt = (value, fallback) => (Number.isInteger(value) && value > 0 ? value : fallback);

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
  function reconcile(parent, nodes) {
    nodes.forEach((node, index) => { if (parent.children[index] !== node) parent.insertBefore(node, parent.children[index] || null); });
    while (parent.children.length > nodes.length) parent.removeChild(parent.children[parent.children.length - 1]);
  }
  function inside(parent, node) {
    if (typeof parent.contains === "function") return parent.contains(node);
    for (let cur = node; cur; cur = cur.parent) if (cur === parent) return true;
    return false;
  }
  const stop = (event) => { if (event && typeof event.preventDefault === "function") event.preventDefault(); };
  const nodeRequire = typeof require === "function" ? require : null;
  const tools = () => r.NaruComposerTools || (nodeRequire ? nodeRequire("./composer-tools.js") : null);

  // ---- pure helpers ---------------------------------------------------------------------------------------

  // `ai.agent_settings.attach` in a checked shape (the defaults of the contract when the core sends nothing).
  function normalizeSettings(raw) {
    const value = isObj(raw) ? raw : {};
    const kinds = arr(value.kinds).filter((kind) => ["text", "image", "pdf", ...DOCUMENT_EXTS].includes(kind));
    return {
      kinds: kinds.length ? kinds : DEFAULT_SETTINGS.kinds.slice(),
      max_file_bytes: posInt(value.max_file_bytes, DEFAULT_SETTINGS.max_file_bytes),
      max_items: posInt(value.max_items, DEFAULT_SETTINGS.max_items),
      paste_chars: posInt(value.paste_chars, DEFAULT_SETTINGS.paste_chars),
    };
  }

  // As the core reads it (src/file_attach.rs `extension`): a name needs something before the dot, so ".env" has no extension.
  const fileExt = (name) => { const i = name.lastIndexOf("."); return i > 0 ? name.slice(i + 1).toLowerCase() : ""; };

  // Name sent to the host: an image without an image extension (a pasted one) gets one from its MIME type.
  function uploadName(file) {
    const mime = str(file && file.type).toLowerCase();
    const name = str(file && file.name).trim();
    const isImageMime = Object.prototype.hasOwnProperty.call(IMAGE_MIMES, mime);
    if (isImageMime && !IMAGE_EXTS.includes(fileExt(name))) return `${name || "image"}.${IMAGE_MIMES[mime]}`;
    return name;
  }

  // {name, kind: "text"|"image"|"pdf"|null, reason} from the file name and MIME type. `reason` is "" for a kind the core takes.
  // For a supported Office document the core extracts text and preserves the source format in its chip.
  function classifyFile(file, settings) {
    const s = settings || DEFAULT_SETTINGS;
    const name = uploadName(file);
    const ext = fileExt(name);
    if (IMAGE_EXTS.includes(ext)) return { name, kind: "image", reason: "" };
    if (TEXT_EXTS.includes(ext)) return { name, kind: "text", reason: "" };
    if (ext === "pdf") return s.kinds.includes("pdf") ? { name, kind: "pdf", reason: "" } : { name, kind: null, reason: MSG.pdf };
    if (DOCUMENT_EXTS.includes(ext) && s.kinds.includes(ext)) return { name, kind: "text", documentKind: ext, reason: "" };
    if (ext === "hwp" && s.kinds.includes("hwpx")) return { name, kind: null, reason: "한글에서 .hwpx 형식으로 저장한 뒤 첨부해 주세요." };
    if (OLD_WORD_EXTS.includes(ext) && s.kinds.includes("docx")) return { name, kind: null, reason: MSG.oldWord };
    if (OLD_SHEET_EXTS.includes(ext) && s.kinds.includes("xlsx")) return { name, kind: null, reason: MSG.oldSheets };
    if (s.kinds.includes("pptx")) {
      if (["ppt", "pptm"].includes(ext)) return { name, kind: null, reason: MSG.oldSlides };
      if (OFFICE_EXTS.includes(ext)) return { name, kind: null, reason: "이 Office 파일 형식은 첨부를 지원하지 않습니다." };
    }
    if (OFFICE_EXTS.includes(ext)) return { name, kind: null, reason: MSG.office };
    if (VIDEO_EXTS.includes(ext)) return { name, kind: null, reason: MSG.video };
    return { name, kind: null, reason: unsupported(s.kinds) };
  }

  // The pre-check before an upload: {name, kind, reason}; `reason` is a Korean refusal or "". `count` = attachments already in the message.
  function checkFile(file, settings, count) {
    const s = settings || DEFAULT_SETTINGS;
    const verdict = classifyFile(file, s);
    const size = Number.isFinite(file && file.size) ? file.size : 0;
    let reason = verdict.reason;
    if (!reason && size <= 0) reason = MSG.empty;
    else if (!reason && size > s.max_file_bytes) reason = tooBig(s.max_file_bytes);
    else if (!reason && count >= s.max_items) reason = tooMany(s.max_items);
    return { ...verdict, reason };
  }

  const fmtSize = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)}MB` : `${Math.max(1, Math.round(n / 1024))}KB`);
  const fmtCount = (n) => String(n).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  const isWebUrl = (url) => /^https?:\/\//i.test(str(url));
  const urlHost = (url) => { const found = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]*)/i.exec(str(url)); return found ? found[1].replace(/^.*@/, "") : ""; };
  const stripHash = (url) => { const at = str(url).indexOf("#"); return at >= 0 ? url.slice(0, at) : str(url); };
  const sameUrl = (a, b) => stripHash(a) === stripHash(b);
  const firstChars = (text, count) => { const list = Array.from(str(text)); return list.length > count ? `${list.slice(0, count).join("")}…` : list.join(""); };

  // The name of the chip of a response annotation: the first characters of the quoted text on one line.
  const annotationLabel = (text) => `답변 인용 · ${firstChars(str(text).replace(/\s+/g, " ").trim(), ANNOTATION_LABEL_CHARS)}`;
  const cutChars = (text, max) => { const list = Array.from(str(text)); return list.length > max ? { text: list.slice(0, max).join(""), cut: true } : { text: list.join(""), cut: false }; };
  // The element of an answer ([data-role="session-answer-text"]) a node lies in, or null. Walks parentNode, which text nodes have too.
  function answerOf(node) {
    for (let cur = node; cur; cur = cur.parentNode || cur.parent) {
      if (typeof cur.getAttribute === "function" && cur.getAttribute("data-role") === ANSWER_ROLE) return cur;
    }
    return null;
  }

  // ---- skill mention helpers ----
  const SKILL_RANK = { user: 3, builtin: 2, project: 1 };
  const skillKeyOf = (name) => str(name).trim().toLowerCase();
  // Absolute Windows path of a SKILL.md with "\" separators, or null (relative, not a .md file, or with a control character).
  function skillPath(path) {
    const raw = str(path).trim();
    if (/[\u0000-\u001f\u007f\u2028\u2029]/.test(raw)) return null;
    const win = raw.replace(/\//g, "\\");
    return /^(?:[A-Za-z]:\\|\\\\[^\\]+\\[^\\]+)/.test(win) && /\.md$/i.test(win) ? win : null;
  }
  // `[$name](<path>)`: the label loses line breaks and escapes what would end it, the destination is in angle brackets with
  // "<" and ">" written as %3C / %3E. Null when the skill has no usable path.
  function skillLink(skill) {
    const dest = skillPath(skill && skill.path);
    const label = str(skill && skill.name).replace(/[\u0000-\u001f\u007f\u2028\u2029\s]+/g, " ").trim().replace(/[\\[\]<>`]/g, "\\$&");
    if (!dest || !label) return null;
    return `[$${label}](<${dest.replace(/</g, "%3C").replace(/>/g, "%3E")}>)`;
  }
  // Skills of the replies of ai_skills_list (the account's and the registered project's) that can be mentioned: the same
  // name keeps the one of the highest source (user > built-in > project, first listed on a tie), and then only those that are
  // switched on, not internal, not for one site and with a usable path stay (as the prompt list of the runtime).
  function skillChoices(accountSkills, projectSkills) {
    const best = new Map();
    const take = (raw, forced) => {
      if (!isObj(raw)) return;
      const name = str(raw.name).trim();
      const source = forced || (raw.source === "builtin" ? "builtin" : raw.source === "project" ? "project" : "user");
      if (!name || (forced === undefined && source === "project")) return;
      const skill = { name, description: str(raw.description).replace(/\s+/g, " ").trim(), path: str(raw.path), source, enabled: raw.enabled !== false, hidden: raw.internal === true || raw.site_specific === true };
      const key = skillKeyOf(name);
      const held = best.get(key);
      if (!held || SKILL_RANK[source] > SKILL_RANK[held.source]) best.set(key, skill);
    };
    for (const raw of arr(accountSkills)) take(raw, undefined);
    for (const raw of arr(projectSkills)) if (isObj(raw) && raw.source === "project") take(raw, "project");
    return [...best.values()].filter((skill) => skill.enabled && !skill.hidden && skillLink(skill)).sort((a, b) => skillKeyOf(a.name).localeCompare(skillKeyOf(b.name)) || a.path.localeCompare(b.path));
  }

  // ---- the composer part ----------------------------------------------------------------------------------

  // opts: { win, chrome, input (textarea), isActive(ai), textOnly(ai), waiting() -> kind|null, locked() -> bool, onChange(), urlApi, FileCtor }.
  // ctrl needs send(), upload(file, name, extra) and optionally query() (a command that raises no error banner).
  function createAttachments(doc, ctrl, opts = {}) {
    const win = opts.win || root;
    const input = opts.input;
    const chromeApi = opts.chrome || null;
    const urlApi = opts.urlApi || r.URL;
    const FileCtor = opts.FileCtor || r.File;
    const activeFn = opts.isActive || (() => true);
    const waitingFn = opts.waiting || (() => null);
    const lockedFn = opts.locked || (() => false);
    const query = (command) => (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command));

    let settings = normalizeSettings(null);
    let active = false;
    let textOnly = false;
    let claudeTabs = false;
    let waiting = null;
    let convKey = "";
    let seq = 0;
    const states = new Map(); // conversation key -> { files: [], tabs: [], folders: [] }
    const suppressed = new Map(); // conversation key -> Set of target ids whose automatic chip was removed
    let current = null; // { target_id, title, url } of the active browser tab, or null
    let selection = null; // { text, source_kind, chars, truncated }
    let dismissedSelection = null;
    let selectionRead = 0;
    let pendingRegion = null;
    let notes = [];

    const stateOf = (key) => { let st = states.get(key); if (!st) { st = { files: [], tabs: [], folders: [], annotations: [], translation: null, region: null }; states.set(key, st); } return st; };
    const suppressedOf = (key) => { let set = suppressed.get(key); if (!set) { set = new Set(); suppressed.set(key, set); } return set; };
    const here = () => stateOf(convKey);
    const visibleCurrent = () => (current && !suppressedOf(convKey).has(current.target_id) ? current : null);
    // Keep staged attachments with their draft when changing providers, but only use supported types.
    const attachable = () => {
      const { tabs, region, folders, files } = here();
      return textOnly
        ? { tabs: claudeTabs ? tabs.filter((tab) => tab.claudeSelected) : [], region: null, folders: [], files: files.filter((file) => file.claudeSelected) }
        : { tabs: tabs.filter((tab) => !tab.claudeSelected), region, folders, files };
    };
    // A picked Claude tab replaces its ambient chip until the explicit attachment is removed.
    const ambientTab = (tabs) => {
      const cur = visibleCurrent();
      return textOnly && tabs.some((tab) => tab.target_id === cur?.target_id) ? null : cur;
    };
    const contentFiles = () => attachable().files.filter((file) => file.status !== "failed");
    const count = () => {
      const { tabs, region, folders } = attachable();
      if (textOnly) return tabs.length + Number(!!(selection || here().translation)) + here().annotations.length + contentFiles().length;
      return Number(!!visibleCurrent()) + tabs.length + Number(!!selection) + Number(!!region) +
        folders.length + here().annotations.length + Number(!!here().translation) + contentFiles().length;
    };

    // ---- DOM ----
    const T = tools();
    const icon = (name, size) => (T ? T.icon(doc, name, size) : h(doc, "span", { cls: "ui-icon" }));
    const noteEl = h(doc, "p", { cls: "attach-note", attrs: { role: "alert", "data-role": "attach-note" } });
    noteEl.hidden = true;
    const regionStatus = h(doc, "p", { cls: "attach-region-status", text: "페이지에서 영역을 드래그하세요. 취소하려면 Esc를 누르세요.", attrs: { role: "status", "data-role": "attach-region-status" } });
    regionStatus.hidden = true;
    const list = h(doc, "ul", { cls: "ui-composer-chips composer-chips", attrs: { "aria-label": "첨부", "data-role": "attach-chips" } });
    const chipsEl = h(doc, "div", { cls: "attach-area", attrs: { "data-role": "attach-area" } }, [noteEl, regionStatus, list]);
    chipsEl.hidden = true;

    // The round "+" at the head of the tool row. Its menu (permission, project, files, folder, tabs) belongs to the composer.
    const addButton = h(doc, "button", { cls: "ui-button ui-button--icon is-soft ui-button--sm", attrs: { type: "button", "aria-label": "추가", title: "추가", "data-role": "attach-add" } }, [icon("plus", 16)]);
    const fileInput = h(doc, "input", { attrs: { type: "file", multiple: "", "aria-label": "첨부할 파일", "data-role": "attach-file-input", tabindex: "-1" } });
    fileInput.hidden = true;
    const addEl = h(doc, "div", { cls: "attach-add composer-tool", attrs: { "data-role": "attach-add-control" } }, [addButton, fileInput]);
    addEl.hidden = true;

    const tabList = h(doc, "ul", { cls: "attach-tab-list", attrs: { role: "listbox", "aria-label": "열린 탭", "data-role": "tab-menu-list" } });
    const tabMenu = h(doc, "div", { cls: "attach-tab-menu", attrs: { "data-role": "tab-menu" } }, [tabList]);
    tabMenu.hidden = true;

    // Skill mention picker ("+" -> "스킬 언급"): search field and list, laid out like the tab list (same CSS rows).
    const skillSearch = h(doc, "input", { cls: "attach-skill-search", attrs: { type: "search", placeholder: "스킬 검색", "aria-label": "스킬 검색", autocomplete: "off", spellcheck: "false", role: "combobox", "aria-expanded": "true", "aria-controls": "attach-skill-list", "data-role": "mention-search" } });
    const skillList = h(doc, "ul", { cls: "attach-tab-list", attrs: { id: "attach-skill-list", role: "listbox", "aria-label": "스킬", "data-role": "mention-list" } });
    const skillCancel = h(doc, "button", { cls: "ui-button ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "mention-cancel" } });
    const skillMenuEl = h(doc, "div", { cls: "attach-skill-menu", attrs: { role: "dialog", "aria-label": "스킬 언급", "data-role": "mention-menu" } }, [skillSearch, skillList, skillCancel]);
    skillMenuEl.hidden = true;
    tabMenu.appendChild(skillMenuEl); // one panel above the input serves both lists; the tab list is put away while the skills show

    // ---- notes ----
    function setNotes(list_) {
      notes = list_.filter(Boolean);
      const text = notes.join("\n"); // one refusal on a line (session-attach.css)
      setText(noteEl, text);
      noteEl.hidden = text === "";
    }

    // ---- paint ----
    let chipKey = null;
    function descriptors() {
      const out = [];
      const { tabs, region, folders, files } = attachable();
      const cur = ambientTab(tabs);
      if (cur) {
        const label = cur.title || urlHost(cur.url) || "제목 없음";
        const tip = textOnly ? "보내면 이 탭의 제목과 주소가 Claude에게 전달됩니다." : CURRENT_TIP;
        out.push({ key: `cur:${cur.target_id}`, kind: "current-tab", icon: "tab", label, sub: urlHost(cur.url), tip, removeLabel: `${label} 문맥에서 빼기`, remove: () => { suppressedOf(convKey).add(cur.target_id); afterChange(); } });
      }
      for (const tab of tabs) {
        const label = tab.title || urlHost(tab.url) || "제목 없음";
        const tip = textOnly ? `${tab.url}\nClaude가 이 탭의 내용을 읽으려면 읽을 때마다 승인이 필요합니다.` : tab.url;
        const draft = here();
        out.push({ key: `tab:${convKey}:${tab.target_id}`, kind: "tab", icon: "tab", label, sub: urlHost(tab.url), tip, removeLabel: `${label} 첨부 빼기`, remove: () => { draft.tabs = draft.tabs.filter((item) => item !== tab); afterChange(); } });
      }
      if (selection) {
        const label = `선택한 글 · ${fmtCount(selection.chars)}자`;
        out.push({ key: `sel:${selection.text.length}:${selection.source_kind}`, kind: "selection", icon: "text", label, badge: selection.truncated ? "잘림" : "", tip: Array.from(selection.text).slice(0, SELECTION_TIP_CHARS).join(""), removeLabel: "선택한 글 빼기", remove: () => { dismissedSelection = selection.text; selection = null; afterChange(); }, action: { label: MSG.translateLabel, run: translateSelection } });
      }
      const pin = here().translation;
      if (pin) {
        out.push({ key: `translation:${convKey}`, kind: "pinned", icon: "text", label: `번역할 글 · ${fmtCount(pin.chars)}자`, badge: pin.truncated ? "잘림" : "", tip: Array.from(pin.text).slice(0, SELECTION_TIP_CHARS).join(""), removeLabel: "번역할 글 빼기", remove: () => { here().translation = null; afterChange(); } });
      }
      if (region) {
        const tip = [region.tab.title, region.tab.url, region.attachment.element_summary || region.attachment.text].filter(Boolean).join("\n");
        out.push({ key: `region:${region.id}`, kind: "region", icon: "image", label: "선택한 영역", sub: urlHost(region.tab.url), badge: region.attachment.truncated ? "잘림" : "", tip, removeLabel: "선택한 영역 빼기", remove: () => { here().region = null; afterChange(); } });
      }
      for (const note of here().annotations) {
        const tip = [Array.from(note.text).slice(0, ANNOTATION_TIP_CHARS).join(""), note.comment ? `코멘트: ${Array.from(note.comment).slice(0, ANNOTATION_TIP_CHARS).join("")}` : ""].filter(Boolean).join("\n\n");
        out.push({ key: `ann:${note.id}`, kind: "annotation", icon: "text", label: annotationLabel(note.text), badge: note.truncated ? "잘림" : "", tip, removeLabel: "답변 인용 빼기", remove: () => { const st = here(); st.annotations = st.annotations.filter((item) => item !== note); afterChange(); } });
      }
      for (const folder of folders) {
        const label = folder.name || folder.path;
        out.push({ key: `dir:${folder.id}`, kind: "folder", icon: "folder", label, tip: `${folder.path}\n${FOLDER_TIP}`, removeLabel: `${label} 첨부 빼기`, remove: () => { const st = here(); st.folders = st.folders.filter((item) => item !== folder); afterChange(); } });
      }
      for (const file of files) {
        const pasted = file.pasted;
        // The chip shows the source name and what was extracted for the conversation.
        const documentTip = documentTypes[file.documentKind]?.tip;
        const extracted = file.documentKind ? (file.extracted || { sourceName: file.sourceName, characterCount: 0, preview: "" }) : null;
        const label = pasted ? `붙여 넣은 글 · ${fmtCount(pasted.characterCount)}자` : extracted ? extracted.sourceName : file.name;
        let sub = "";
        let tip = file.name;
        if (file.status === "uploading") sub = extracted ? MSG.docxWorking : "올리는 중…";
        else if (file.status === "failed") { sub = file.error; tip = `${label}: ${file.error}`; }
        else if (extracted) { sub = MSG.docxSub(extracted.characterCount); tip = extracted.preview ? `${documentTip}\n\n${extracted.preview}` : documentTip; }
        else if (file.width > 0 && file.height > 0) sub = `${file.width}×${file.height}`;
        else if (file.size > 0 && !pasted) sub = fmtSize(file.size);
        if (pasted) tip = pasted.preview;
        if (extracted && file.status === "uploading") tip = documentTip;
        out.push({ key: file.key, kind: "file", fileKind: pasted ? "pasted" : file.documentKind || file.kind, status: file.status, icon: pasted || extracted ? "text" : file.kind === "image" ? "image" : file.kind === "pdf" ? "pdf" : "file", label, sub, tip, preview: file.kind === "image" && file.status !== "failed" ? file.preview : "", removeLabel: `${label} 첨부 빼기`, remove: () => removeFile(file) });
      }
      return out;
    }

    // A chip of ui.css: a small picture or an icon, the name, a quiet second text, and the button that takes it out.
    function chipEl(d) {
      const kids = [];
      if (d.preview) kids.push(h(doc, "img", { cls: "ui-chip-thumb", attrs: { src: d.preview, alt: "", "data-role": "attach-thumb" } }));
      else kids.push(icon(d.icon, 16));
      kids.push(h(doc, "span", { cls: "ui-chip-name", text: d.label, attrs: { dir: "auto", "data-role": "attach-label" } }));
      if (d.sub) kids.push(h(doc, "span", { cls: "ui-chip-sub", text: d.sub, attrs: { dir: "auto", "data-role": "attach-sub" } }));
      if (d.badge) kids.push(h(doc, "span", { cls: "ui-badge", text: d.badge, attrs: { "data-role": "attach-badge" } }));
      if (d.action) {
        const act = h(doc, "button", { cls: "ui-button ui-button--sm attach-chip-action", text: d.action.label, attrs: { type: "button", "data-role": "attach-translate" } });
        const draftState = here();
        const language = h(doc, "select", { attrs: { "aria-label": "번역할 언어", "data-role": "attach-translate-language" } },
          Array.from(TRANSLATION_LANGUAGES, ([code, label]) => h(doc, "option", { text: label, attrs: { value: code } })));
        language.value = draftState.translationLanguage || "ko";
        language.addEventListener("change", () => { if (TRANSLATION_LANGUAGES.has(language.value)) draftState.translationLanguage = language.value; });
        act.addEventListener("click", () => { if (draftState === here()) d.action.run(language.value); });
        kids.push(language, act);
      }
      const remove = h(doc, "button", { cls: "ui-chip-close", attrs: { type: "button", "aria-label": d.removeLabel, "data-role": "attach-remove" } }, [icon("close", 12)]);
      remove.addEventListener("click", () => { d.remove(); if (input && typeof input.focus === "function") input.focus(); });
      kids.push(remove);
      const attrs = { "data-role": "attach-chip", "data-kind": d.fileKind || d.kind, "data-status": d.status || "ready" };
      if (d.tip) attrs.title = d.tip;
      return h(doc, "li", { cls: "ui-chip composer-chip" + (d.preview ? " ui-chip--image" : "") + (d.status === "failed" ? " is-failed" : "") + (d.status === "uploading" ? " is-uploading" : ""), attrs }, kids);
    }

    function paint() {
      // While a card waits the chips make way for it; the "+" stays in its place and cannot be pressed
      // (the tool row does not move, docs/CEF_UI_OVERHAUL.md 6.5).
      const hidden = !active || !!waiting;
      addEl.hidden = !active;
      const locked = lockedFn();
      addButton.disabled = locked || !!waiting;
      const descs = hidden ? [] : descriptors().sort((a, b) => ORDER[a.kind] - ORDER[b.kind]);
      const key = JSON.stringify(descs.map((d) => [d.key, d.kind, d.status, d.label, d.sub, d.badge, d.preview, d.tip]));
      if (key !== chipKey) {
        chipKey = key;
        reconcile(list, descs.map(chipEl));
      }
      regionStatus.hidden = hidden || !pendingRegion;
      chipsEl.hidden = hidden || (descs.length === 0 && notes.length === 0 && !pendingRegion);
      list.hidden = descs.length === 0;
      if (hidden || locked) closeSkillMenu();
      if (hidden) { closeTabMenu(); noteEl.hidden = true; } else noteEl.hidden = notes.length === 0;
    }
    function afterChange() { paint(); if (opts.onChange) opts.onChange(); }

    // ---- files ----
    function revoke(file) {
      if (!file.preview) return;
      try { if (urlApi && typeof urlApi.revokeObjectURL === "function") urlApi.revokeObjectURL(file.preview); } catch { /* already gone */ }
      file.preview = "";
    }
    function discard(ids) {
      if (!ids.length) return;
      Promise.resolve(query({ type: "ai_attachment_discard", ids })).catch(() => {});
    }
    function removeFile(file) {
      file.removed = true;
      const st = here();
      st.files = st.files.filter((item) => item !== file);
      for (const other of states.values()) other.files = other.files.filter((item) => item !== file);
      if (file.status === "ready" && file.id) discard([file.id]);
      revoke(file);
      afterChange();
    }

    let uploads = Promise.resolve();
    function startUpload(file, blob, extra) {
      const run = async () => {
        if (file.removed) return;
        let reply;
        try { reply = await ctrl.upload(blob, file.name, extra); } catch (error) { reply = { ok: false, error: String((error && error.message) || error) }; }
        const attachment = reply && reply.ok && isObj(reply.attachment) && str(reply.attachment.id) ? reply.attachment : null;
        if (file.removed) { if (attachment) discard([attachment.id]); return; }
        if (attachment) {
          file.status = "ready";
          file.id = attachment.id;
          file.name = str(attachment.name) || file.name;
          if (Number.isFinite(attachment.size)) file.size = attachment.size;
          if (["text", "image", "pdf"].includes(attachment.kind)) file.kind = attachment.kind;
          if (Number.isFinite(attachment.width)) file.width = attachment.width;
          if (Number.isFinite(attachment.height)) file.height = attachment.height;
          if (isObj(attachment.pasted_text)) file.pasted = { characterCount: Number(attachment.pasted_text.character_count) || file.pasted.characterCount, preview: str(attachment.pasted_text.preview) || file.pasted.preview };
          // The core staged the text it extracted from the Word document (`<name>.docx.txt`), not the document.
          if (file.documentKind && isObj(attachment.extracted_text)) {
            const ex = attachment.extracted_text;
            file.extracted = { sourceName: str(ex.source_name) || file.sourceName, characterCount: Number.isFinite(ex.character_count) ? ex.character_count : 0, preview: str(ex.preview) };
          }
        } else {
          file.error = str(reply && reply.error) || MSG.uploadFailed;
          if (file.pasted) {
            // A pasted text that cannot become a file goes into the input as typed (docs/CEF_R5_CONTEXT.md 2.2).
            const st = here();
            st.files = st.files.filter((item) => item !== file);
            for (const other of states.values()) other.files = other.files.filter((item) => item !== file);
            file.status = "failed";
            setNotes([MSG.pasteFailed]);
            insertText(file.text, file.caret);
            paint();
            if (opts.onChange) opts.onChange();
            return;
          }
          file.status = "failed";
        }
        afterChange();
      };
      uploads = uploads.then(run, run);
      return uploads;
    }

    function newFile(blob, verdict, extra = {}) {
      let preview = "";
      if (verdict.kind === "image" && urlApi && typeof urlApi.createObjectURL === "function") {
        try { const url = urlApi.createObjectURL(blob); if (typeof url === "string") preview = url; } catch { /* no preview */ }
      }
      seq += 1;
      return { key: `file:${seq}`, kind: verdict.kind, name: verdict.name, size: Number.isFinite(blob.size) ? blob.size : 0, status: "uploading", id: null, error: "", preview, width: 0, height: 0, pasted: null, removed: false, ...extra };
    }

    // Attaches the given files; the ones that cannot be taken are named in a note, the others go on (docs/CEF_R5_CONTEXT.md 2.1).
    function addFiles(files, extra = {}) {
      const problems = [];
      if (extra.folders) problems.push(textOnly ? MSG.claudeFile : MSG.folder);
      let accepted = false;
      for (const blob of arr(files).filter(Boolean)) {
        if (textOnly) {
          const name = str(blob.name).trim();
          const isText = CLAUDE_TEXT_EXTS.includes(fileExt(name)) && !/^image\//i.test(str(blob.type));
          const reason = !isText ? MSG.claudeFile : blob.size > CLAUDE_FILE_BYTES ? tooBig(CLAUDE_FILE_BYTES) :
            count() >= CLAUDE_ATTACHMENTS ? tooMany(CLAUDE_ATTACHMENTS) : "";
          if (reason) { problems.push(`${name || "파일"}: ${reason}`); continue; }
        }
        const verdict = checkFile(blob, settings, count());
        if (verdict.reason) { problems.push(`${verdict.name || "파일"}: ${verdict.reason}`); continue; }
        const file = newFile(blob, verdict, verdict.documentKind ? { documentKind: verdict.documentKind, sourceName: verdict.name, extracted: null } : { claudeSelected: textOnly });
        here().files.push(file);
        accepted = true;
        startUpload(file, blob, extra && extra.uploadOrigin ? { uploadOrigin: extra.uploadOrigin } : undefined);
      }
      setNotes(problems);
      if (accepted || problems.length) afterChange();
    }

    // Text of 5,000 characters or more becomes a file (the paste handler, or the "붙여넣은-글.txt" test hook).
    function attachPastedText(text, caret) {
      if (textOnly) return false;
      const verdict = { name: PASTED_NAME, kind: "text", reason: "" };
      let blob = null;
      try { blob = new FileCtor([text], PASTED_NAME, { type: "text/plain" }); } catch { blob = null; }
      const refusal = blob ? checkFile(blob, settings, count()).reason : "x";
      if (!blob || refusal) {
        setNotes([refusal && refusal !== "x" ? `${MSG.pasteFailed} (${refusal})` : MSG.pasteFailed]);
        insertText(text, caret);
        afterChange();
        return false;
      }
      const file = newFile(blob, verdict, { pasted: { characterCount: text.length, preview: firstChars(text, PREVIEW_CHARS) }, text, caret });
      here().files.push(file);
      setNotes([]);
      startUpload(file, blob, { pasted: true });
      afterChange();
      return true;
    }

    function insertText(text, caret) {
      if (!input) return;
      const value = str(input.value);
      const start = Math.min(caret && Number.isFinite(caret.start) ? caret.start : value.length, value.length);
      const end = Math.min(caret && Number.isFinite(caret.end) ? caret.end : start, value.length);
      input.value = value.slice(0, start) + text + value.slice(end);
      const at = start + text.length;
      if (typeof input.setSelectionRange === "function") input.setSelectionRange(at, at);
      else { input.selectionStart = at; input.selectionEnd = at; }
    }

    // ---- folders ----
    // "폴더 첨부…": the core shows the folder window of Windows and answers when it is closed (docs/CEF_R5_CONTEXT.md 3,
    // 9.1). The page never learns a path by itself: the chip holds the id the core gave the folder. One window at a time.
    let picking = false;
    let projectFolder = null;
    const sameFolder = (a, b) => str(a).replace(/[\\/]+$/, "").toLowerCase() === str(b).replace(/[\\/]+$/, "").toLowerCase();
    /** @param {any} [requested] */
    async function pickFolder(requested = null) {
      if (textOnly) return false;
      if (requested && (requested.project !== projectFolder?.project || requested.revision !== projectFolder?.revision)) {
        setNotes(["작업 폴더가 바뀌었습니다. 추가 메뉴에서 다시 선택하세요."]); afterChange(); return false;
      }
      if (!usable() || picking) return false;
      if (count() >= settings.max_items) { setNotes([tooMany(settings.max_items)]); afterChange(); return false; }
      const key = convKey;
      picking = true;
      paint();
      menuChanged();
      const reply = await query(requested
        ? { type: "ai_project_folder_attachment", project_id: requested.project, conversation_id: key, expected: requested.revision }
        : { type: "ai_pick_folder" });
      picking = false;
      menuChanged();
      if (requested && (convKey !== key || requested.revision !== projectFolder?.revision)) { paint(); return false; }
      const folder = reply && reply.ok && isObj(reply.folder) && str(reply.folder.id) && str(reply.folder.path) ? reply.folder : null;
      if (!reply || !reply.ok) { setNotes([str(reply && reply.error) || MSG.folderFailed]); afterChange(); return false; }
      // The window was closed without a choice.
      if (!folder) { paint(); return false; }
      const st = stateOf(key);
      const taken = (key === convKey ? count() : st.tabs.length + st.folders.length + st.files.length) >= settings.max_items;
      if (taken) { setNotes([tooMany(settings.max_items)]); afterChange(); return false; }
      // The same folder twice is one chip.
      if (!st.folders.some((item) => sameFolder(item.path, folder.path))) st.folders.push({ id: folder.id, name: str(folder.name) || folder.path, path: folder.path });
      setNotes([]);
      afterChange();
      return true;
    }

    // ---- drop and paste ----
    const hasFiles = (event) => !!(event && event.dataTransfer && Array.from(event.dataTransfer.types || []).includes("Files"));
    function droppedFiles(dt) {
      const files = [];
      let folders = 0;
      const items = Array.from((dt && dt.items) || []);
      if (items.length) {
        for (const item of items) {
          if (!item || item.kind !== "file") continue;
          const entry = typeof item.webkitGetAsEntry === "function" ? item.webkitGetAsEntry() : null;
          if (entry && entry.isDirectory) { folders += 1; continue; }
          const file = typeof item.getAsFile === "function" ? item.getAsFile() : null;
          if (file) files.push(file);
        }
      } else files.push(...Array.from((dt && dt.files) || []));
      return { files, folders };
    }
    const usable = () => active && !waiting && !lockedFn();

    function watch(target) {
      target.addEventListener("dragenter", (event) => {
        if ((!usable() && !textOnly) || !hasFiles(event)) return;
        stop(event);
        if (usable() && target.classList) target.classList.add("is-drop");
      });
      target.addEventListener("dragover", (event) => {
        if ((!usable() && !textOnly) || !hasFiles(event)) return;
        stop(event);
        event.dataTransfer.dropEffect = usable() ? "copy" : "none";
      });
      target.addEventListener("dragleave", () => { if (target.classList) target.classList.remove("is-drop"); });
      target.addEventListener("drop", (event) => {
        if (target.classList) target.classList.remove("is-drop");
        if ((!usable() && !textOnly) || !hasFiles(event)) return;
        stop(event);
        if (!usable()) return;
        const dropped = droppedFiles(event.dataTransfer);
        addFiles(dropped.files, { folders: dropped.folders });
      });
      target.addEventListener("paste", (event) => {
        if (!usable()) return; // a waiting question takes the text as its answer
        const data = event && event.clipboardData;
        if (!data) return;
        const text = typeof data.getData === "function" ? str(data.getData("text/plain")) : "";
        const files = Array.from(data.files || []).filter(Boolean);
        if (textOnly) {
          if (files.length && text === "") stop(event);
          return;
        }
        if (files.length && text === "") { stop(event); addFiles(files, { uploadOrigin: "paste" }); return; }
        if (text.length >= settings.paste_chars) {
          stop(event);
          const start = input && Number.isFinite(input.selectionStart) ? input.selectionStart : undefined;
          const end = input && Number.isFinite(input.selectionEnd) ? input.selectionEnd : undefined;
          attachPastedText(text, { start, end });
        }
      });
    }

    // ---- entries of the "+" menu ----
    // The composer shows them below its own entries. `addMenuKey()` changes when an entry does.
    function menuItems() {
      const fileItem = { id: "file", label: textOnly ? "글·코드 파일 첨부" : "사진·파일 올리기", icon: "paperclip", dataRole: "attach-add-file", onSelect: () => { if (usable()) fileInput.click(); } };
      const tabItem = { id: "tabs", label: "열린 탭 추가", icon: "tab", dataRole: "attach-add-tabs", onSelect: () => { openTabMenu("add"); } };
      if (textOnly) return claudeTabs ? [fileItem, tabItem] : [fileItem];
      const folder = projectFolder;
      return [
        fileItem,
        ...(folder ? [{ id: "project-folder", label: "프로젝트 폴더 첨부 · " + folder.name,
          icon: "folder", disabled: picking, dataRole: "attach-project-folder", onSelect: () => pickFolder(folder) }] : []),
        { id: "folder", label: "폴더 첨부", icon: "folder", disabled: picking, dataRole: "attach-add-folder", onSelect: () => { pickFolder(); } },
        tabItem,
        { id: "skill", label: "스킬 언급", icon: "sparkle", dataRole: "attach-add-skill", onSelect: () => { openSkillMenu(); } },
        ...(canChooseRegion() ? [{ id: "region", label: "페이지 영역 선택", icon: "image", disabled: !!pendingRegion, dataRole: "attach-add-region", onSelect: () => { void chooseRegion(); } }] : []),
      ];
    }
    const addMenuKey = () => JSON.stringify([textOnly, claudeTabs, picking, projectFolder?.revision, canChooseRegion(), !!pendingRegion]);
    const menuChanged = () => { if (opts.onMenuChange) opts.onMenuChange(); };
    const canChooseRegion = () => !textOnly && opts.allowRegion === true && !!current && current.confirmedActive;

    function clearRegionRequest() {
      if (!pendingRegion) return;
      pendingRegion = null;
      afterChange();
      menuChanged();
    }

    async function chooseRegion() {
      if (!usable() || !canChooseRegion() || pendingRegion) return;
      if (!here().region && count() >= settings.max_items) { setNotes([tooMany(settings.max_items)]); afterChange(); return; }
      const request = { tab: current, draft: convKey };
      pendingRegion = request;
      selectionRead += 1;
      afterChange();
      menuChanged();
      const reply = await query({ type: "ai_context_region", target_id: request.tab.target_id });
      if (pendingRegion !== request) return;
      clearRegionRequest();
      if (!usable()) return;
      if (!reply || !reply.ok) {
        setNotes([str(reply && reply.error) || "페이지 영역을 가져오지 못했습니다."]);
        afterChange();
        return;
      }
      if (!isObj(reply.region)) return;
      if (!here().region && count() >= settings.max_items) { setNotes([tooMany(settings.max_items)]); afterChange(); return; }
      const raw = reply.region;
      const attachment = {
        type: "selection", source_kind: "region", selection_kind: "region", text: str(raw.text),
        ...(str(raw.element_summary) ? { element_summary: raw.element_summary } : {}),
        ...(str(raw.preview_image) ? { preview_image: raw.preview_image } : {}),
        ...(Array.isArray(raw.elements) ? { elements: raw.elements.filter(isObj) } : {}),
        ...(raw.truncated === true ? { truncated: true } : {}),
      };
      here().region = { id: ++seq, tab: request.tab, attachment };
      setNotes([]);
      afterChange();
    }

    // The "+" menu and the tab list open in the same place, above the box: a press on "+" puts the list away.
    addButton.addEventListener("click", () => { if (tabMenuState.mode) closeTabMenu(); });
    fileInput.addEventListener("change", () => {
      const picked = Array.from(fileInput.files || []);
      try { fileInput.value = ""; } catch { /* some engines refuse to reset it */ }
      if (picked.length && usable()) addFiles(picked);
    });
    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("mousedown", (event) => {
        const target = event && event.target;
        if (!target) return;
        if (tabMenuState.mode && !inside(tabMenu, target) && !inside(addEl, target) && target !== input) closeTabMenu();
        if (skillState.open && !inside(skillMenuEl, target) && !inside(addEl, target) && target !== input) closeSkillMenu();
      });
    }

    // ---- tab menu: "@" in the input and "열린 탭 추가…" ----
    /** @type {any} */
    const tabMenuState = { mode: null, tabs: [], loading: false, error: "", index: 0, start: -1, query: "", token: 0 };
    let menuKey = null;
    let menuRows = [];
    let dismissedAt = -1;

    function attachedIds() {
      const ids = new Set(attachable().tabs.map((tab) => tab.target_id));
      const cur = visibleCurrent();
      if (cur && !textOnly) ids.add(cur.target_id);
      return ids;
    }
    function shownTabs() {
      const taken = attachedIds();
      const needle = tabMenuState.mode === "mention" ? tabMenuState.query.toLowerCase() : "";
      return tabMenuState.tabs.filter((tab) => !taken.has(tab.target_id) && (needle === "" || tab.title.toLowerCase().includes(needle) || tab.url.toLowerCase().includes(needle))).slice(0, MENU_MAX);
    }
    function paintTabMenu() {
      if (!tabMenuState.mode) { tabMenu.hidden = !skillState.open; return; }
      tabMenu.hidden = false;
      tabList.hidden = false;
      const shown = shownTabs();
      if (tabMenuState.index >= shown.length) tabMenuState.index = Math.max(0, shown.length - 1);
      const key = JSON.stringify([tabMenuState.mode, tabMenuState.loading, tabMenuState.error, shown.map((tab) => [tab.target_id, tab.title, tab.url])]);
      if (key !== menuKey) {
        menuKey = key;
        menuRows = shown.map((tab) => {
          const row = h(doc, "li", { cls: "attach-tab-option", attrs: { role: "option", tabindex: "-1", "aria-selected": "false", title: tab.url, "data-role": "tab-option", "data-target": tab.target_id } }, [
            h(doc, "span", { cls: "attach-tab-title", text: tab.title || urlHost(tab.url) || "제목 없음", attrs: { dir: "auto", "data-role": "tab-option-title" } }),
            h(doc, "span", { cls: "attach-tab-host", text: urlHost(tab.url), attrs: { dir: "ltr", "data-role": "tab-option-host" } }),
          ]);
          row.addEventListener("mousedown", (event) => { if (tabMenuState.mode === "mention") stop(event); });
          row.addEventListener("click", () => pickTab(tab));
          return { tab, row };
        });
        const nodes = menuRows.map((item) => item.row);
        if (!shown.length) {
          const text = tabMenuState.loading ? "탭 목록을 불러오는 중입니다." : tabMenuState.error || MSG.noTabs;
          nodes.push(h(doc, "li", { cls: "attach-tab-empty", text, attrs: { role: "presentation", "data-role": "tab-menu-empty" } }));
        }
        reconcile(tabList, nodes);
      }
      menuRows.forEach((item, index) => {
        item.row.setAttribute("aria-selected", String(index === tabMenuState.index));
        item.row.className = "attach-tab-option" + (index === tabMenuState.index ? " is-active" : "");
      });
    }
    function closeTabMenu() {
      tabMenuState.mode = null;
      tabMenuState.tabs = [];
      tabMenuState.loading = false;
      tabMenuState.error = "";
      tabMenuState.index = 0;
      tabMenuState.start = -1;
      tabMenuState.query = "";
      menuKey = null;
      tabMenu.hidden = !skillState.open;
    }
    async function loadTabs(token) {
      const reply = await query({ type: "ai_context_tabs" });
      if (!tabMenuState.mode || token !== tabMenuState.token) return;
      tabMenuState.loading = false;
      if (reply && reply.ok) {
        tabMenuState.tabs = arr(reply.tabs).filter(isObj).map((tab) => ({ target_id: str(tab.target_id), title: str(tab.title), url: str(tab.url), active: tab.active === true })).filter((tab) => tab.target_id);
        tabMenuState.error = "";
        syncTabs(tabMenuState.tabs);
      } else tabMenuState.error = str(reply && reply.error) || MSG.tabsFailed;
      menuKey = null;
      paintTabMenu();
      focusActiveOption();
    }
    function openTabMenu(mode, start = -1, queryText = "") {
      if (!usable() || (textOnly && (!claudeTabs || mode !== "add"))) return;
      closeSkillMenu();
      tabMenuState.mode = mode;
      tabMenuState.start = start;
      tabMenuState.query = queryText;
      tabMenuState.index = 0;
      tabMenuState.tabs = [];
      tabMenuState.loading = true;
      tabMenuState.error = "";
      tabMenuState.token = (tabMenuState.token || 0) + 1;
      menuKey = null;
      paintTabMenu();
      loadTabs(tabMenuState.token);
    }
    function focusActiveOption() {
      if (tabMenuState.mode !== "add") return;
      const row = menuRows[tabMenuState.index];
      if (row && typeof row.row.focus === "function") row.row.focus();
    }
    function pickTab(tab) {
      if (!usable() || !tabMenuState.mode || (textOnly && !claudeTabs) || !shownTabs().includes(tab)) return;
      if (count() >= settings.max_items) { setNotes([tooMany(settings.max_items)]); closeTabMenu(); afterChange(); return; }
      if (tabMenuState.mode === "mention" && input) {
        const value = str(input.value);
        const caret = Number.isFinite(input.selectionStart) ? input.selectionStart : value.length;
        const start = tabMenuState.start;
        input.value = value.slice(0, start) + value.slice(Math.max(caret, start));
        if (typeof input.setSelectionRange === "function") input.setSelectionRange(start, start);
        else { input.selectionStart = start; input.selectionEnd = start; }
      }
      here().tabs.push({ target_id: tab.target_id, title: tab.title, url: tab.url, claudeSelected: textOnly });
      setNotes([]);
      closeTabMenu();
      if (input && typeof input.focus === "function") input.focus();
      afterChange();
    }
    tabMenu.addEventListener("keydown", (event) => {
      if (tabMenuState.mode !== "add") return;
      const shown = menuRows;
      if (event.key === "Escape") { stop(event); closeTabMenu(); addButton.focus(); return; }
      if (event.key === "Tab") { closeTabMenu(); return; }
      if (!shown.length) return;
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        stop(event);
        tabMenuState.index = (tabMenuState.index + (event.key === "ArrowDown" ? 1 : -1) + shown.length) % shown.length;
        paintTabMenu();
        focusActiveOption();
      } else if (event.key === "Enter") { stop(event); pickTab(shown[tabMenuState.index].tab); }
    });

    // ---- skill mention: "+" -> "스킬 언급" ----
    // Only the metadata of the skills is read, and only when the entry is pressed (ai_skills_list of the account, plus the one
    // of the registered project this conversation is bound to). A choice puts an editable [$name](<path>) into the draft at the
    // selection; nothing is sent, switched on or read.
    /** @type {any} */
    const skillState = { open: false, loading: false, error: "", skills: [], query: "", index: 0, token: 0 };
    let skillKey = null;
    let skillRows = [];
    let boundProject = "";

    function closeSkillMenu() {
      if (!skillState.open && skillMenuEl.hidden) return;
      skillState.open = false;
      skillState.loading = false;
      skillState.error = "";
      skillState.skills = [];
      skillState.query = "";
      skillState.index = 0;
      skillState.token += 1; // a reply that is still on its way is stale now
      skillKey = null;
      skillRows = [];
      skillSearch.value = "";
      skillMenuEl.hidden = true;
      tabList.hidden = false;
      if (!tabMenuState.mode) tabMenu.hidden = true;
    }
    function shownSkills() {
      const needle = skillState.query.trim().toLowerCase();
      return skillState.skills.filter((skill) => needle === "" || skill.name.toLowerCase().includes(needle) || skill.description.toLowerCase().includes(needle)).slice(0, MENU_MAX);
    }
    function paintSkillMenu() {
      if (!skillState.open) { skillMenuEl.hidden = true; return; }
      skillMenuEl.hidden = false;
      tabMenu.hidden = false;
      tabList.hidden = true;
      const shown = shownSkills();
      if (skillState.index >= shown.length) skillState.index = Math.max(0, shown.length - 1);
      const key = JSON.stringify([skillState.loading, skillState.error, skillState.skills.length, shown.map((skill) => [skill.name, skill.description, skill.path])]);
      if (key !== skillKey) {
        skillKey = key;
        skillRows = shown.map((skill, index) => {
          const row = h(doc, "li", { cls: "attach-tab-option", attrs: { id: `attach-skill-${index}`, role: "option", tabindex: "-1", "aria-selected": "false", title: skill.description || skill.name, "data-role": "mention-option", "data-skill": skill.name, "data-source": skill.source } }, [
            h(doc, "span", { cls: "attach-tab-title", text: skill.name, attrs: { dir: "auto", "data-role": "mention-option-name" } }),
            h(doc, "span", { cls: "attach-tab-host", text: skill.description, attrs: { dir: "auto", "data-role": "mention-option-description" } }),
          ]);
          row.addEventListener("mousedown", (event) => stop(event)); // the search field keeps the focus
          row.addEventListener("click", () => pickSkill(skill));
          return { skill, row };
        });
        const nodes = skillRows.map((item) => item.row);
        if (!shown.length) {
          const text = skillState.loading ? MSG.skillsLoading : skillState.error || (skillState.skills.length ? MSG.skillsNoMatch : MSG.skillsNone);
          nodes.push(h(doc, "li", { cls: "attach-tab-empty", text, attrs: { role: "presentation", "data-role": skillState.error ? "mention-error" : "mention-empty" } }));
        }
        reconcile(skillList, nodes);
      }
      skillRows.forEach((item, index) => {
        const on = index === skillState.index;
        item.row.setAttribute("aria-selected", String(on));
        item.row.className = "attach-tab-option" + (on ? " is-active" : "");
      });
      const current = skillRows[skillState.index];
      if (current) { skillSearch.setAttribute("aria-activedescendant", current.row.getAttribute("id")); if (typeof current.row.scrollIntoView === "function") current.row.scrollIntoView({ block: "nearest" }); }
      else skillSearch.removeAttribute("aria-activedescendant");
    }
    async function loadSkills(token, conv, project) {
      const asks = [query({ type: "ai_skills_list" })];
      if (project) asks.push(query({ type: "ai_skills_list", project_id: project }));
      const [account, projectReply] = await Promise.all(asks.map((ask) => Promise.resolve(ask).catch(() => null)));
      if (token !== skillState.token || !skillState.open || conv !== convKey || project !== boundProject) return; // closed, or another conversation / project meanwhile
      skillState.loading = false;
      if (account && account.ok) {
        skillState.skills = skillChoices(arr(account.skills), projectReply && projectReply.ok ? arr(projectReply.skills) : []);
        skillState.error = "";
      } else { skillState.skills = []; skillState.error = str(account && account.error) || MSG.skillsFailed; }
      skillKey = null;
      paintSkillMenu();
      skillSearch.focus();
    }
    function openSkillMenu() {
      if (!usable() || textOnly) return;
      closeTabMenu();
      closeSkillMenu();
      skillState.open = true;
      skillState.loading = true;
      skillState.token += 1;
      skillKey = null;
      paintSkillMenu();
      skillSearch.focus();
      void loadSkills(skillState.token, convKey, boundProject);
    }
    function cancelSkillMenu() {
      closeSkillMenu();
      if (input && typeof input.focus === "function") input.focus(); // the draft and its caret are as they were
    }
    function pickSkill(skill) {
      const link = skillLink(skill);
      if (!input || !usable() || textOnly || !link) { closeSkillMenu(); return; }
      const value = str(input.value);
      const start = Number.isFinite(input.selectionStart) ? Math.min(input.selectionStart, value.length) : value.length;
      const end = Number.isFinite(input.selectionEnd) ? Math.min(Math.max(input.selectionEnd, start), value.length) : start;
      closeSkillMenu();
      if (value.length - (end - start) + link.length > MAX_MESSAGE_CHARS) { setNotes([MSG.tooLong]); afterChange(); if (typeof input.focus === "function") input.focus(); return; }
      insertText(link, { start, end });
      setNotes([]);
      if (typeof input.focus === "function") input.focus();
      const Ev = win.Event || r.Event;
      if (typeof input.dispatchEvent === "function" && typeof Ev === "function") input.dispatchEvent(new Ev("input", { bubbles: true }));
      afterChange();
    }
    skillSearch.addEventListener("input", () => { skillState.query = str(skillSearch.value); skillState.index = 0; paintSkillMenu(); });
    skillCancel.addEventListener("click", () => cancelSkillMenu());
    skillMenuEl.addEventListener("keydown", (event) => {
      if (!skillState.open || event.isComposing || event.keyCode === 229) return;
      if (event.key === "Escape") { stop(event); cancelSkillMenu(); return; }
      if (event.key === "Tab") { closeSkillMenu(); return; }
      if (event.target !== skillSearch && event.target !== undefined) return;
      if (!skillRows.length) { if (event.key === "Enter") stop(event); return; }
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        stop(event);
        skillState.index = (skillState.index + (event.key === "ArrowDown" ? 1 : -1) + skillRows.length) % skillRows.length;
        paintSkillMenu();
      } else if (event.key === "Enter") { stop(event); pickSkill(skillRows[skillState.index].skill); }
    });

    // The "@" token before the caret: a "@" that starts a word, followed by non-space characters up to the caret.
    function mentionToken() {
      if (!input) return null;
      const value = str(input.value);
      const caret = Number.isFinite(input.selectionStart) ? input.selectionStart : value.length;
      for (let i = caret - 1; i >= 0; i -= 1) {
        const ch = value[i];
        if (/\s/.test(ch)) return null;
        if (ch === "@") return i === 0 || /\s/.test(value[i - 1]) ? { start: i, query: value.slice(i + 1, caret) } : null;
      }
      return null;
    }
    function updateMention() {
      if (tabMenuState.mode === "add") return;
      const token = usable() && !textOnly ? mentionToken() : null;
      if (!token) { dismissedAt = -1; if (tabMenuState.mode === "mention") closeTabMenu(); return; }
      if (token.start === dismissedAt) return;
      if (tabMenuState.mode === "mention" && tabMenuState.start === token.start) {
        tabMenuState.query = token.query;
        tabMenuState.index = 0;
        paintTabMenu();
        return;
      }
      openTabMenu("mention", token.start, token.query);
    }

    // Keys of the composer input while the "@" menu is open. Returns true when it used the key.
    function handleKey(event) {
      if (tabMenuState.mode !== "mention" || event.isComposing || event.keyCode === 229) return false;
      const shown = menuRows;
      if (event.key === "Escape") { stop(event); dismissedAt = tabMenuState.start; closeTabMenu(); return true; }
      if (!shown.length || event.shiftKey) return false;
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        stop(event);
        tabMenuState.index = (tabMenuState.index + (event.key === "ArrowDown" ? 1 : -1) + shown.length) % shown.length;
        paintTabMenu();
        return true;
      }
      if (event.key === "Enter" || event.key === "Tab") { stop(event); pickTab(shown[tabMenuState.index].tab); return true; }
      return false;
    }

    // ---- the active tab chip and the selection chip ----
    async function activeBrowserTab() {
      if (!chromeApi || !chromeApi.tabs || typeof chromeApi.tabs.query !== "function") return null;
      try {
        const tabs = await chromeApi.tabs.query({ active: true, currentWindow: true });
        return Array.isArray(tabs) && tabs[0] ? tabs[0] : null;
      } catch { return null; }
    }
    function setCurrent(next) {
      const before = current ? current.target_id : null;
      const samePage = current && next && current.target_id === next.target_id && current.url === next.url && current.browserId === next.browserId;
      const same = samePage && current.title === next.title && current.confirmedActive === next.confirmedActive;
      current = next;
      if (!samePage || !next?.confirmedActive) clearRegionRequest();
      if (!same) { afterChange(); menuChanged(); }
      return (next ? next.target_id : null) !== before;
    }
    let tabsBusy = false;
    let tabsAgain = false;
    let retryTimer = null;
    let retryUrl = null;
    // The chips of tabs follow the tabs (docs/CEF_R5_CONTEXT.md 10): a closed tab leaves the suppressed list and
    // loses its chip, a tab that moved on shows its title and address of now.
    const tracksTabs = () => [...states.values()].some((st) => st.tabs.length > 0) || [...suppressed.values()].some((set) => set.size > 0);
    function syncTabs(listed) {
      const byId = new Map(listed.map((item) => [item.target_id, item]));
      for (const set of suppressed.values()) for (const id of [...set]) if (!byId.has(id)) set.delete(id);
      let changed = false;
      for (const st of states.values()) {
        const kept = st.tabs.filter((tab) => {
          const now = byId.get(tab.target_id);
          return now && (!tab.claudeSelected || now.url === tab.url);
        });
        if (kept.length !== st.tabs.length) { st.tabs = kept; changed = true; }
        for (const tab of kept) {
          const now = byId.get(tab.target_id);
          if (now.title !== tab.title || now.url !== tab.url) { tab.title = now.title; tab.url = now.url; changed = true; }
        }
      }
      if (changed) afterChange();
    }
    async function refreshTabsOnce() {
      const tab = await activeBrowserTab();
      if (!active) return;
      const web = !!tab && isWebUrl(tab.url);
      if (!web) {
        retryUrl = null;
        setCurrent(null);
        if (selection) { selection = null; afterChange(); }
        if (!tracksTabs()) return;
      }
      const reply = await query({ type: "ai_context_tabs" });
      if (!active || !reply || !reply.ok) return;
      const listed = arr(reply.tabs).filter(isObj).map((item) => ({ target_id: str(item.target_id), title: str(item.title), url: str(item.url), active: item.active === true })).filter((item) => item.target_id);
      syncTabs(listed);
      if (!web) return;
      const found = listed.filter((item) => sameUrl(item.url, tab.url));
      const hit = found.find((item) => item.active) || found[0] || null;
      if (hit) {
        retryUrl = null;
        const moved = setCurrent({ target_id: hit.target_id, title: hit.title, url: hit.url, browserId: tab.id, confirmedActive: hit.active });
        if (moved) refreshSelection();
      } else {
        const moved = setCurrent(null);
        if (moved && selection) { selection = null; afterChange(); }
        // A tab that was just opened may not be known to the engine yet: ask once more after a short wait.
        if (retryUrl !== tab.url) {
          retryUrl = tab.url;
          if (retryTimer !== null && typeof win.clearTimeout === "function") win.clearTimeout(retryTimer);
          retryTimer = win.setTimeout(() => { retryTimer = null; refreshTabs(); }, RETRY_MS);
        }
      }
    }
    async function refreshTabs() {
      if (!active) return;
      if (tabsBusy) { tabsAgain = true; return; }
      tabsBusy = true;
      try {
        do { tabsAgain = false; await refreshTabsOnce(); } while (tabsAgain);
      } finally { tabsBusy = false; }
    }
    async function refreshSelection() {
      if (!active || !current || pendingRegion || here().translation) return;
      const target = current.target_id;
      const read = ++selectionRead;
      const reply = await query({ type: "ai_context_selection", target_id: target });
      if (!current || current.target_id !== target || read !== selectionRead || pendingRegion || !reply || !reply.ok) return;
      const sel = isObj(reply.selection) ? reply.selection : null;
      const text = sel ? str(sel.text) : "";
      if (text === "") {
        dismissedSelection = null; // selecting the same text again attaches it again
        if (selection) { selection = null; afterChange(); }
        return;
      }
      if (text === dismissedSelection) return;
      const next = { text, source_kind: str(sel.source_kind) || "document", chars: Number.isFinite(sel.chars) ? sel.chars : Array.from(text).length, truncated: sel.truncated === true };
      if (!selection || selection.text !== next.text || selection.source_kind !== next.source_kind || selection.truncated !== next.truncated) { selection = next; afterChange(); }
    }
    let removedTimer = null;
    function onTabEvent(name) {
      return (...args) => {
        if (!active) return;
        if (name === "onUpdated") { const info = args[1]; if (info && info.url === undefined && info.title === undefined && info.status !== "complete") return; }
        if (pendingRegion && (name === "onActivated" || (args[0] === pendingRegion.tab.browserId && (name !== "onUpdated" || args[1]?.url !== undefined)))) clearRegionRequest();
        refreshTabs();
        // The core may still list a tab in the moment the browser says it is closed: look once more.
        if (name === "onRemoved" && tracksTabs()) {
          if (removedTimer !== null && typeof win.clearTimeout === "function") win.clearTimeout(removedTimer);
          removedTimer = win.setTimeout(() => { removedTimer = null; refreshTabs(); }, RETRY_MS);
        }
      };
    }
    if (chromeApi && chromeApi.tabs) {
      for (const name of ["onActivated", "onUpdated", "onRemoved", "onReplaced"]) {
        const event = chromeApi.tabs[name];
        if (event && typeof event.addListener === "function") event.addListener(onTabEvent(name));
      }
    }
    // The mouse entering the panel asks for the selection of the active tab (the core reads it on demand, 5.1).
    let pointerInside = false;
    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("mouseover", () => { if (!pointerInside) { pointerInside = true; refreshSelection(); } });
      doc.addEventListener("mouseout", (event) => { if (!event || !event.relatedTarget) pointerInside = false; });
    }

    // ---- what the composer reads ----
    function hasContent() {
      if (!active || waiting) return false;
      const { region, folders } = attachable();
      return !!selection || !!here().translation || !!region || here().annotations.length > 0 || folders.length > 0 || contentFiles().length > 0;
    }
    function uploading() { return active && !waiting && contentFiles().some((file) => file.status === "uploading"); }
    // The `attachments` of ai_send in the order of the chip row.
    function collect() {
      const key = convKey;
      const draft = here();
      const supported = attachable();
      const tabs = supported.tabs.slice();
      const folders = supported.folders.slice();
      const annotations = draft.annotations.slice();
      const files = supported.files.filter((file) => file.status !== "uploading");
      const { translation } = draft;
      const { region } = supported;
      const pickedSelection = translation ? null : selection;
      const sentNotes = notes;
      const items = [];
      const cur = ambientTab(tabs);
      if (cur) items.push({ type: "tab", target_id: cur.target_id, name: cur.title, url: cur.url, current: true });
      for (const tab of tabs) items.push({ type: "tab", target_id: tab.target_id, name: tab.title, url: tab.url, ...(tab.claudeSelected ? { current: false } : {}) });
      const source = translation || pickedSelection;
      if (source) items.push({ type: "selection", source_kind: source.source_kind, text: source.text, ...(source.truncated ? { truncated: true } : {}) });
      if (region) items.push(region.attachment);
      for (const note of annotations) items.push({ type: "selection", source_kind: "chat", text: note.text, ...(note.comment ? { comment: note.comment } : {}), ...(note.truncated ? { truncated: true } : {}) });
      for (const folder of folders) items.push({ type: "directory", id: folder.id });
      for (const file of files) if (file.status === "ready" && file.id) items.push({ type: "file", id: file.id });
      return {
        items, hasContent: hasContent(), uploading: uploading(),
        claudeTabsStillSelected() {
          return tabs.every((tab) => !tab.claudeSelected || (claudeTabs && draft.tabs.includes(tab)));
        },
        sent(createdId) {
          // A pending send may outlive its view, and the user can add more chips before it finishes.
          const remaining = (list, sent) => list.filter((item) => !sent.includes(item));
          for (const file of files) revoke(file);
          draft.files = remaining(draft.files, files);
          draft.tabs = remaining(draft.tabs, tabs);
          draft.folders = remaining(draft.folders, folders);
          draft.annotations = remaining(draft.annotations, annotations);
          if (draft.translation === translation) draft.translation = null;
          if (draft.region === region) draft.region = null;
          if (key === convKey) {
            if (pickedSelection && selection === pickedSelection) { dismissedSelection = selection.text; selection = null; }
            if (notes === sentNotes) setNotes([]);
          }
          if (createdId && !states.has(createdId)) {
            // The first side chat send supplies its permanent id before the panel switches to it.
            states.set(createdId, draft);
            states.delete(key);
          }
          afterChange();
        },
      };
    }

    // "번역 요청 작성" on the selection chip: the text read so far is pinned to this conversation (a later tab or selection
    // change cannot alter it) and the request sentence goes into the draft at the caret. Nothing is sent.
    function translateSelection(code = "ko") {
      const language = TRANSLATION_LANGUAGES.get(code);
      if (!language || !selection || !input || !usable()) return false;
      const snap = selection;
      const st = here();
      if (st.translation) return false;
      const value = str(input.value);
      const start = Number.isFinite(input.selectionStart) ? Math.min(input.selectionStart, value.length) : value.length;
      const end = Number.isFinite(input.selectionEnd) ? Math.min(Math.max(input.selectionEnd, start), value.length) : start;
      const ask = (start && !/\s/.test(value[start - 1]) ? " " : "") + MSG.translateAsk(language) + (end < value.length && !/\s/.test(value[end]) ? " " : "");
      if (value.length - (end - start) + ask.length > MAX_MESSAGE_CHARS) { setNotes([MSG.tooLong]); afterChange(); return false; }
      selectionRead += 1;
      dismissedSelection = snap.text;
      selection = null;
      st.translation = snap;
      insertText(ask, { start, end });
      setNotes([]);
      if (typeof input.focus === "function") input.focus();
      const Ev = win.Event || r.Event;
      if (typeof input.dispatchEvent === "function" && typeof Ev === "function") input.dispatchEvent(new Ev("input", { bubbles: true }));
      afterChange();
      return true;
    }

    // ---- response annotations (docs/CEF_R5_CONTEXT.md 5.2) ----
    // A selection inside one answer shows the button "주석 달기" next to it; the button opens a box with the quoted text and
    // a comment field; "추가" makes a chip of the conversation (kind "annotation"). The selection is read when the page
    // changes it (selectionchange, mouseup, keyup, scroll: a little later, so a drag is one event) and kept as a snapshot,
    // so pressing the button (its mousedown is not let through) or moving the focus into the box cannot lose it.
    let noteSeq = 0;
    function addAnnotation(text, comment) {
      const quote = cutChars(str(text).trim(), ANNOTATION_CHARS);
      const said = cutChars(str(comment).trim(), ANNOTATION_CHARS).text;
      if (!quote.text) return { ok: false, reason: "empty" };
      const st = here();
      if (st.annotations.some((item) => item.text === quote.text && item.comment === said)) return { ok: true, duplicate: true };
      if (st.annotations.length >= ANNOTATION_MAX) return { ok: false, reason: "max", message: MSG.annotationMax };
      if (count() >= settings.max_items) return { ok: false, reason: "full", message: tooMany(settings.max_items) };
      st.annotations.push({ id: (noteSeq += 1), text: quote.text, comment: said, truncated: quote.cut });
      afterChange();
      return { ok: true };
    }

    const annoButton = h(doc, "button", { cls: "ui-button is-soft ui-button--sm annotate-button", text: "주석 달기", attrs: { type: "button", title: "주석 달기 (Alt+Shift+A)", "data-role": "annotate-button" } });
    annoButton.hidden = true;
    const annoQuote = h(doc, "blockquote", { cls: "annotate-quote", attrs: { dir: "auto", "data-role": "annotate-quote" } });
    const annoCut = h(doc, "p", { cls: "annotate-hint", text: MSG.annotationCut, attrs: { "data-role": "annotate-cut" } });
    annoCut.hidden = true;
    const annoComment = h(doc, "textarea", { cls: "annotate-comment", attrs: { rows: "3", maxlength: String(ANNOTATION_CHARS), placeholder: "코멘트 (선택)", "aria-label": "코멘트 (선택)", dir: "auto", "data-role": "annotate-comment" } });
    const annoNote = h(doc, "p", { cls: "annotate-hint is-error", attrs: { role: "alert", "data-role": "annotate-note" } });
    annoNote.hidden = true;
    const annoAdd = h(doc, "button", { cls: "ui-button ui-button--solid ui-button--sm", text: "추가", attrs: { type: "button", "data-role": "annotate-add" } });
    const annoCancel = h(doc, "button", { cls: "ui-button ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "annotate-cancel" } });
    const annoActions = h(doc, "div", { cls: "annotate-actions", attrs: { "data-role": "annotate-actions" } }, [annoCancel, annoAdd]);
    const annoBox = h(doc, "div", { cls: "annotate-box", attrs: { role: "dialog", "aria-label": "답변 인용 주석", "data-role": "annotate-box" } }, [annoQuote, annoCut, annoComment, annoNote, annoActions]);
    annoBox.hidden = true;
    const annoHost = doc.body || doc.app || chipsEl;
    annoHost.appendChild(annoButton);
    annoHost.appendChild(annoBox);

    let annoSnap = null; // { text, rect } of the selection the button stands for
    let annoOpen = false;
    let annoDismissed = ""; // the text of a selection the user put away (Escape, 취소, 추가): not offered again until the selection changes
    let annoReturn = null; // the element that had the focus before the button or the box took it
    let annoTimer = null;
    let annoConv = "";

    function readSelection() {
      const sel = typeof doc.getSelection === "function" ? doc.getSelection() : typeof win.getSelection === "function" ? win.getSelection() : null;
      if (!sel || sel.isCollapsed || !(sel.rangeCount > 0)) return null;
      const answer = answerOf(sel.anchorNode);
      if (!answer || answer !== answerOf(sel.focusNode)) return null; // outside an answer, or across two of them
      const text = str(sel.toString()).trim();
      if (!text) return null;
      let rect = null;
      try {
        const box = sel.getRangeAt(0).getBoundingClientRect();
        if (box && Number.isFinite(box.left) && Number.isFinite(box.bottom)) rect = { left: box.left, top: box.top, bottom: box.bottom };
      } catch { /* a selection without a range has no place; the button stays where the CSS puts it */ }
      return { text, rect };
    }
    function place(el, rect, width, height) {
      if (!rect) return;
      const vw = Number.isFinite(win.innerWidth) ? win.innerWidth : 0;
      const vh = Number.isFinite(win.innerHeight) ? win.innerHeight : 0;
      const left = Math.max(8, vw ? Math.min(rect.left, vw - width - 8) : rect.left);
      let top = rect.bottom + 6;
      if (vh && top + height > vh - 8) top = Math.max(8, rect.top - height - 6);
      el.style.setProperty("left", `${Math.round(left)}px`);
      el.style.setProperty("top", `${Math.round(top)}px`);
    }
    const restoreFocus = () => {
      const target = annoReturn;
      annoReturn = null;
      if (target && typeof target.focus === "function") target.focus();
    };
    function hideButton() { annoButton.hidden = true; if (!annoOpen) annoSnap = null; }
    // Puts the whole thing away. `restore`: give the focus back to where it was. `dismiss`: do not offer this selection again.
    function closeAnnotate(restore, dismiss) {
      if (dismiss && annoSnap) annoDismissed = annoSnap.text;
      annoOpen = false;
      annoBox.hidden = true;
      annoButton.hidden = true;
      annoSnap = null;
      if (restore) restoreFocus(); else annoReturn = null;
    }
    function evaluate() {
      annoTimer = null;
      if (!active || waiting) { if (annoSnap || annoOpen || !annoButton.hidden) closeAnnotate(false, false); return; }
      if (annoOpen) return; // the box keeps the text it was opened with
      if (doc.activeElement && inside(annoButton, doc.activeElement)) return; // the button holds the focus: the selection is still the one it stands for
      const found = readSelection();
      if (!found) { annoDismissed = ""; hideButton(); return; }
      if (found.text === annoDismissed) { hideButton(); return; }
      if (!annoSnap || annoButton.hidden) {
        const focused = doc.activeElement;
        if (!focused || (!inside(annoButton, focused) && !inside(annoBox, focused))) annoReturn = focused || null;
      }
      annoSnap = found;
      annoButton.hidden = false;
      place(annoButton, found.rect, 100, 32);
    }
    function schedule() {
      if (annoTimer !== null && typeof win.clearTimeout === "function") win.clearTimeout(annoTimer);
      annoTimer = win.setTimeout(evaluate, ANNOTATION_DEBOUNCE_MS);
    }
    function openAnnotate() {
      if (!annoSnap || annoOpen) return;
      const quote = cutChars(annoSnap.text, ANNOTATION_CHARS);
      setText(annoQuote, firstChars(quote.text.replace(/\s+/g, " "), ANNOTATION_QUOTE_CHARS));
      annoCut.hidden = !quote.cut;
      annoComment.value = "";
      setText(annoNote, "");
      annoNote.hidden = true;
      annoOpen = true;
      annoButton.hidden = true;
      annoBox.hidden = false;
      place(annoBox, annoSnap.rect, 320, 240);
      annoComment.focus();
    }
    function confirmAnnotate() {
      if (!annoOpen || !annoSnap) return;
      const result = addAnnotation(annoSnap.text, annoComment.value);
      if (!result.ok && result.message) { setText(annoNote, result.message); annoNote.hidden = false; return; }
      closeAnnotate(true, true);
      // The page's selection goes with the annotation, so the button does not offer the same words again.
      try { const sel = typeof doc.getSelection === "function" ? doc.getSelection() : null; if (sel && typeof sel.removeAllRanges === "function") sel.removeAllRanges(); } catch { /* nothing to clear */ }
    }
    // The button must not take the selection from the page: its mousedown does nothing (a keyboard press still clicks it).
    annoButton.addEventListener("mousedown", (event) => stop(event));
    annoButton.addEventListener("click", () => openAnnotate());
    annoAdd.addEventListener("click", () => confirmAnnotate());
    annoCancel.addEventListener("click", () => closeAnnotate(true, true));
    annoComment.addEventListener("keydown", (event) => {
      if (event && event.key === "Enter" && (event.ctrlKey || event.metaKey)) { stop(event); confirmAnnotate(); }
    });
    annoComment.addEventListener("input", () => {
      const cut = cutChars(annoComment.value, ANNOTATION_CHARS);
      if (cut.cut) annoComment.value = cut.text;
    });
    if (typeof doc.addEventListener === "function") {
      for (const name of ["selectionchange", "mouseup", "keyup"]) doc.addEventListener(name, () => schedule());
      doc.addEventListener("scroll", () => schedule(), true);
      doc.addEventListener("mousedown", (event) => {
        const target = event && event.target;
        if (annoOpen && target && !inside(annoBox, target) && !inside(annoButton, target)) closeAnnotate(false, true);
        // a new press starts a new selection, even of the same words
        if (target && !inside(annoBox, target) && !inside(annoButton, target)) annoDismissed = "";
      });
      doc.addEventListener("keydown", (event) => {
        if (!event) return;
        const target = event.target;
        const mine = !!target && (inside(annoBox, target) || inside(annoButton, target));
        if (event.shiftKey && typeof event.key === "string" && /^(Arrow|Home$|End$|Page)/.test(event.key)) annoDismissed = ""; // a keyboard selection grows again
        if (event.key === "Escape" && (annoOpen || (mine && !annoButton.hidden))) { stop(event); closeAnnotate(true, true); return; }
        if (event.altKey && event.shiftKey && typeof event.key === "string" && event.key.toLowerCase() === "a" && annoSnap && !annoOpen && !annoButton.hidden) { stop(event); openAnnotate(); }
      });
    }

    return {
      chipsEl,
      addEl,
      addButton,
      menuItems,
      menuKey: addMenuKey,
      menuEl: tabMenu,
      skillMenuState: () => ({ open: skillState.open, loading: skillState.loading, error: skillState.error, query: skillState.query, names: shownSkills().map((s) => s.name) }),
      watch,
      handleKey,
      onInput: updateMention,
      onFocus() { refreshSelection(); },
      onBlur() { if (tabMenuState.mode === "mention") closeTabMenu(); },
      render(snap) {
        const ai = snap.ai;
        const nowActive = !!activeFn(ai);
        settings = normalizeSettings(ai.agent_settings && ai.agent_settings.attach);
        const accept = [...TEXT_EXTS, ...IMAGE_EXTS, ...(settings.kinds.includes("pdf") ? ["pdf"] : []), ...DOCUMENT_EXTS.filter(ext => settings.kinds.includes(ext))].map((ext) => `.${ext}`).join(",");
        if (fileInput.getAttribute("accept") !== accept) fileInput.setAttribute("accept", accept);
        const beforeKey = convKey;
        convKey = ai.workspace && typeof ai.workspace.active_id === "string" ? ai.workspace.active_id : "";
        // The registered project of the bound conversation (a side panel's snapshot names its parent's), or "".
        const projects = ai.workspace && Array.isArray(ai.workspace.projects) ? ai.workspace.projects : [];
        const conversation = arr(ai.workspace?.conversations).find(c => c.id === convKey);
        const project = projects.find(p => p.id === conversation?.project_id && !p.archived);
        const folder = project?.working_folder;
        projectFolder = folder?.name && folder.revision && !conversation?.archived && !conversation?.routine_home &&
          !conversation?.routine_run && !conversation?.subagent && !conversation?.side_chat_parent_id && !ai.sidePanel?.sideChat
          ? { project: project.id, name: folder.name, revision: folder.revision } : null;
        const nextProject = ai.workspace && typeof ai.workspace.project_id === "string" && projects.some((p) => isObj(p) && p.id === ai.workspace.project_id) ? ai.workspace.project_id : "";
        if (skillState.open && (beforeKey !== convKey || boundProject !== nextProject)) closeSkillMenu();
        boundProject = nextProject;
        waiting = waitingFn();
        if (beforeKey !== convKey) {
          selectionRead += 1;
          selection = null;
          dismissedSelection = null;
          dismissedAt = -1;
          closeTabMenu();
        }
        const turnedOn = nowActive && !active;
        active = nowActive;
        const nextTextOnly = !!opts.textOnly?.(ai);
        const nextClaudeTabs = nextTextOnly && !ai.sidePanel?.sideChat && !conversation?.archived &&
          !conversation?.routine_home && !conversation?.routine_run && !conversation?.subagent;
        if (nextClaudeTabs !== claudeTabs) closeTabMenu();
        claudeTabs = nextClaudeTabs;
        if (nextTextOnly !== textOnly) {
          textOnly = nextTextOnly;
          if (textOnly) fileInput.setAttribute("accept", CLAUDE_TEXT_EXTS.map((ext) => `.${ext}`).join(","));
          else fileInput.removeAttribute("accept");
          closeTabMenu();
          closeSkillMenu();
          setNotes([]);
        }
        if (beforeKey !== convKey || !active || textOnly || waiting || lockedFn()) clearRegionRequest();
        if (!active) closeTabMenu();
        if (annoConv !== convKey || !active || waiting) { annoConv = convKey; if (annoSnap || annoOpen || !annoButton.hidden) closeAnnotate(false, false); }
        paint();
        if (turnedOn) refreshTabs();
        else if (active && beforeKey !== convKey && !waiting && !lockedFn()) refreshSelection();
      },
      isActive: () => active,
      hasContent,
      canPickClaudeTabs: () => active && claudeTabs,
      hasClaudeTab: () => active && attachable().tabs.some((tab) => tab.claudeSelected),
      uploading,
      collect,
      addAnnotation,
      translateSelection,
      annotations: () => here().annotations.slice(),
      addFiles,
      attachPastedText,
      pickFolder,
      refreshTabs,
      refreshSelection,
      settings: () => settings,
      current: () => current,
      suppressedIds: () => [...suppressedOf(convKey)],
      menuState: () => ({ ...tabMenuState }),
    };
  }

  const api = {
    DEFAULT_SETTINGS, MAX_MESSAGE_CHARS, PASTED_NAME, CURRENT_TIP, FOLDER_TIP, MSG, TEXT_EXTS, IMAGE_EXTS, VIDEO_EXTS, OFFICE_EXTS,
    normalizeSettings, classifyFile, checkFile, uploadName, fmtSize, isWebUrl, sameUrl, createAttachments, skillChoices, skillLink,
  };
  r.NaruSessionAttach = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
