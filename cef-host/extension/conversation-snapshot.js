// "대화 사본 저장…": an offline snapshot of one ordinary conversation, saved as a single .html file on the user's PC.
// No account, no server, no link, no network: the rows come from the local core (ai_session_rows), the text from the
// session model (session-model.js) by role and block type, never from the rendered page.
//
// Reusable plain structure (a future server UI may take it only with its own, separate, explicit consent):
//   { title: string, messages: [{ role: "user" | "assistant", text: string }] }
// What is in it: the title and the plain visible text of the user's messages and of the assistant's answers. Never tools,
// system or developer rows, thinking, raw JSON, files, images, attachments, paths, tab captures, subagents or hidden context.
// Nothing is cut: a snapshot that is too long or cannot be written faithfully is refused with a reason.
// Works as a classic script (global NaruConversationSnapshot) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const modelApi = () => r.NaruSessionModel || (nodeRequire ? nodeRequire("./session-model.js") : null);

  const LIMITS = { title: 300, messages: 2000, messageChars: 200000, totalChars: 2000000, pageRows: 500, pages: 40 };
  const ROLES = { user: "사용자", assistant: "나루" };
  const DEFAULT_TITLE = "나루 대화";
  const FALLBACK_FILE = "나루-대화-사본";

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const arr = (value) => (Array.isArray(value) ? value : []);
  const isObj = (value) => !!value && typeof value === "object" && !Array.isArray(value);

  // Text that cannot be written to a UTF-8 file as it is: a lone surrogate half, a control character other than tab and
  // line breaks, or a noncharacter.
  const LONE_SURROGATE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;
  const CONTROL = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f￾￿]/;
  const unwritable = (text) => LONE_SURROGATE.test(text) || CONTROL.test(text);

  // ---- from the session model -------------------------------------------------------------------

  // Keep the searchable transcript positions beside the snapshot so they are never included in a saved or shared copy.
  /** @param {{ rows?: any[], title?: string }} [spec] */
  function buildSnapshot({ rows = [], title = "" } = {}) {
    const M = modelApi();
    const model = M.buildSessionModel({ rows: arr(rows), session: null, now: 0 });
    const messages = [];
    const turns = [];
    const sources = [];
    for (const turn of model.turns) {
      const own = [];
      const add = (role, text, source = null) => {
        if (typeof text !== "string" || text.trim() === "") return;
        own.push(messages.length);
        messages.push({ role, text });
        sources.push(source);
      };
      if (turn.user) add("user", turn.user.text, M.transcriptSource(turn, "user"));
      for (const entry of arr(turn.body)) {
        if (entry.type === "content") add("assistant", entry.text);
        else if (entry.type === "steering") add("user", entry.text);
      }
      if (turn.answer) add("assistant", turn.answer.text, M.transcriptSource(turn, "assistant"));
      if (own.length) turns.push(own);
    }
    return { snapshot: { title: str(title), messages }, turns, sources };
  }

  // ---- the rule of what may be saved ---------------------------------------------------------------

  // Any value -> { ok: true, snapshot } with a fresh plain copy (unknown keys dropped), or { ok: false, error }.
  function normalizeSnapshot(input) {
    if (!isObj(input) || !Array.isArray(input.messages)) return { ok: false, error: "사본에 담을 대화가 없습니다." };
    const title = str(input.title).replace(/\s+/g, " ").trim() || DEFAULT_TITLE;
    if (title.length > LIMITS.title) return { ok: false, error: `대화 제목이 너무 깁니다(최대 ${LIMITS.title}자). 대화 이름을 줄인 뒤 다시 시도해 주세요.` };
    if (unwritable(title)) return { ok: false, error: "대화 제목에 파일로 그대로 쓸 수 없는 문자가 있어 저장하지 않았습니다." };
    const messages = [];
    let total = title.length;
    for (const [index, item] of input.messages.entries()) {
      if (!isObj(item) || !Object.hasOwn(ROLES, item.role) || typeof item.text !== "string") return { ok: false, error: `${index + 1}번째 글을 사본에 담을 수 없습니다.` };
      if (item.text.trim() === "") continue;
      if (item.text.length > LIMITS.messageChars) return { ok: false, error: `${index + 1}번째 글이 너무 깁니다(최대 ${LIMITS.messageChars.toLocaleString("ko-KR")}자). 이 글을 빼고 저장해 주세요.` };
      if (unwritable(item.text)) return { ok: false, error: `${index + 1}번째 글에 파일로 그대로 쓸 수 없는 문자가 있습니다. 이 글을 빼고 저장해 주세요.` };
      total += item.text.length;
      messages.push({ role: item.role, text: item.text });
    }
    if (messages.length === 0) return { ok: false, error: "저장할 글을 하나 이상 골라 주세요." };
    if (messages.length > LIMITS.messages) return { ok: false, error: `글이 너무 많습니다(최대 ${LIMITS.messages.toLocaleString("ko-KR")}개). 일부를 빼고 저장해 주세요.` };
    if (total > LIMITS.totalChars) return { ok: false, error: `사본이 너무 큽니다(최대 ${LIMITS.totalChars.toLocaleString("ko-KR")}자). 일부를 빼고 저장해 주세요.` };
    return { ok: true, snapshot: { title, messages } };
  }

  // The chosen messages (indexes) of a snapshot, in their own order: what is not chosen is never copied.
  function selectMessages(snapshot, indexes) {
    const chosen = new Set(indexes);
    return { title: snapshot.title, messages: snapshot.messages.filter((_, index) => chosen.has(index)).map((m) => ({ role: m.role, text: m.text })) };
  }

  // ---- the file ---------------------------------------------------------------------------------

  function escapeHtml(value) {
    return String(value).replace(/[&<>"'`]/g, (ch) => `&#${ch.charCodeAt(0)};`);
  }

  const STYLE = [
    "body{margin:0;background:#f6f6f4;color:#1c1c1a;font:16px/1.65 'Malgun Gothic','Apple SD Gothic Neo','Noto Sans KR',system-ui,sans-serif}",
    "main{max-width:760px;margin:0 auto;padding:32px 20px 56px}",
    "h1{margin:0 0 4px;font-size:1.5rem;line-height:1.35;overflow-wrap:anywhere}",
    ".note{margin:0 0 24px;color:#6b6b66;font-size:.875rem}",
    "ol{margin:0;padding:0;list-style:none}",
    "li{margin:0 0 14px;padding:12px 16px;border:1px solid #deded9;border-radius:12px;background:#fff}",
    "li.user{background:#eef2f7}",
    ".role{display:block;margin-bottom:4px;color:#6b6b66;font-size:.8125rem}",
    ".text{white-space:pre-wrap;overflow-wrap:anywhere;unicode-bidi:plaintext}",
    "@media (prefers-color-scheme:dark){body{background:#161615;color:#ececea}.note,.role{color:#a3a39d}li{background:#1f1f1e;border-color:#343432}li.user{background:#232a33}}",
  ].join("\n");

  const CSP = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'";

  // A snapshot -> { ok: true, html } (inert: no script, no remote asset, no link, no form; every text escaped), or { ok: false, error }.
  function renderHtml(input) {
    const checked = normalizeSnapshot(input);
    if (!checked.ok || !checked.snapshot) return checked;
    const { title, messages } = checked.snapshot;
    const items = messages.map((m) => `<li class="${m.role}"><span class="role">${escapeHtml(ROLES[m.role])}</span><div class="text" dir="auto">${escapeHtml(m.text)}</div></li>`);
    const html = [
      "<!doctype html>",
      '<html lang="ko">',
      "<head>",
      '<meta charset="utf-8">',
      `<meta http-equiv="Content-Security-Policy" content="${CSP}">`,
      '<meta name="referrer" content="no-referrer">',
      '<meta name="viewport" content="width=device-width, initial-scale=1">',
      '<meta name="color-scheme" content="light dark">',
      `<title>${escapeHtml(title)}</title>`,
      `<style>${STYLE}</style>`,
      "</head>",
      "<body>",
      "<main>",
      `<h1 dir="auto">${escapeHtml(title)}</h1>`,
      '<p class="note">나루에서 저장한 대화 사본입니다. 고른 사용자와 나루의 글만 담겨 있습니다.</p>',
      `<ol>${items.join("\n")}</ol>`,
      "</main>",
      "</body>",
      "</html>",
      "",
    ].join("\n");
    return { ok: true, html };
  }

  // The saved formats: html is the default and the only one the public renderHtml/safeFileName(title) calls ever meant.
  const FORMATS = {
    html: { label: "HTML", ext: "html", mime: "text/html;charset=utf-8", button: "HTML 파일 저장" },
    txt: { label: "텍스트(.txt)", ext: "txt", mime: "text/plain;charset=utf-8", button: "텍스트 파일 저장" },
    md: { label: "마크다운(.md)", ext: "md", mime: "text/markdown;charset=utf-8", button: "마크다운 파일 저장" },
  };
  const DEFAULT_FORMAT = "html";

  // Plain text: the title, then each chosen message under its role label, bodies byte for byte (line breaks kept).
  function renderText(input) {
    const checked = normalizeSnapshot(input);
    if (!checked.ok || !checked.snapshot) return checked;
    const { title, messages } = checked.snapshot;
    const parts = [title, ""];
    for (const m of messages) parts.push(`[${ROLES[m.role]}]`, m.text, "");
    return { ok: true, text: parts.join("\n") };
  }

  // Every ASCII punctuation character of the one-line title is backslash-escaped, so no heading, emphasis, link, autolink,
  // image or inline HTML can be formed from it.
  const mdEscape = (value) => String(value).replace(/[!-/:-@[-`{-~]/g, "\\$&");

  // Markdown: the title as an escaped heading, each body inside a code fence longer than any backtick run in it, so the
  // body is shown as it is and never read as Markdown, HTML or an image.
  function renderMarkdown(input) {
    const checked = normalizeSnapshot(input);
    if (!checked.ok || !checked.snapshot) return checked;
    const { title, messages } = checked.snapshot;
    const parts = [`# ${mdEscape(title)}`, ""];
    for (const m of messages) {
      const longest = (m.text.match(/`+/g) || []).reduce((max, run) => Math.max(max, run.length), 0);
      const fence = "`".repeat(Math.max(3, longest + 1));
      parts.push(`## ${ROLES[m.role]}`, "", `${fence}text`, m.text, fence, "");
    }
    return { ok: true, text: parts.join("\n") };
  }

  // { ok: true, format, content, mime, ext } for "html" (default), "txt" or "md"; { ok: false, error } otherwise.
  function renderTranscript(input, format = DEFAULT_FORMAT) {
    if (!Object.hasOwn(FORMATS, format)) return { ok: false, error: "알 수 없는 저장 형식입니다." };
    const out = format === "html" ? renderHtml(input) : format === "txt" ? renderText(input) : renderMarkdown(input);
    if (!out.ok) return out;
    return { ok: true, format, content: format === "html" ? out.html : out.text, mime: FORMATS[format].mime, ext: FORMATS[format].ext };
  }

  const RESERVED = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])$/i;

  // A file name from the title: no path part, no character Windows refuses, no bidi control, no reserved device name.
  function safeFileName(title, ext = "html") {
    let base = str(title).replace(/[\u0000-\u001f\u007f-\u009f​-‏‪-‮⁦-⁩﻿\\/:*?"<>|]/g, " ").replace(/\s+/g, " ").trim();
    base = Array.from(base).slice(0, 80).join("").replace(/[. ]+$/g, "").replace(/^[. ]+/g, "");
    if (!base || RESERVED.test(base.split(".")[0])) base = FALLBACK_FILE;
    return `${base}.${Object.hasOwn(FORMATS, ext) ? FORMATS[ext].ext : "html"}`;
  }

  // ---- the rows of the conversation ----------------------------------------------------------------

  const rowOffset = (row) => (typeof row.id === "number" ? row.id : typeof row.row_id === "number" ? row.row_id : null);

  // Reads the record from its start, page by page, through the local core. { rows, partial }: partial is true when the record
  // was not read to its end (page limit, a refused page, or the state is ahead of what came) so only a window of it is here.
  async function loadRows(ctrl, id, lastRowId, isCurrent) {
    const rows = /** @type {any[]} */ ([]);
    let after = null;
    let lastId = null;
    let more = true;
    let partial = false;
    for (let page = 0; more && page < LIMITS.pages; page += 1) {
      const command = { type: "ai_session_rows", conversation_id: id, after, limit: LIMITS.pageRows };
      let reply = null;
      try { reply = await (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)); } catch { reply = null; }
      if (!isCurrent()) return null;
      if (!reply || !reply.ok) { partial = true; more = false; break; }
      let advanced = false;
      for (const row of arr(reply.rows).filter(isObj)) {
        const at = rowOffset(row);
        if (at !== null && lastId !== null && at <= lastId) continue;
        rows.push(row);
        if (at !== null) lastId = at;
        advanced = true;
      }
      more = reply.more === true && advanced;
      after = lastId;
    }
    if (more) partial = true;
    if (typeof lastRowId === "number" && (lastId === null || lastId < lastRowId)) partial = true;
    return { rows, partial };
  }

  // ---- the preview panel -------------------------------------------------------------------------

  function el(doc, tag, spec = {}, kids = []) {
    const node = doc.createElement(tag);
    if (spec.cls) node.className = spec.cls;
    if (spec.text !== undefined) node.textContent = spec.text;
    for (const [name, value] of Object.entries(spec.attrs || {})) node.setAttribute(name, value);
    for (const [name, value] of Object.entries(spec.props || {})) node[name] = value;
    for (const kid of kids) node.appendChild(kid);
    return node;
  }

  // opts: { win, target(snap) -> { id, title } | null (the ordinary conversation on the screen, else null), onClose() }.
  // A preview belongs to the conversation (and the record revision) it was made for: leaving it drops the preview.
  function createPanel(doc, ctrl, opts = {}) {
    const win = opts.win || root;
    let state = null; // { id, revision, title, snapshot, turns, partial, selected: Set, boxes: [checkbox], turnBoxes: [{ box, indexes }] }
    let seq = 0;
    let closeDraft = null;
    let shownId = ""; // the conversation the panel was opened for (also while its rows are still being read)

    const closeButton = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "닫기", attrs: { type: "button", "data-role": "conversation-snapshot-close" } });
    const note = el(doc, "p", {
      cls: "shell-files-status",
      text: "저장할 글을 고르세요. 파일은 내 PC에 저장됩니다. 공유 링크를 만들 때는 다음 화면에서 보낼 글과 서버를 확인합니다.",
      attrs: { "data-role": "conversation-snapshot-note" },
    });
    const partialNote = el(doc, "p", {
      cls: "shell-files-status is-error", attrs: { role: "status", "data-role": "conversation-snapshot-partial" },
      text: "이 화면에 불러온 기록 일부만 보입니다. 사본에는 아래 글만 담기고 그 앞이나 뒤의 대화는 빠질 수 있습니다.",
    });
    partialNote.hidden = true;
    const status = el(doc, "p", { cls: "shell-files-status", attrs: { role: "status", "aria-live": "polite", dir: "auto", "data-role": "conversation-snapshot-status" } });
    const title = el(doc, "p", { cls: "shell-files-title", attrs: { dir: "auto", "data-role": "conversation-snapshot-title" } });
    const all = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "모두 선택", attrs: { type: "button", "data-role": "conversation-snapshot-select-all" } });
    const none = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "모두 해제", attrs: { type: "button", "data-role": "conversation-snapshot-select-none" } });
    const count = el(doc, "span", { cls: "shell-files-size", attrs: { "data-role": "conversation-snapshot-count" } });
    const list = el(doc, "ol", { cls: "snapshot-list", attrs: { "aria-label": "사본에 담을 글", "data-role": "conversation-snapshot-list" } });
    const save = el(doc, "button", { cls: "ui-button ui-button--sm", text: "HTML 파일 저장", attrs: { type: "button", "data-role": "conversation-snapshot-save" } });
    const format = el(doc, "select", { cls: "ui-select", attrs: { id: "conversation-snapshot-format", "data-role": "conversation-snapshot-format" } },
      Object.entries(FORMATS).map(([value, spec]) => el(doc, "option", { text: spec.label, attrs: { value }, props: { value } })));
    format.value = DEFAULT_FORMAT;
    const formatLabel = el(doc, "label", { cls: "shell-files-size", text: "저장 형식", attrs: { for: "conversation-snapshot-format" } });
    const currentFormat = () => (Object.hasOwn(FORMATS, format.value) ? format.value : DEFAULT_FORMAT);
    const share = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "공유 링크 만들기…", attrs: { type: "button", "data-role": "conversation-snapshot-share" } });
    const cancel = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "취소", attrs: { type: "button", "data-role": "conversation-snapshot-cancel" } });
    const box = el(doc, "section", { cls: "shell-files shell-snapshot", attrs: { "aria-label": "대화 사본 저장", "data-role": "conversation-snapshot" } }, [
      el(doc, "div", { cls: "shell-files-head" }, [el(doc, "p", { cls: "shell-files-title", text: "대화 사본 저장" }), title, closeButton]),
      note, partialNote, status,
      el(doc, "div", { cls: "shell-files-head" }, [all, none, count]),
      list,
      el(doc, "div", { cls: "shell-files-head" }, [formatLabel, format, save, share, cancel]),
    ]);
    box.hidden = true;

    const say = (text, error) => { status.textContent = text || ""; status.className = `shell-files-status${error ? " is-error" : ""}`; };

    function close(focus) {
      seq += 1;
      if (closeDraft) closeDraft();
      state = null;
      shownId = "";
      format.value = DEFAULT_FORMAT;
      save.textContent = FORMATS[DEFAULT_FORMAT].button;
      box.hidden = true;
      while (list.children.length) list.removeChild(list.children[0]);
      say("");
      partialNote.hidden = true;
      if (focus && typeof opts.onClose === "function") opts.onClose();
    }

    const chosen = () => (state ? [...state.selected].sort((a, b) => a - b) : []);

    // The rule is shown as the choice changes, so a refusal is known before the click.
    function refresh() {
      if (!state) return;
      for (const { box: turnBox, indexes } of state.turnBoxes) {
        const on = indexes.filter((index) => state.selected.has(index)).length;
        turnBox.checked = on === indexes.length;
        turnBox.indeterminate = on > 0 && on < indexes.length;
      }
      state.boxes.forEach((boxEl, index) => { boxEl.checked = state.selected.has(index); });
      const picked = chosen();
      count.textContent = `${picked.length} / ${state.snapshot.messages.length}개 선택`;
      const result = normalizeSnapshot(selectMessages(state.snapshot, picked));
      save.disabled = !result.ok;
      share.disabled = !result.ok;
      say(result.ok ? "" : result.error, !result.ok);
    }

    function paint() {
      while (list.children.length) list.removeChild(list.children[0]);
      state.boxes = [];
      state.turnBoxes = [];
      title.textContent = state.title;
      partialNote.hidden = !state.partial;
      state.turns.forEach((indexes, turnNo) => {
        const turnBox = el(doc, "input", { attrs: { type: "checkbox", "aria-label": `${turnNo + 1}번째 주고받음 전체`, "data-role": "conversation-snapshot-turn-toggle" } });
        turnBox.addEventListener("change", () => {
          for (const index of indexes) { if (turnBox.checked) state.selected.add(index); else state.selected.delete(index); }
          refresh();
        });
        state.turnBoxes.push({ box: turnBox, indexes });
        const messages = indexes.map((index) => {
          const message = state.snapshot.messages[index];
          const boxEl = el(doc, "input", { attrs: { type: "checkbox", "aria-label": `${ROLES[message.role]}의 글 ${index + 1} 포함`, "data-role": "conversation-snapshot-message-toggle" } });
          boxEl.addEventListener("change", () => { if (boxEl.checked) state.selected.add(index); else state.selected.delete(index); refresh(); });
          state.boxes[index] = boxEl;
          return el(doc, "li", { cls: `snapshot-message is-${message.role}`, attrs: { "data-role": "conversation-snapshot-message", "data-snapshot-role": message.role } }, [
            el(doc, "label", { cls: "snapshot-message-label" }, [
              boxEl,
              el(doc, "span", { cls: "snapshot-role", text: ROLES[message.role] }),
              el(doc, "div", { cls: "snapshot-text", text: message.text, attrs: { dir: "auto", "data-role": "conversation-snapshot-text" } }),
            ]),
          ]);
        });
        list.appendChild(el(doc, "li", { cls: "snapshot-turn", attrs: { "data-role": "conversation-snapshot-turn" } }, [
          el(doc, "label", { cls: "snapshot-turn-head" }, [turnBox, el(doc, "span", { text: `주고받음 ${turnNo + 1}` })]),
          el(doc, "ol", { cls: "snapshot-messages" }, messages),
        ]));
      });
      refresh();
    }

    // Opens the preview for the conversation `id` (the one on the screen, ordinary). Reads the record, builds the plain
    // snapshot, shows exactly its text. Nothing is written anywhere.
    async function open(id) {
      const first = typeof opts.target === "function" ? opts.target(ctrl.snapshot()) : null;
      if (!first || first.id !== id) return null;
      const mine = ++seq;
      state = null;
      shownId = id;
      box.hidden = false;
      save.disabled = true;
      share.disabled = true;
      count.textContent = "";
      while (list.children.length) list.removeChild(list.children[0]);
      partialNote.hidden = true;
      title.textContent = "";
      say("대화를 불러오는 중…");
      const session = ctrl.snapshot().ai.session;
      const revision = session && typeof session.transcript_revision === "number" ? session.transcript_revision : 0;
      if (session && (session.status === "running" || session.status === "suspended")) {
        say("대화가 진행 중입니다. 끝난 뒤에 저장해 주세요.", true);
        return null;
      }
      const current = () => {
        if (seq !== mine) return false;
        const now = typeof opts.target === "function" ? opts.target(ctrl.snapshot()) : null;
        return !!now && now.id === id;
      };
      const loaded = await loadRows(ctrl, id, session ? session.last_row_id : null, current);
      if (!current()) { if (seq === mine) close(false); return null; }
      if (!loaded) { say("대화를 불러오지 못했습니다.", true); return null; }
      const built = buildSnapshot({ rows: loaded.rows, title: first.title });
      if (!built.snapshot.messages.length) { say("저장할 사용자·나루의 글이 없습니다.", true); return null; }
      state = {
        id, revision, title: normalizeTitle(built.snapshot.title), snapshot: built.snapshot, turns: built.turns, partial: loaded.partial,
        selected: new Set(built.snapshot.messages.map((_, index) => index)), boxes: [], turnBoxes: [],
      };
      paint();
      return state;
    }
    const normalizeTitle = (value) => str(value).replace(/\s+/g, " ").trim() || DEFAULT_TITLE;

    // The click of the user on 저장. Only a real (trusted) click saves; the preview must still belong to the conversation and
    // the record on the screen. The file is a blob of the chosen messages only.
    function reviewedSelection(event) {
      if (!state) return null;
      if (!event || event.isTrusted !== true) { say("직접 누른 클릭으로만 저장할 수 있습니다.", true); return null; }
      const now = typeof opts.target === "function" ? opts.target(ctrl.snapshot()) : null;
      const session = ctrl.snapshot().ai.session;
      const revision = session && typeof session.transcript_revision === "number" ? session.transcript_revision : 0;
      if (!now || now.id !== state.id || revision !== state.revision) {
        close(false);
        return null;
      }
      const checked = normalizeSnapshot(selectMessages(state.snapshot, chosen()));
      if (!checked.ok) { say(checked.error, true); return null; }
      return checked.snapshot;
    }

    function onSave(event) {
      const snapshot = reviewedSelection(event);
      if (!snapshot) return null;
      const kind = currentFormat();
      const rendered = renderTranscript(snapshot, kind);
      if (!rendered.ok) { say(rendered.error, true); return null; }
      const name = safeFileName(snapshot.title, kind);
      const Blob = win.Blob || r.Blob || (typeof globalThis !== "undefined" ? globalThis.Blob : null);
      const Url = win.URL || r.URL || (typeof globalThis !== "undefined" ? globalThis.URL : null);
      if (typeof Blob !== "function" || !Url || typeof Url.createObjectURL !== "function") { say("이 화면에서는 파일을 저장할 수 없습니다.", true); return null; }
      let href = "";
      try {
        href = Url.createObjectURL(new Blob([rendered.content], { type: rendered.mime }));
        const link = doc.createElement("a");
        link.setAttribute("href", href);
        link.setAttribute("download", name);
        link.setAttribute("rel", "noopener");
        link.hidden = true;
        box.appendChild(link);
        link.click();
        box.removeChild(link);
      } catch {
        say("파일을 저장하지 못했습니다.", true);
        if (href && typeof Url.revokeObjectURL === "function") Url.revokeObjectURL(href);
        return null;
      }
      // The browser has taken the blob by the time the click returned its task; the address is let go a little later.
      if (typeof Url.revokeObjectURL === "function") win.setTimeout(() => Url.revokeObjectURL(href), 10000);
      say(`${snapshot.messages.length}개 글의 파일 저장을 요청했습니다.`, false);
      return kind === "html" ? { name, format: kind, html: rendered.content } : { name, format: kind, text: rendered.content };
    }

    format.addEventListener("change", () => { save.textContent = FORMATS[currentFormat()].button; });

    async function onShare(event) {
      const snapshot = reviewedSelection(event);
      if (!snapshot) return;
      if (closeDraft) closeDraft();
      const current = state;
      try {
        const nonce = Array.from(win.crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, "0")).join("");
        const channel = new win.BroadcastChannel("naru-share-draft-" + nonce);
        const finish = () => {
          win.clearTimeout(timer);
          channel.close();
          win.removeEventListener("pagehide", finish);
          if (closeDraft === finish) closeDraft = null;
        };
        const timer = win.setTimeout(finish, 60000);
        closeDraft = finish;
        win.addEventListener("pagehide", finish, {once:true});
        channel.onmessage = ({data}) => {
          if (data?.type !== "ready") return;
          render(ctrl.snapshot());
          if (state === current) channel.postMessage({type:"draft", snapshot});
          finish();
        };
        await win.chrome.tabs.create({url:win.chrome.runtime.getURL("conversation-share.html") + "#" + nonce});
      } catch {
        if (closeDraft) closeDraft();
        if (state === current) say("공유 화면을 열지 못했습니다. 다시 시도해 주세요.", true);
      }
    }

    share.addEventListener("click", onShare);
    save.addEventListener("click", (event) => onSave(event));
    all.addEventListener("click", () => { if (state) { state.snapshot.messages.forEach((_, index) => state.selected.add(index)); refresh(); } });
    none.addEventListener("click", () => { if (state) { state.selected.clear(); refresh(); } });
    closeButton.addEventListener("click", () => close(true));
    cancel.addEventListener("click", () => close(true));
    box.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || box.hidden) return;
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      close(true);
    });

    // Called with every state: another conversation (or one that is no longer ordinary) takes the preview away.
    function render(snap) {
      if (box.hidden && !state) return;
      const now = typeof opts.target === "function" ? opts.target(snap) : null;
      if (!now || now.id !== (state ? state.id : shownId)) { close(false); return; }
      if (state) {
        const session = snap.ai.session;
        const revision = session && typeof session.transcript_revision === "number" ? session.transcript_revision : 0;
        if (revision !== state.revision) close(false);
      }
    }

    return { el: box, open, close, render, isOpen: () => !box.hidden, state: () => state };
  }

  const api = { LIMITS, ROLES, buildSnapshot, normalizeSnapshot, selectMessages, renderHtml, renderText, renderMarkdown, renderTranscript, FORMATS, escapeHtml, safeFileName, loadRows, createPanel };
  r.NaruConversationSnapshot = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
