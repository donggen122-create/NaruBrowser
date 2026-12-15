// "대화 본문 찾기" of the tasks page: an optional search in the saved record of the user's ordinary conversations, on the
// explicit input of the user. Same rules as "이 대화에서 찾기…" (conversation-search.js), applied to a small page of
// conversations at a time:
//  - nothing is read while the page loads, while the section is open, while the user types or composes (IME); only the 찾기
//    button / Enter (not composing) and 더 찾기 read records;
//  - conversations are read one after the other (conversation-snapshot.js loadRows), at most LIMITS.page for each search or
//    continue; no model, no network, no index and nothing is stored: rows are dropped as soon as one conversation is searched;
//  - only plain user/assistant text is searched (buildSnapshot); routine runs, archived, private, internal (subagent, side chat)
//    conversations and sessions that run or wait are left out;
//  - a new search, closing the section, a hidden page or leaving the page cancels the read that is going on.
// Works as a classic script (global NaruTaskTranscriptSearch) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const snapshotApi = () => r.NaruConversationSnapshot || (nodeRequire ? nodeRequire("./conversation-snapshot.js") : null);
  const searchApi = () => r.NaruConversationSearch || (nodeRequire ? nodeRequire("./conversation-search.js") : null);

  const LIMITS = { page: 8, failedNames: 5 };
  const ROLES = { user: "사용자", assistant: "나루" };
  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const arr = (value) => (Array.isArray(value) ? value : []);

  // Why a conversation of the list is not searched (null: it is). The workspace entry is the proof that it is an ordinary,
  // not archived conversation; a conversation it does not know is left out.
  function reasonOf(snap, item, projects) {
    if (!item || !item.session || typeof item.conversation_id !== "string" || !item.conversation_id) return "other";
    if (item.routine === true) return "routine";
    const ai = snap && snap.ai ? snap.ai : {};
    const conv = arr(ai.workspace && ai.workspace.conversations).find((c) => c && c.id === item.conversation_id);
    if (!conv) return "unknown";
    if (conv.archived === true) return "archived";
    if (conv.private === true || conv.incognito === true || conv.ephemeral === true) return "private";
    if (conv.subagent || conv.routine_run || conv.side_chat_parent_id || (conv.trigger && conv.trigger.type === "sidechat")) return "internal";
    if (projects.length && !projects.includes(item.project_id)) return "scope";
    const session = ai.session && ai.session.id === item.conversation_id ? ai.session : null;
    if (item.status === "running" || item.status === "suspended" || (session && (session.status === "running" || session.status === "suspended"))) return "running";
    return null;
  }

  // The conversations of the list that may be searched, newest first: { list: [{ id, title }], running }.
  function candidates(snap, projects) {
    const items = arr(snap && snap.ai && snap.ai.tasks && snap.ai.tasks.items);
    const stamp = (item) => (typeof item.updated_at_ms === "number" ? item.updated_at_ms : 0);
    const list = [];
    let running = 0;
    for (const item of items.slice().sort((a, b) => stamp(b) - stamp(a))) {
      const why = reasonOf(snap, item, projects);
      if (why === "running") running += 1;
      else if (!why) list.push({ id: item.conversation_id, title: str(item.title) });
    }
    return { list, running };
  }

  function el(doc, tag, spec = {}, kids = []) {
    const node = doc.createElement(tag);
    if (spec.cls) node.className = spec.cls;
    if (spec.text !== undefined) node.textContent = spec.text;
    for (const [name, value] of Object.entries(spec.attrs || {})) node.setAttribute(name, value);
    for (const kid of kids) node.appendChild(kid);
    return node;
  }

  // opts: { win, snapshot() -> state, projects() -> [project id] (none: every project), open(conversationId, source) }.
  function createSearch(doc, ctrl, opts = {}) {
    const Snap = snapshotApi();
    const Find = searchApi();
    const win = opts.win || root;
    const snapshot = () => (typeof opts.snapshot === "function" ? opts.snapshot() : ctrl.snapshot());
    const projectsNow = () => (typeof opts.projects === "function" ? arr(opts.projects()).slice() : []);
    let seq = 0;
    let run = null; // { query, parsed, queue, next, read, hits, partial, failed: [titles], running, gone, scopeKey, working, paused }
    let composing = false;
    let opened = false;

    const toggle = el(doc, "button", { cls: "small-button", text: "대화 본문 찾기", attrs: { type: "button", "aria-expanded": "false", "aria-controls": "task-transcript-search", "data-role": "task-transcript-toggle" } });
    const closeButton = el(doc, "button", { cls: "small-button", text: "닫기", attrs: { type: "button", "data-role": "task-transcript-close" } });
    const note = el(doc, "p", { cls: "muted", attrs: { "data-role": "task-transcript-note" }, text: "내 PC에 저장된 일반 대화의 사용자·나루 글에서 찾습니다. 검색은 이 PC 안에서만 이루어지며 검색어와 결과를 저장하거나 어디로도 보내지 않습니다. 도구·내부 생각·첨부, 루틴 실행, 보관·비공개·내부 대화와 진행 중인 대화는 찾지 않습니다." });
    const scopeNote = el(doc, "p", { cls: "muted", attrs: { "data-role": "task-transcript-scope" } });
    const input = el(doc, "input", { cls: "ui-input task-search", attrs: { type: "text", autocomplete: "off", spellcheck: "false", placeholder: "찾을 말", "aria-label": "대화 본문에서 찾을 말", "data-role": "task-transcript-input" } });
    const go = el(doc, "button", { cls: "small-button", text: "본문 찾기", attrs: { type: "button", "data-role": "task-transcript-go" } });
    const status = el(doc, "p", { cls: "muted", attrs: { role: "status", "aria-live": "polite", dir: "auto", "data-role": "task-transcript-status" } });
    const warn = el(doc, "p", { cls: "notice is-error", attrs: { role: "status", dir: "auto", "data-role": "task-transcript-warning" } });
    warn.hidden = true;
    const results = el(doc, "ul", { cls: "task-list task-transcript-results", attrs: { "aria-label": "본문에서 찾은 대화", "data-role": "task-transcript-results" } });
    const more = el(doc, "button", { cls: "small-button task-more", attrs: { type: "button", "data-role": "task-transcript-more" } });
    more.hidden = true;
    const box = el(doc, "section", { cls: "task-transcript", attrs: { id: "task-transcript-search", "aria-label": "대화 본문 찾기", "data-role": "task-transcript-search" } }, [
      el(doc, "div", { cls: "task-transcript-head" }, [el(doc, "strong", { text: "대화 본문 찾기" }), closeButton]),
      note, scopeNote,
      el(doc, "div", { cls: "task-transcript-form" }, [input, go]),
      status, warn, results, more,
    ]);
    box.hidden = true;

    const say = (text, error) => { status.textContent = text || ""; status.className = error ? "notice is-error" : "muted"; };
    const emptyNode = (node) => { while (node.children.length) node.removeChild(node.children[0]); };
    const hiddenNow = () => { const d = (win && win.document) || doc; return !!d && (d.hidden === true || d.visibilityState === "hidden"); };

    function scopeLabel(snap, projects) {
      if (!projects.length) return "범위: 작업 목록의 모든 프로젝트 대화";
      const names = arr(snap && snap.ai && snap.ai.workspace && snap.ai.workspace.projects).filter((p) => projects.includes(p.id)).map((p) => str(p.name) || "이름 없는 프로젝트");
      return `범위: 위에서 고른 프로젝트(${names.join(", ") || projects.length + "개"})의 대화만`;
    }
    function paintScope() {
      const projects = projectsNow();
      scopeNote.textContent = `${scopeLabel(snapshot(), projects)}. 작업 목록에 올라온 대화 가운데 최근 것부터 한 번에 ${LIMITS.page}개씩 읽습니다.`;
      return projects;
    }

    function clearResults() {
      emptyNode(results);
      more.hidden = true;
      warn.hidden = true;
      warn.textContent = "";
    }

    // Stops what is being read; what was found stays (a hidden page) or goes (close, new search).
    function cancel() { seq += 1; if (run) run.working = false; }

    function close(focus) {
      cancel();
      run = null;
      composing = false;
      opened = false;
      box.hidden = true;
      toggle.setAttribute("aria-expanded", "false");
      clearResults();
      say("");
      input.value = "";
      if (focus && typeof toggle.focus === "function") toggle.focus();
    }

    function open() {
      if (opened) return;
      opened = true;
      run = null;
      box.hidden = false;
      toggle.setAttribute("aria-expanded", "true");
      clearResults();
      say("");
      paintScope();
      if (typeof input.focus === "function") input.focus(); // nothing is read until the user submits
    }

    function excerptNodes(found) {
      const { text, ranges, before, after } = found.excerpt;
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

    function addHit(entry, found) {
      const first = found.results[0];
      const source = first.source;
      const title = entry.title || "(제목 없음)";
      const openButton = el(doc, "button", { cls: "task-open", text: title, attrs: { type: "button", dir: "auto", "data-role": "task-transcript-open" } });
      openButton.setAttribute("aria-label", `${title} · ${source ? "본문에서 보기" : "대화 열기"}`);
      openButton.addEventListener("click", () => {
        if (reasonFor(entry, snapshot(), projectsNow())) {
          say("대화 상태가 바뀌었습니다. 다시 찾아 주세요.", true);
          return null;
        }
        if (typeof opts.open === "function") return opts.open(entry.id, source);
        return null;
      });
      const hit = `${ROLES[first.role]}의 글 · 일치 ${found.results.length}${found.capped ? "+" : ""}개`;
      results.appendChild(el(doc, "li", { cls: "task-row", attrs: { "data-role": "task-transcript-result", "data-conversation-id": entry.id } }, [
        openButton,
        el(doc, "p", { cls: "task-preview task-transcript-excerpt", attrs: { dir: "auto", "data-role": "task-transcript-excerpt" } }, excerptNodes(first)),
        el(doc, "div", { cls: "task-meta" }, [
          el(doc, "span", { cls: "muted", text: hit, attrs: { "data-role": "task-transcript-hit" } }),
          ...(source ? [] : [el(doc, "span", { cls: "muted", text: "이 글의 위치를 확인할 수 없어 대화만 엽니다.", attrs: { "data-role": "task-transcript-no-jump" } })]),
        ]),
      ]));
    }

    function reasonFor(entry, snap, projects) {
      const item = arr(snap && snap.ai && snap.ai.tasks && snap.ai.tasks.items).find((it) => it && it.session && it.conversation_id === entry.id);
      return item ? reasonOf(snap, item, projects) : "unknown";
    }

    // What is known after (part of) a search, said honestly: how far it went, what was left out, what could not be read.
    function report() {
      const total = run.queue.length;
      const left = total - run.next;
      const parts = [`${run.read}개 대화를 읽었고 ${run.hits}개에서 찾았습니다`];
      if (left > 0) parts.push(`후보 ${total}개 중 ${left}개는 아직 읽지 않았습니다`);
      else parts.push(run.hits ? "후보를 모두 읽었습니다" : `후보 ${total}개를 모두 읽었지만 “${run.query}”이(가) 없습니다`);
      say(`${parts.join(". ")}.`, false);
      const lines = [];
      if (run.partial) lines.push(`${run.partial}개 대화는 기록 일부만 읽었습니다(읽는 한도 또는 읽기 오류). 그 앞뒤의 글은 찾지 못할 수 있습니다.`);
      if (run.failed.length) lines.push(`${run.failed.length}개 대화는 읽지 못했습니다${run.failed.length <= LIMITS.failedNames ? `: ${run.failed.map((t) => t || "(제목 없음)").join(", ")}` : ""}.`);
      if (run.running) lines.push(`진행 중이거나 확인을 기다리는 대화 ${run.running}개는 읽지 않았습니다.`);
      if (run.gone) lines.push(`${run.gone}개 대화는 읽기 전에 목록에서 빠지거나 바뀌어 건너뛰었습니다.`);
      warn.hidden = lines.length === 0;
      warn.textContent = lines.join(" ");
      more.hidden = left <= 0;
      more.disabled = false;
      more.textContent = `다음 ${Math.min(LIMITS.page, left)}개 대화 더 찾기 (남은 후보 ${left}개)`;
    }

    // Reads the next page of conversations, one after the other.
    async function step() {
      if (!run || !Snap || !Find) return;
      const mine = ++seq;
      const mineRun = run;
      run.working = true;
      run.paused = false;
      more.disabled = true;
      go.disabled = false;
      const current = () => seq === mine && run === mineRun && !hiddenNow();
      let reads = 0;
      while (reads < LIMITS.page && run.next < run.queue.length) {
        const entry = run.queue[run.next];
        const snap = snapshot();
        const why = reasonFor(entry, snap, run.projects);
        if (why) { if (why === "running") run.running += 1; else run.gone += 1; run.next += 1; continue; }
        say(`대화를 읽는 중… (${run.next + 1}/${run.queue.length}) ${entry.title}`);
        const loaded = await Snap.loadRows(ctrl, entry.id, null, current);
        if (!current()) {
          if (seq === mine && run === mineRun) pause(); // hidden without the event
          return;
        }
        reads += 1;
        run.next += 1;
        run.read += 1;
        if (!loaded || (loaded.partial && loaded.rows.length === 0)) { run.failed.push(entry.title); continue; }
        if (loaded.partial) run.partial += 1;
        const built = Snap.buildSnapshot({ rows: loaded.rows, title: entry.title });
        const found = Find.search(built.snapshot, built.turns, run.parsed, built.sources);
        if (found.results.length) { run.hits += 1; addHit(entry, found); }
      }
      run.working = false;
      report();
    }

    function pause() {
      if (!run || !run.working) return;
      cancel();
      run.paused = true;
      say("페이지가 가려져 검색을 멈췄습니다. 다시 보이면 ‘더 찾기’로 이어서 찾을 수 있습니다.", true);
      more.hidden = run.next >= run.queue.length;
      more.disabled = false;
      more.textContent = `이어서 찾기 (남은 후보 ${run.queue.length - run.next}개)`;
    }

    // Only on the explicit input of the user: the 찾기 button or Enter that is not an IME choice.
    async function search() {
      if (!opened || !Snap || !Find) return null;
      const parsed = Find.parseQuery(input.value);
      if (!parsed.ok) { say(parsed.error, true); return null; }
      cancel();
      clearResults();
      const projects = paintScope();
      const snap = snapshot();
      const { list, running } = candidates(snap, projects);
      run = { query: parsed.query, parsed, projects, queue: list, next: 0, read: 0, hits: 0, partial: 0, failed: [], running, gone: 0, scopeKey: JSON.stringify(projects), working: false, paused: false };
      if (!list.length) {
        say(running ? "찾을 수 있는 대화가 없습니다. 진행 중인 대화는 끝난 뒤에 찾을 수 있습니다." : "이 범위에는 찾을 수 있는 일반 대화가 없습니다.", true);
        return null;
      }
      await step();
      return run;
    }

    function onKey(event) {
      if (event.key !== "Enter" || composing || event.isComposing || event.keyCode === 229) return; // Enter of an IME belongs to the IME
      if (typeof event.preventDefault === "function") event.preventDefault();
      search();
    }
    function onEscape(event) {
      if (event.key !== "Escape" || box.hidden || event.isComposing || event.keyCode === 229) return;
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      close(true);
    }

    toggle.addEventListener("click", () => { if (opened) close(true); else open(); });
    closeButton.addEventListener("click", () => close(true));
    input.addEventListener("compositionstart", () => { composing = true; });
    input.addEventListener("compositionend", () => { composing = false; });
    input.addEventListener("keydown", onKey);
    go.addEventListener("click", () => search());
    more.addEventListener("click", () => step());
    box.addEventListener("keydown", onEscape);
    if (typeof doc.addEventListener === "function") doc.addEventListener("visibilitychange", () => { if (hiddenNow()) pause(); });
    if (win && typeof win.addEventListener === "function") win.addEventListener("pagehide", () => close(false));

    // Called with every state of the page. Another scope takes the results away; so does a list that is no longer there.
    function render(snap, available = true) {
      if (!opened) return;
      if (!available) { close(false); return; }
      const projects = projectsNow();
      if (run && JSON.stringify(projects) !== run.scopeKey) {
        cancel();
        run = null;
        clearResults();
        say("프로젝트 범위가 바뀌어 이전 결과를 지웠습니다. 다시 찾아 주세요.", true);
      }
      paintScope();
    }

    return { toggle, el: box, open, close, render, search, isOpen: () => opened, state: () => run };
  }

  const api = { LIMITS, reasonOf, candidates, createSearch };
  r.NaruTaskTranscriptSearch = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
