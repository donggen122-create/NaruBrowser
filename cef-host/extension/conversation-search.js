// "이 대화에서 찾기…": a search in the saved record of ONE ordinary conversation, on the explicit input of the user.
// It reads the record exactly as "대화 사본 저장…" does (conversation-snapshot.js: loadRows + buildSnapshot), so only the plain
// visible text of the user's messages and of the answers of the assistant is searched; never tools, system rows, thinking, raw
// JSON, attachments, paths or hidden context. Nothing is sent anywhere, nothing is indexed or kept after the panel closes.
// The result numbers are the order of the messages in this search (the saved record), not a row of the transcript on the screen.
// Works as a classic script (global NaruConversationSearch) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const snapshotApi = () => r.NaruConversationSnapshot || (nodeRequire ? nodeRequire("./conversation-snapshot.js") : null);

  const LIMITS = { query: 200, terms: 8, results: 200, before: 40, after: 120, marks: 24 };
  const ROLES = { user: "사용자", assistant: "나루" };

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);

  // Lower case that keeps every index of the text: a character whose lower case has another length stays as it is.
  function fold(text) {
    let out = "";
    for (const ch of text) { const low = ch.toLowerCase(); out += low.length === ch.length ? low : ch; }
    return out;
  }

  // The words of the user (NFC, as an IME writes them) -> { ok, terms } of folded words that must all be in a message.
  function parseQuery(raw) {
    const clean = str(raw).normalize("NFC").replace(/\s+/g, " ").trim();
    if (!clean) return { ok: false, error: "찾을 말을 입력해 주세요." };
    if (clean.length > LIMITS.query) return { ok: false, error: `찾을 말이 너무 깁니다(최대 ${LIMITS.query}자).` };
    const terms = [...new Set(fold(clean).split(" "))];
    if (terms.length > LIMITS.terms) return { ok: false, error: `찾을 말은 ${LIMITS.terms}개 단어까지 쓸 수 있습니다.` };
    return { ok: true, query: clean, terms };
  }

  // The folded words found in folded[from, to) as merged [start, end) ranges (relative to `from`).
  function markRanges(folded, terms, from, to) {
    const found = [];
    const piece = folded.slice(from, to);
    for (const term of terms) {
      for (let at = piece.indexOf(term); at !== -1 && found.length < LIMITS.marks * 4; at = piece.indexOf(term, at + term.length)) found.push([at, at + term.length]);
    }
    found.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
    const merged = [];
    for (const range of found) {
      const last = merged[merged.length - 1];
      if (last && range[0] <= last[1]) last[1] = Math.max(last[1], range[1]); else merged.push([range[0], range[1]]);
    }
    return merged.slice(0, LIMITS.marks);
  }

  // A short piece of the text around the first word found: { text, ranges, before, after }. Line breaks become spaces one for
  // one, so the ranges stay valid; a surrogate pair is never cut.
  function excerptOf(text, folded, terms, firstAt) {
    let start = Math.max(0, firstAt - LIMITS.before);
    let end = Math.min(text.length, firstAt + LIMITS.after);
    if (start > 0 && /[\udc00-\udfff]/.test(text[start])) start -= 1;
    if (end < text.length && /[\ud800-\udbff]/.test(text[end - 1])) end += 1;
    return {
      text: text.slice(start, end).replace(/\s/g, " "),
      ranges: markRanges(folded, terms, start, end),
      before: start > 0,
      after: end < text.length,
    };
  }

  // snapshot { messages } + turns ([[message index]]) + a parsed query -> { results, capped }. A message matches when every
  // word is in it (case-insensitive). At most LIMITS.results messages are returned, in the order of the record.
  function search(snapshot, turns, parsed, sources = []) {
    const turnOf = new Map();
    (Array.isArray(turns) ? turns : []).forEach((indexes, turnNo) => { for (const index of indexes) turnOf.set(index, turnNo + 1); });
    const total = snapshot.messages.length;
    const results = [];
    let capped = false;
    for (const [index, message] of snapshot.messages.entries()) {
      const folded = fold(message.text);
      let first = Infinity;
      let all = true;
      for (const term of parsed.terms) {
        const at = folded.indexOf(term);
        if (at === -1) { all = false; break; }
        first = Math.min(first, at);
      }
      if (!all) continue;
      if (results.length >= LIMITS.results) { capped = true; break; }
      results.push({ index, role: message.role, turn: turnOf.get(index) || 0, position: index + 1, total, text: message.text, excerpt: excerptOf(message.text, folded, parsed.terms, first), source: sources[index] || null });
    }
    return { results, capped };
  }

  function el(doc, tag, spec = {}, kids = []) {
    const node = doc.createElement(tag);
    if (spec.cls) node.className = spec.cls;
    if (spec.text !== undefined) node.textContent = spec.text;
    for (const [name, value] of Object.entries(spec.attrs || {})) node.setAttribute(name, value);
    for (const kid of kids) node.appendChild(kid);
    return node;
  }

  // opts: { win, target(snap) -> { id, title } | null, busy(snap), onClose(), onJump(target) }.
  // The panel belongs to the conversation (and the record revision) it was opened for.
  function createPanel(doc, ctrl, opts = {}) {
    const Snap = snapshotApi();
    let seq = 0;
    let shownId = "";
    let cache = null; // The record read for this panel, never kept after it closes.
    let baseRevision = 0;
    let view = null; // { query, results, capped, active }
    let composing = false;

    const target = (snap) => (typeof opts.target === "function" ? opts.target(snap) : null);
    const revisionOf = (snap) => { const session = snap.ai.session; return session && typeof session.transcript_revision === "number" ? session.transcript_revision : 0; };

    const closeButton = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "닫기", attrs: { type: "button", "data-role": "conversation-search-close" } });
    const title = el(doc, "p", { cls: "shell-files-title", attrs: { dir: "auto", "data-role": "conversation-search-title" } });
    const note = el(doc, "p", {
      cls: "shell-files-status", attrs: { "data-role": "conversation-search-note" },
      text: "저장된 대화 기록에서 사용자와 나루의 글만 찾습니다. 지금 진행 중인 내용은 아직 저장되지 않았을 수 있고, 도구·내부 생각·첨부·숨은 내용은 찾지 않습니다. 번호는 이 검색 안의 글 순서이며 화면 대화의 위치와 다를 수 있습니다.",
    });
    const partialNote = el(doc, "p", { cls: "shell-files-status is-error", attrs: { role: "status", "data-role": "conversation-search-partial" } });
    partialNote.hidden = true;
    const input = el(doc, "input", { cls: "ui-input shell-search-input", attrs: { type: "text", autocomplete: "off", spellcheck: "false", "aria-label": "이 대화에서 찾을 말", placeholder: "찾을 말", "data-role": "conversation-search-input" } });
    const go = el(doc, "button", { cls: "ui-button ui-button--sm", text: "찾기", attrs: { type: "button", "data-role": "conversation-search-go" } });
    const status = el(doc, "p", { cls: "shell-files-status", attrs: { role: "status", "aria-live": "polite", dir: "auto", "data-role": "conversation-search-status" } });
    const prev = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "이전 결과", attrs: { type: "button", "data-role": "conversation-search-prev" } });
    const next = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "다음 결과", attrs: { type: "button", "data-role": "conversation-search-next" } });
    const position = el(doc, "span", { cls: "shell-files-size", attrs: { "data-role": "conversation-search-position" } });
    const list = el(doc, "ol", { cls: "search-results", attrs: { "aria-label": "찾은 글", "data-role": "conversation-search-results" } });
    const fullMeta = el(doc, "p", { cls: "shell-files-title", attrs: { "data-role": "conversation-search-full-meta" } });
    const fullText = el(doc, "div", { cls: "search-full-text", attrs: { dir: "auto", tabindex: "0", "data-role": "conversation-search-full" } });
    const jump = el(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "본문에서 보기", attrs: { type: "button", "data-role": "conversation-search-jump" } });
    const noJump = el(doc, "p", { cls: "shell-files-status", text: "이 글은 대화 본문에서 바로 열 수 없습니다.", attrs: { "data-role": "conversation-search-no-jump" } });
    const full = el(doc, "section", { cls: "search-full", attrs: { "aria-label": "찾은 글 전체", "data-role": "conversation-search-detail" } }, [
      el(doc, "div", { cls: "shell-files-head" }, [fullMeta, jump]),
      noJump, fullText,
    ]);
    full.hidden = true;
    const box = el(doc, "section", { cls: "shell-files shell-transcript-search", attrs: { "aria-label": "이 대화에서 찾기", "data-role": "conversation-search" } }, [
      el(doc, "div", { cls: "shell-files-head" }, [el(doc, "p", { cls: "shell-files-title", text: "이 대화에서 찾기" }), title, closeButton]),
      note, partialNote,
      el(doc, "div", { cls: "shell-files-head" }, [input, go]),
      status,
      el(doc, "div", { cls: "shell-files-head" }, [prev, next, position]),
      list, full,
    ]);
    box.hidden = true;
    prev.disabled = true;
    next.disabled = true;

    const say = (text, error) => { status.textContent = text || ""; status.className = `shell-files-status${error ? " is-error" : ""}`; };
    const empty = (node) => { while (node.children.length) node.removeChild(node.children[0]); };

    function clearResults() {
      view = null;
      empty(list);
      full.hidden = true;
      fullText.textContent = "";
      fullMeta.textContent = "";
      position.textContent = "";
      prev.disabled = true;
      next.disabled = true;
    }

    function close(focus) {
      seq += 1;
      cache = null;
      shownId = "";
      composing = false;
      box.hidden = true;
      clearResults();
      say("");
      partialNote.hidden = true;
      input.value = "";
      if (focus && typeof opts.onClose === "function") opts.onClose();
    }

    const placeOf = (r) => `${r.position}번째 글 / 전체 ${r.total}개${r.turn ? ` · 주고받음 ${r.turn}` : ""}`;

    function excerptNodes(r) {
      const { text, ranges, before, after } = r.excerpt;
      const nodes = [];
      if (before) nodes.push(doc.createTextNode("…"));
      let at = 0;
      for (const [from, to] of ranges) {
        if (from > at) nodes.push(doc.createTextNode(text.slice(at, from)));
        nodes.push(el(doc, "mark", { text: text.slice(from, to) }));
        at = to;
      }
      if (at < text.length) nodes.push(doc.createTextNode(text.slice(at)));
      if (after) nodes.push(doc.createTextNode("…"));
      return nodes;
    }

    function select(index, scroll) {
      if (!view || !view.results.length) return;
      const n = view.results.length;
      view.active = ((index % n) + n) % n;
      const r = view.results[view.active];
      view.buttons.forEach((button, i) => {
        if (i === view.active) button.setAttribute("aria-current", "true"); else button.removeAttribute("aria-current");
      });
      position.textContent = `${view.active + 1} / ${n}${view.capped ? "+" : ""}`;
      fullMeta.textContent = `${ROLES[r.role]} · ${placeOf(r)}`;
      fullText.textContent = r.text;
      fullText.scrollTop = 0;
      jump.hidden = !r.source || typeof opts.onJump !== "function";
      noJump.hidden = !jump.hidden;
      full.hidden = false;
      if (scroll && typeof view.buttons[view.active].scrollIntoView === "function") view.buttons[view.active].scrollIntoView({ block: "nearest" });
    }

    function paint(found, query) {
      empty(list);
      view = { query, results: found.results, capped: found.capped, active: 0, buttons: /** @type {any[]} */ ([]) };
      for (const [i, r] of found.results.entries()) {
        const button = el(doc, "button", {
          cls: "search-result", attrs: { type: "button", dir: "auto", "data-role": "conversation-search-result", "data-search-role": r.role, "data-search-index": String(r.index), "aria-label": `${i + 1}번째 결과, ${ROLES[r.role]}, ${placeOf(r)}` },
        }, [
          el(doc, "span", { cls: "snapshot-role", text: `${ROLES[r.role]} · ${r.position}번째` }),
          el(doc, "span", { cls: "search-excerpt", attrs: { "data-role": "conversation-search-excerpt" } }, excerptNodes(r)),
        ]);
        button.addEventListener("click", () => select(i, false));
        view.buttons.push(button);
        list.appendChild(el(doc, "li", {}, [button]));
      }
      const many = found.results.length > 1;
      prev.disabled = !many;
      next.disabled = !many;
      if (found.results.length) select(0, false);
    }

    // Runs on the explicit input of the user only (the 찾기 button or Enter), never while typing or composing.
    async function run() {
      if (box.hidden || !Snap) return null;
      const parsed = parseQuery(input.value);
      if (!parsed.ok) { say(parsed.error, true); return null; }
      const snap = ctrl.snapshot();
      const now = target(snap);
      if (!now || now.id !== shownId) { close(false); return null; }
      clearResults();
      if (typeof opts.busy === "function" && opts.busy(snap)) { say("대화가 진행 중입니다. 끝난 뒤에 찾아 주세요.", true); return null; }
      const id = shownId;
      const mine = ++seq;
      const revision = revisionOf(snap);
      const current = () => {
        if (seq !== mine) return false;
        const at = target(ctrl.snapshot());
        return !!at && at.id === id;
      };
      if (!cache || cache.id !== id || cache.revision !== revision) {
        cache = null;
        say("저장된 대화를 불러오는 중…");
        const session = snap.ai.session;
        const loaded = await Snap.loadRows(ctrl, id, session ? session.last_row_id : null, current);
        if (!current()) { if (seq === mine) close(false); return null; }
        if (!loaded) { say("대화를 불러오지 못했습니다.", true); return null; }
        if (revisionOf(ctrl.snapshot()) !== revision) { say("대화가 바뀌었습니다. 다시 찾아 주세요.", true); return null; }
        const built = Snap.buildSnapshot({ rows: loaded.rows, title: now.title });
        cache = { id, revision, ...built, partial: loaded.partial };
        baseRevision = revision;
      }
      partialNote.hidden = !cache.partial;
      partialNote.textContent = cache.partial
        ? `이 화면에 불러온 기록 일부만 검색했습니다(한 번에 ${Snap.LIMITS.pageRows}행씩 최대 ${Snap.LIMITS.pages}쪽, ${Snap.LIMITS.pageRows * Snap.LIMITS.pages}행까지 읽습니다). 그 앞이나 뒤의 글은 찾지 못할 수 있습니다.`
        : "";
      if (!cache.snapshot.messages.length) { say("찾을 사용자·나루의 글이 없습니다.", true); return null; }
      const found = search(cache.snapshot, cache.turns, parsed, cache.sources);
      paint(found, parsed.query);
      if (!found.results.length) { say(`저장된 글 ${cache.snapshot.messages.length}개에서 “${parsed.query}”을(를) 찾지 못했습니다.`, false); return null; }
      say(found.capped ? `처음 ${found.results.length}개 글까지만 보여 줍니다. 찾는 말을 더 구체적으로 써 보세요.` : `${found.results.length}개 글에서 찾았습니다.`, false);
      return found;
    }

    // Enter again on the same words goes on to the next result (Shift+Enter: the previous one).
    function onKey(event) {
      if (event.key !== "Enter" || composing || event.isComposing || event.keyCode === 229) return;
      if (typeof event.preventDefault === "function") event.preventDefault();
      const parsed = parseQuery(input.value);
      if (view && parsed.ok && parsed.query === view.query && view.results.length) { select(view.active + (event.shiftKey ? -1 : 1), true); return; }
      run();
    }

    // Opens the panel for the conversation `id` (the one on the screen, ordinary). Reads nothing until the first search.
    function open(id) {
      const snap = ctrl.snapshot();
      const now = target(snap);
      if (!now || now.id !== id) return null;
      seq += 1;
      cache = null;
      shownId = id;
      baseRevision = revisionOf(snap);
      clearResults();
      say("");
      partialNote.hidden = true;
      input.value = "";
      title.textContent = now.title;
      box.hidden = false;
      input.focus();
      return true;
    }

    input.addEventListener("compositionstart", () => { composing = true; });
    input.addEventListener("compositionend", () => { composing = false; });
    input.addEventListener("keydown", onKey);
    go.addEventListener("click", () => run());
    next.addEventListener("click", () => select((view ? view.active : 0) + 1, true));
    prev.addEventListener("click", () => select((view ? view.active : 0) - 1, true));
    jump.addEventListener("click", () => {
      const source = view?.results[view.active]?.source;
      if (!source || jump.hidden) return;
      const snap = ctrl.snapshot();
      if (target(snap)?.id !== shownId || revisionOf(snap) !== baseRevision) { render(snap); return; }
      const destination = { conversationId: shownId, ...source };
      close(false);
      opts.onJump(destination);
    });
    closeButton.addEventListener("click", () => close(true));
    box.addEventListener("keydown", (event) => {
      if (event.key !== "Escape" || box.hidden || event.isComposing || event.keyCode === 229) return; // Escape of an IME belongs to the IME
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      close(true);
    });

    // Called with every state: another conversation takes the panel away; a changed record takes the results away.
    function render(snap) {
      if (box.hidden) return;
      const now = target(snap);
      if (!now || now.id !== shownId) { close(false); return; }
      const revision = revisionOf(snap);
      if (revision !== baseRevision) {
        seq += 1;
        cache = null;
        baseRevision = revision;
        clearResults();
        partialNote.hidden = true;
        say("대화가 바뀌어 이전 결과를 지웠습니다. 다시 찾아 주세요.", true);
      }
    }

    return { el: box, open, close, render, run, isOpen: () => !box.hidden };
  }

  const api = { LIMITS, ROLES, parseQuery, search, createPanel };
  r.NaruConversationSearch = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
