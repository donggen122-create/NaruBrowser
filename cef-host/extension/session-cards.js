// Permission mode and final-confirmation choices of the composer, waiting cards (approval, action
// confirmation, question) and the "접근 권한" settings section for the v1 agent runtime
// (docs/CEF_R4_PERMISSIONS.md 1-6, 8; docs/CEF_UI_OVERHAUL.md 6.1, 6.5).
// Every dynamic string goes through textContent / setAttribute.
// Works as a classic script (global NaruSessionCards) and as a CommonJS module (node tests).
/** @param {any} root */
(function (root) {
  "use strict";

  const FINAL_CONFIRM_KEY = "naru.final-confirm"; // last final-confirm choice, remembered per browser profile
  const PERMISSION_MODES = [
    { value: "read-only", label: "읽기 전용", description: "이 작업의 폴더 안에서만 일하고 다른 폴더에는 접근하지 않습니다" },
    { value: "guard", label: "가드", description: "문서, 다운로드, 이 작업의 폴더에서 일하고 다른 폴더에 접근하기 전에 묻습니다" },
    { value: "full-access", label: "전체 접근", description: "이 컴퓨터 어디든 읽고 쓸 수 있습니다" },
  ];
  const FINAL_CHOICES = [
    { value: "ask", final: true, label: "먼저 묻기", tip: "보내기, 결제, 삭제, 제출 같은 행동 전에 묻습니다" },
    { value: "skip", final: false, label: "확인 건너뛰기", tip: "확인을 묻지 않고 진행합니다" },
  ];
  const FULL_ACCESS = { title: "전체 접근을 켤까요?", text: "나루가 이 컴퓨터 어디서든 파일을 만들고 고치는 것을 묻지 않고 허용합니다.", confirm: "켜기", cancel: "취소" };
  // What Enter does with a message sent while a run goes on (ai.agent_settings.follow_up_behavior); Ctrl+Enter always steers.
  const FOLLOW_UPS = [
    { value: "queue", label: "대기열" },
    { value: "steer", label: "끼워 넣기" },
  ];
  const FOLLOW_UP_NOTE = "응답 중에 보낸 메시지를 차례로 보낼지, 진행 중인 실행에 끼워 넣을지 정합니다. Ctrl+Enter는 항상 끼워 넣습니다.";
  // A run that was going on when the app closed (docs/CEF_R9_SESSIONS.md 5).
  const RESUME_NOTE = "실행 중에 앱을 닫았다가 하루 안에 다시 열면 그 실행을 스스로 이어 갑니다. 끄면 중단된 채로 남고, 직접 이어서 할 수 있습니다.";
  // Which notices are made (docs/CEF_R11_TASKS.md 2); every one is on until it is turned off.
  const NOTICES = [
    { field: "notify_needs_attention", label: "승인·질문·확인을 기다릴 때 알립니다" },
    { field: "notify_task_completions", label: "작업이 끝나면 알립니다" },
    { field: "notify_routine_completions", label: "루틴 실행이 끝나면 알립니다" },
    { field: "completion_sound", label: "끝났다는 알림에 소리를 냅니다" },
  ];
  const NOTICE_NOTE = "나루를 보고 있지 않을 때 Windows 알림으로 알립니다. 루틴은 그 루틴의 알림도 켜져 있어야 알립니다.";
  const QUEUE_CLEAR = { title: "메시지를 보낼까요?", clear: "대기열 비우기", keep: "메시지 보내기", cancel: "취소" };
  const TOOL_ACTIONS = [
    { value: "allow", label: "확인 없이 실행" },
    { value: "ask", label: "실행 전에 묻기" },
    { value: "deny", label: "막기" },
  ];
  const TOOL_HINT = "도구 이름 또는 글롭. 예: read_file, mcp__*";
  const DRAFT_NOTE = "쓰던 글은 보관했다가 이 카드가 닫히면 돌려놓습니다.";
  // How long an approval or confirmation card that has just appeared takes no "allow" and no "confirm".
  const GUARD_MS = 600;
  const SUSPENSION_KINDS = ["approval", "action-confirmation", "ask-user-question"];

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const arr = (value) => (Array.isArray(value) ? value : []);
  const isObj = (value) => !!value && typeof value === "object" && !Array.isArray(value);
  const modeInfo = (value) => PERMISSION_MODES.find((mode) => mode.value === value) || null;
  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const model = () => r.NaruSessionModel || (nodeRequire ? nodeRequire("./session-model.js") : null);
  const draftPreview = () => r.NaruDraft || (nodeRequire ? nodeRequire("./draft-preview.js") : null);
  const sessionView = () => r.NaruSessionView || (nodeRequire ? nodeRequire("./session-view.js") : null);
  // Tool button, menu button and request-line helpers (composer-tools.js), the menu (ui-menu.js).
  const tools = () => r.NaruComposerTools || (nodeRequire ? nodeRequire("./composer-tools.js") : null);
  const menus = () => r.NaruMenu || (nodeRequire ? nodeRequire("./ui-menu.js") : null);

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
  function clear(el) { while (el.children.length) el.removeChild(el.children[el.children.length - 1]); }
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
  // A field that takes typed text: its keys are its own.
  function isTextField(el) {
    const tag = String((el && el.tagName) || "").toUpperCase();
    if (tag === "TEXTAREA" || tag === "SELECT") return true;
    if (tag === "INPUT") {
      const type = String((typeof el.getAttribute === "function" && el.getAttribute("type")) || "text").toLowerCase();
      return !["checkbox", "radio", "button", "submit", "reset", "range", "color", "file"].includes(type);
    }
    return !!el && el.isContentEditable === true;
  }

  // ---- last final-confirm choice (a browser convenience; never throws) ----------------------------

  function readFinalConfirm(win) {
    try {
      const value = win && win.localStorage ? win.localStorage.getItem(FINAL_CONFIRM_KEY) : null;
      return value === "1" ? true : value === "0" ? false : null;
    } catch { return null; }
  }
  function writeFinalConfirm(win, value) {
    try { if (win && win.localStorage) win.localStorage.setItem(FINAL_CONFIRM_KEY, value ? "1" : "0"); } catch { /* storage unavailable: the choice is just not remembered */ }
  }

  // Query strings (?) and fragments (#) often carry sensitive credentials, session tokens or PII.
  // Mask them into ?*** and #*** so they can never leak into the approval UI.
  function maskUrl(rawUrl) {
    if (typeof rawUrl !== "string" || !rawUrl) return "";
    const qIdx = rawUrl.indexOf("?");
    const fIdx = rawUrl.indexOf("#");
    if (qIdx === -1 && fIdx === -1) return rawUrl;
    if (qIdx !== -1 && (fIdx === -1 || qIdx < fIdx)) {
      const base = rawUrl.slice(0, qIdx);
      const after = fIdx !== -1 ? "?***#***" : "?***";
      return base + after;
    }
    if (fIdx !== -1) {
      const base = rawUrl.slice(0, fIdx);
      return base + "#***";
    }
    return rawUrl;
  }

  // ---- suspension state -----------------------------------------------------------------------------

  // The waiting request of a v1 session state in a checked shape, or null.
  function normalizeSuspension(session) {
    const M = model();
    const raw = M ? M.activeSuspension(session) : null;
    if (!raw) return null;
    const id = str(raw.id);
    const kind = str(raw.kind);
    if (kind === "approval") {
      const request = isObj(raw.request) ? raw.request : {};
      const subagent = isObj(request.subagent) ? request.subagent : null;
      const rawExpires = typeof raw.expires_at_ms === "number" ? raw.expires_at_ms : (typeof raw.expiresAtMs === "number" ? raw.expiresAtMs : null);
      const expiresAtMs = typeof rawExpires === "number" && Number.isFinite(rawExpires) ? rawExpires : null;
      return { id, kind, toolCallId: str(raw.tool_call_id), canAllow: raw.can_allow !== false, canRemember: !subagent && raw.can_remember === true && raw.can_allow !== false, request, expiresAtMs };
    }
    if (kind === "action-confirmation") {
      return { id, kind, toolCallId: str(raw.tool_call_id), title: str(raw.title), message: str(raw.message), artifact: isObj(raw.artifact) ? raw.artifact : null };
    }
    const questions = arr(raw.questions).filter(isObj).map((q) => ({
      question: str(q.question),
      header: str(q.header) || str(q.question).slice(0, 30),
      multiple: q.multiple === true,
      options: arr(q.options).filter(isObj).map((o) => ({ label: str(o.label), description: str(o.description) })),
    }));
    return questions.length ? { id, kind, toolCallId: str(raw.tool_call_id), questions } : null;
  }

  // ---- full access confirmation (shared by the mode menu and the settings section) ----------------

  // `ui`: drawn with the buttons of ui.css (the composer and the settings page); without it, with the old ones.
  function fullAccessDialog(doc, { onConfirm, onCancel, ui = false }) {
    const title = h(doc, "h3", { cls: "perm-dialog-title", text: FULL_ACCESS.title, attrs: { id: "perm-dialog-title" } });
    const text = h(doc, "p", { cls: "perm-dialog-text", text: FULL_ACCESS.text, attrs: { id: "perm-dialog-text" } });
    const cancel = h(doc, "button", { cls: ui ? "ui-button ui-button--outline" : "small-button", text: FULL_ACCESS.cancel, attrs: { type: "button", "data-role": "perm-dialog-cancel" } });
    const confirm = h(doc, "button", { cls: ui ? "ui-button is-danger perm-danger" : "small-button is-danger perm-danger", text: FULL_ACCESS.confirm, attrs: { type: "button", "data-role": "perm-dialog-confirm" } });
    const box = h(doc, "div", { cls: "perm-dialog", attrs: { role: "dialog", "aria-modal": "true", "aria-labelledby": "perm-dialog-title", "aria-describedby": "perm-dialog-text", "data-role": "perm-dialog" } },
      [title, text, h(doc, "div", { cls: ui ? "ui-card-actions" : "row-actions" }, [cancel, confirm])]);
    const el = h(doc, "div", { cls: "perm-dialog-backdrop", attrs: { "data-role": "perm-dialog-backdrop" } }, [box]);
    el.hidden = true;
    let returnTo = null;
    const close = () => { el.hidden = true; const back = returnTo; returnTo = null; if (back && typeof back.focus === "function") back.focus(); };
    cancel.addEventListener("click", () => { close(); if (onCancel) onCancel(); });
    confirm.addEventListener("click", () => { close(); onConfirm(); });
    box.addEventListener("keydown", (event) => {
      if (event.key === "Escape") { stop(event); close(); if (onCancel) onCancel(); return; }
      if (event.key === "Tab") { stop(event); (doc.activeElement === cancel ? confirm : cancel).focus(); } // two buttons: the focus stays inside
    });
    return { el, open(from) { returnTo = from || null; el.hidden = false; cancel.focus(); }, isOpen: () => !el.hidden, close };
  }

  // ---- a new message while the queue is paused (composer) ------------------------------------------------

  // ask(from, count) -> Promise: "clear" (send and clear the waiting messages), "keep" (send, keep them) or null (cancel,
  // nothing is sent). The focus starts on 취소 and a key held down does not press a button; Escape cancels.
  function createQueueClearDialog(doc) {
    const title = h(doc, "h3", { cls: "perm-dialog-title", text: QUEUE_CLEAR.title, attrs: { id: "queue-dialog-title" } });
    const text = h(doc, "p", { cls: "perm-dialog-text", attrs: { id: "queue-dialog-text", "data-role": "queue-dialog-text" } });
    const cancel = h(doc, "button", { cls: "ui-button ui-button--outline", text: QUEUE_CLEAR.cancel, attrs: { type: "button", "data-role": "queue-dialog-cancel" } });
    const keep = h(doc, "button", { cls: "ui-button ui-button--outline", text: QUEUE_CLEAR.keep, attrs: { type: "button", "data-role": "queue-dialog-keep" } });
    const clear = h(doc, "button", { cls: "ui-button is-danger perm-danger", text: QUEUE_CLEAR.clear, attrs: { type: "button", "data-role": "queue-dialog-clear" } });
    const buttons = [cancel, keep, clear];
    const box = h(doc, "div", { cls: "perm-dialog", attrs: { role: "dialog", "aria-modal": "true", "aria-labelledby": "queue-dialog-title", "aria-describedby": "queue-dialog-text", "data-role": "queue-dialog" } },
      [title, text, h(doc, "div", { cls: "ui-card-actions" }, buttons)]);
    const el = h(doc, "div", { cls: "perm-dialog-backdrop", attrs: { "data-role": "queue-dialog-backdrop" } }, [box]);
    el.hidden = true;
    let returnTo = null;
    let settle = null;
    const finish = (value) => {
      el.hidden = true;
      const back = returnTo;
      returnTo = null;
      const done = settle;
      settle = null;
      if (back && typeof back.focus === "function") back.focus();
      if (done) done(value);
    };
    cancel.addEventListener("click", () => finish(null));
    keep.addEventListener("click", () => finish("keep"));
    clear.addEventListener("click", () => finish("clear"));
    el.addEventListener("click", (event) => { if (event.target === el) finish(null); });
    box.addEventListener("keydown", (event) => {
      if (event.key === "Escape") { stop(event); finish(null); return; }
      if (event.key === "Tab") {
        stop(event);
        const at = buttons.indexOf(doc.activeElement);
        buttons[(at + (event.shiftKey ? buttons.length - 1 : 1)) % buttons.length].focus(); // the focus stays inside
        return;
      }
      if ((event.key === "Enter" || event.key === " ") && event.repeat) stop(event); // a held key presses nothing
    });
    return {
      el,
      ask(from, count) {
        if (settle) finish(null);
        setText(text, `앞서 대기열에 넣은 메시지 ${count}개를 지울까요?`);
        returnTo = from || null;
        el.hidden = false;
        cancel.focus();
        return new Promise((resolve) => { settle = resolve; });
      },
      isOpen: () => !el.hidden,
      close: () => finish(null),
    };
  }

  // ---- permission mode and final confirmation (composer) ----------------------------------------------

  // opts: { win, v1Session(ai), textOnly(ai), openSettings(section), focusAfter() -> element, onChange() }.
  // On in a v1 conversation and in a new conversation of an agent core (state has ai.agent_settings, no messages
  // yet); off otherwise. The mode is chosen in the "+" menu of the composer (`modeItems()` are the entries of its
  // "권한" submenu); the final-confirmation choice has a button of its own in the tool row (`el`).
  function createPermissionControl(doc, ctrl, opts = {}) {
    const win = opts.win || root;
    const v1Session = opts.v1Session || (() => null);
    const T = tools();
    let pendingMode = null; // chosen before the conversation exists; sent with the first ai_send
    let pendingFinal = null;
    let activeId = null;
    let error = "";
    let current = null;

    function view(ai) {
      if (opts.textOnly?.(ai)) return null;
      const session = v1Session(ai);
      const defaultMode = ai.agent_settings && modeInfo(ai.agent_settings.default_permission_mode) ? ai.agent_settings.default_permission_mode : "guard";
      if (session) {
        const mode = modeInfo(session.permission_mode) ? session.permission_mode : defaultMode;
        const locked = session.status === "running" || session.status === "suspended" || ai.running === true;
        return { kind: "session", mode, final: session.final_confirm === true, locked, id: ai.workspace.active_id };
      }
      if (ai.agent_settings && ai.messages.length === 0 && !ai.sidePanel) {
        const remembered = readFinalConfirm(win);
        return { kind: "draft", mode: pendingMode || defaultMode, final: pendingFinal !== null ? pendingFinal : remembered === true, locked: ai.running === true || ai.agent.running === true, id: ai.workspace.active_id };
      }
      return null;
    }

    const finalChoice = (value) => FINAL_CHOICES.find((choice) => choice.final === value) || FINAL_CHOICES[0];
    const finalButton = T.toolButton(doc, { icon: "skip", label: finalChoice(false).label, role: "perm-final-button" });
    const errorLine = h(doc, "p", { cls: "composer-note is-error", attrs: { role: "alert", "data-role": "perm-control-error" } });
    errorLine.hidden = true;
    const dialog = fullAccessDialog(doc, { ui: true, onConfirm: () => applyMode("full-access"), onCancel: () => {} });
    const el = h(doc, "div", { cls: "perm-control composer-tool", attrs: { "data-role": "perm-control" } }, [finalButton.el]);
    el.hidden = true;
    const finalMenu = T.menuButton(doc, {
      button: finalButton.el, parent: el, placement: "top-start", label: "최종 확인", dataRole: "perm-final-menu", win,
      key: () => JSON.stringify(current ? [current.final, current.locked] : null),
      items: () => (current ? FINAL_CHOICES.map((choice) => ({
        id: choice.value, label: choice.label, role: "radio", group: "final", checked: choice.final === current.final,
        dataRole: "perm-final", attrs: { "data-value": choice.value, title: choice.tip }, onSelect: () => chooseFinal(choice.final),
      })) : []),
    });
    const changed = () => { if (opts.onChange) opts.onChange(); };

    function paint() {
      if (!current) { el.hidden = true; errorLine.hidden = true; if (finalMenu.isOpen()) finalMenu.close(); return; }
      el.hidden = false;
      const choice = finalChoice(current.final);
      finalButton.setLabel(choice.label);
      finalButton.setIcon(choice.final ? "ask" : "skip");
      finalButton.setName("최종 확인", choice.label, choice.tip);
      finalButton.el.disabled = current.locked;
      if (current.locked && finalMenu.isOpen()) finalMenu.close();
      finalMenu.refresh(false);
      setText(errorLine, error);
      errorLine.hidden = !error;
    }

    async function applyMode(value) {
      if (!current || current.locked) return;
      if (current.kind === "draft") { pendingMode = value; current = { ...current, mode: value }; paint(); changed(); return; }
      const reply = await ctrl.send({ type: "ai_session_set", conversation_id: current.id, permission_mode: value });
      error = reply && reply.ok ? "" : str(reply && reply.error, "권한 모드를 바꾸지 못했습니다.");
      paint();
    }
    async function chooseMode(value) {
      if (!current || current.locked || value === current.mode) return;
      if (value === "full-access") { dialog.open(opts.focusAfter ? opts.focusAfter() : null); return; }
      await applyMode(value);
    }
    async function chooseFinal(value) {
      if (!current || current.locked) return;
      if (!ctrl.snapshot().ai.sidePanel) writeFinalConfirm(win, value);
      if (current.kind === "draft") { pendingFinal = value; current = { ...current, final: value }; paint(); changed(); return; }
      if (value === current.final) return;
      const reply = await ctrl.send({ type: "ai_session_set", conversation_id: current.id, final_confirm: value });
      error = reply && reply.ok ? "" : str(reply && reply.error, "최종 확인을 바꾸지 못했습니다.");
      paint();
    }

    return {
      el,
      dialogEl: dialog.el, // a fixed layer: the composer keeps it outside its box
      errorEl: errorLine,
      render(snap) {
        const ai = snap.ai;
        if (ai.workspace.active_id !== activeId) { activeId = ai.workspace.active_id; pendingMode = null; pendingFinal = null; error = ""; }
        current = view(ai);
        if (!current && dialog.isOpen()) dialog.close();
        paint();
      },
      // Values for the first ai_send of a conversation that does not exist yet ({} otherwise).
      sendExtras(ai) {
        const now = view(ai);
        if (!now || now.kind !== "draft") return {};
        const out = {};
        if (pendingMode) out.permission_mode = pendingMode;
        const final = pendingFinal !== null ? pendingFinal : readFinalConfirm(win);
        if (final !== null) out.final_confirm = final;
        return out;
      },
      sent() { pendingMode = null; pendingFinal = null; },
      // What the "+" menu shows of the mode: null when the control is off.
      state: () => (current ? { kind: current.kind, mode: current.mode, label: (modeInfo(current.mode) || PERMISSION_MODES[0]).label, final: current.final, locked: current.locked } : null),
      key: () => JSON.stringify(current ? [current.mode, current.locked] : null),
      // The entries of the "권한" submenu: the three modes, then the way to the settings of the account.
      modeItems() {
        if (!current) return [];
        return [
          ...PERMISSION_MODES.map((mode) => ({
            id: mode.value, label: mode.label, role: "radio", group: "mode", checked: mode.value === current.mode, disabled: current.locked,
            dataRole: "perm-mode", attrs: { "data-mode": mode.value, title: mode.description }, onSelect: () => chooseMode(mode.value),
          })),
          { type: "separator" },
          { id: "global", label: "전역 설정", external: true, dataRole: "perm-global", onSelect: () => { if (opts.openSettings) opts.openSettings("access"); } },
        ];
      },
      menuOpen: () => finalMenu.isOpen(),
    };
  }

  // ---- waiting cards ----------------------------------------------------------------------------------

  // opts: { input (composer textarea), win, v1Session(ai), onInput() (the composer repaints its send button),
  //         scope() -> the composer element (keys from inside it may answer a card) }.
  // The cards are drawn inside the composer box (docs/CEF_UI_OVERHAUL.md 6.5): the approval card in the place of the
  // text input, the question and the confirmation right above it (what is typed answers them).
  function createSuspensionCards(doc, ctrl, opts = {}) {
    const input = opts.input;
    const v1Session = opts.v1Session || (() => null);
    const changed = () => { if (opts.onInput) opts.onInput(); };
    const T = tools();
    const icon = (name, size) => (T ? T.icon(doc, name, size) : h(doc, "span", { cls: "ui-icon" }));

    const el = h(doc, "div", { cls: "suspension-cards", attrs: { "data-role": "suspension-cards" } });
    const card = h(doc, "div", { cls: "suspension-slot", attrs: { "data-role": "suspension-slot" } });
    const note = h(doc, "p", { cls: "suspension-note", text: DRAFT_NOTE, attrs: { "data-role": "draft-note" } });
    note.hidden = true;
    el.appendChild(card);
    el.appendChild(note);
    el.hidden = true;

    const held = new Map(); // conversation id -> draft kept while a card is open
    let sus = null;
    let conversationId = null;
    let key = null;
    let cardRevision = 0;
    let busy = false;
    let doneKey = null;
    let errorText = "";
    let qs = null; // question card: { index, picks, answers }
    let approvalSel = 0;
    let always = false;
    let paintKey = "";
    let confirmButton = null;
    let primary = null;
    /** @type {any} */
    let focusNext = null;
    let expiryTimer = null;
    const clearExpiryTimer = () => {
      if (expiryTimer !== null) {
        const win = opts.win || (typeof window !== "undefined" ? window : globalThis);
        if (win && typeof win.clearTimeout === "function") {
          win.clearTimeout(expiryTimer);
        } else if (typeof clearTimeout === "function") {
          clearTimeout(expiryTimer);
        }
        expiryTimer = null;
      }
    };

    // A card that has just appeared takes no "allow" and no "confirm" yet. It takes the focus the moment it
    // appears, in the place of the text that was being written: without this the Enter or the click that was on
    // its way to that text would let a file be written or a mail be sent. Deny and cancel are taken at once, and
    // so is an instruction typed below a confirmation (it cancels the action). A held key (a repeat) never
    // allows. Nothing on the card shows this and no timer runs for it: the time is looked at when an answer comes.
    const clock = typeof opts.now === "function" ? opts.now : () => Date.now();
    let shownAt = 0; // when the card of `key` appeared
    const armed = () => clock() - shownAt >= GUARD_MS;

    const inputText = () => (input ? input.value.trim() : "");
    const setInput = (value) => { if (input) { input.value = value; refresh(); changed(); } };

    async function resolve(response) {
      if (!sus || busy || doneKey === key) return false;
      const revision = cardRevision;
      busy = true;
      errorText = "";
      const reply = await ctrl.send({ type: "ai_session_resolve", conversation_id: conversationId, suspension_id: sus.id, response });
      if (revision !== cardRevision) return false;
      busy = false;
      if (reply && reply.ok) { doneKey = key; return true; }
      errorText = str(reply && reply.error, "응답하지 못했습니다.");
      paintKey = "";
      paint();
      return false;
    }

    function errorEl() {
      const line = h(doc, "p", { cls: "suspension-error", text: errorText, attrs: { role: "alert", "data-role": "suspension-error" } });
      line.hidden = !errorText;
      return line;
    }

    // ---- approval ----
    const BROWSER_SCOPED_TOOLS = {
      list_tabs: { action: "탭 목록 확인 (읽기)", icon: "list", isMutating: false },
      inspect_tab: { action: "탭 내용 검사 (읽기)", icon: "eye", isMutating: false },
      open_tab: { action: "새 탭 열기 (변이)", icon: "open-tab", isMutating: true },
      navigate: { action: "탭 주소 이동 (변이)", icon: "globe", isMutating: true },
      click: { action: "페이지 요소 클릭 (변이)", icon: "external", isMutating: true },
      fill: { action: "입력창 텍스트 입력 (변이)", icon: "pencil", isMutating: true },
      scroll: { action: "페이지 스크롤 (변이)", icon: "chevron-down", isMutating: true },
      repl: { action: "페이지 스크립트 실행 (변이)", icon: "terminal", isMutating: true },
    };

    // The request line: an icon, what is asked, and its target. A long path or address is shortened in the middle;
    // the whole of it is the tooltip of the target.
    function requestParts(request) {
      const type = str(request.type);
      const toolName = str(request.tool) || str(request.name);
      if (Object.prototype.hasOwnProperty.call(BROWSER_SCOPED_TOOLS, toolName)) {
        const spec = BROWSER_SCOPED_TOOLS[toolName];
        const rawTarget = str(request.url) || str(request.target) || (isObj(request.args) ? str(request.args.url) : "");
        const masked = maskUrl(rawTarget);
        return {
          icon: spec.icon,
          action: spec.action,
          target: masked,
          short: T && masked ? T.shortenUrl(masked) : masked,
          isMutating: spec.isMutating,
          tool: toolName,
        };
      }
      if (type === "tool") return { icon: "gear", action: str(request.title) || str(request.name) || "도구", target: "", short: "" };
      if (type === "file") {
        const read = str(request.op) === "read";
        return { icon: read ? "eye" : "file", action: read ? "읽기" : "쓰기", target: str(request.path), short: T ? T.shortenPath(str(request.path)) : str(request.path) };
      }
      if (type === "browser") {
        const action = { read: "브라우저 읽기", modify: "브라우저 조작", download: "브라우저에서 내려받기" }[str(request.action)] || "브라우저 조작";
        const masked = maskUrl(str(request.url));
        return { icon: "globe", action, target: masked, short: T ? T.shortenUrl(masked) : masked };
      }
      if (type === "network") {
        const masked = maskUrl(str(request.url));
        return { icon: "globe", action: "네트워크 접근", target: masked, short: T ? T.shortenUrl(masked) : masked };
      }
      return { icon: "warning", action: "알 수 없는 요청", target: "", short: "" };
    }

    const APPROVAL_OPTIONS = [
      { verdict: "allow", label: "허용", keys: "Ctrl+↵", aria: "Control+Enter" },
      { verdict: "deny", label: "거절", keys: "Esc", aria: "Escape" },
    ];
    const isSuspensionExpired = () => typeof sus?.expiresAtMs === "number" && Number.isFinite(sus.expiresAtMs) && clock() >= sus.expiresAtMs;
    const canAllowSuspension = () => !!sus?.canAllow && !isSuspensionExpired();
    const runApproval = (verdict) => (verdict === "allow" && (!canAllowSuspension() || !armed()) ? false : resolve({ verdict, always: sus.canRemember && always }));

    function buildApproval() {
      const parts = requestParts(sus.request);
      const isExpired = isSuspensionExpired();
      const canAllow = canAllowSuspension();
      const options = canAllow ? APPROVAL_OPTIONS : APPROVAL_OPTIONS.filter((option) => option.verdict === "deny");
      const optionEls = options.map((option, index) => {
        const item = h(doc, "div", { cls: "ui-choice", attrs: { role: "radio", "aria-checked": String(index === approvalSel), "aria-keyshortcuts": option.aria, tabindex: "-1", "data-role": "approval-option", "data-verdict": option.verdict } }, [
          h(doc, "span", { cls: "ui-choice-num", text: `${index + 1}.` }),
          h(doc, "span", { cls: "ui-choice-label", text: option.label }),
          h(doc, "span", { cls: "ui-choice-end" }, [h(doc, "kbd", { cls: "ui-kbd", text: option.keys })]),
        ]);
        item.addEventListener("click", () => { approvalSel = index; runApproval(option.verdict); });
        return item;
      });
      const remember = h(doc, "input", { attrs: { type: "checkbox", "data-role": "approval-remember", "aria-label": "이 동작은 다시 묻지 않기" } });
      remember.checked = always;
      remember.addEventListener("change", () => { always = remember.checked === true; });
      remember.addEventListener("click", () => { if (typeof remember.checked === "boolean") always = remember.checked; });
      const rememberLine = h(doc, "label", { cls: "ui-check", attrs: { "data-role": "approval-remember-line" } }, [remember, h(doc, "span", { text: "이 동작은 다시 묻지 않기" })]);
      rememberLine.hidden = !sus.canRemember;
      const requestKids = [icon(parts.icon, 16), h(doc, "span", { cls: "ui-request-action", text: parts.action, attrs: { "data-role": "approval-request-action" } })];
      if (parts.target) requestKids.push(h(doc, "span", { cls: "ui-request-target", text: parts.short, attrs: { title: parts.target, dir: "ltr", "data-role": "approval-request-target" } }));
      const request = h(doc, "div", { cls: "ui-request", attrs: { "data-role": "approval-request", dir: "auto" } }, requestKids);
      // The arguments of a tool request: quiet, monospace, scrolls inside; the core cuts them at 4,000 characters.
      const argsKids = [];
      if (sus.request.type === "tool" && str(sus.request.args)) {
        argsKids.push(h(doc, "pre", { cls: "ui-request-args", text: str(sus.request.args), attrs: { tabindex: "0", "data-role": "approval-args", "aria-label": "도구 인수" } }));
        if (sus.request.args_truncated === true) argsKids.push(h(doc, "p", { cls: "ui-request-args-note", text: "인수가 길어 앞부분만 보입니다.", attrs: { "data-role": "approval-args-truncated" } }));
      }
      let expiryEl = null;
      if (typeof sus.expiresAtMs === "number" && Number.isFinite(sus.expiresAtMs)) {
        if (isExpired) {
          expiryEl = h(doc, "p", { cls: "ui-request-expiry is-expired", text: "승인 시간이 만료되었습니다.", attrs: { "data-role": "session-approval-expiry", role: "alert" } });
        } else {
          const remainingSec = Math.max(0, Math.ceil((sus.expiresAtMs - clock()) / 1000));
          expiryEl = h(doc, "p", { cls: "ui-request-expiry", text: `남은 승인 시간: ${remainingSec}초`, attrs: { "data-role": "session-approval-expiry" } });
          const win = opts.win || (typeof window !== "undefined" ? window : globalThis);
          const currentId = sus.id;
          const scheduleTick = (delay) => {
            if (win && typeof win.setTimeout === "function") {
              return win.setTimeout(tick, delay);
            }
            return setTimeout(tick, delay);
          };
          const tick = () => {
            if (!sus || sus.id !== currentId || isSuspensionExpired()) {
              clearExpiryTimer();
              paintKey = "";
              paint();
            } else {
              const sec = Math.max(0, Math.ceil((sus.expiresAtMs - clock()) / 1000));
              if (expiryEl) setText(expiryEl, `남은 승인 시간: ${sec}초`);
              const delay = Math.min(1000, Math.max(50, sus.expiresAtMs - clock()));
              expiryTimer = scheduleTick(delay);
            }
          };
          const initialDelay = Math.min(1000, Math.max(50, sus.expiresAtMs - clock()));
          expiryTimer = scheduleTick(initialDelay);
        }
      }
      const group = h(doc, "div", { cls: "ui-choices", attrs: { role: "radiogroup", "aria-label": "선택" } }, optionEls);
      const subagent = isObj(sus.request.subagent) ? sus.request.subagent : null;
      const description = subagent ? str(subagent.description).trim() : "";
      let title = subagent ? `하위 에이전트${description ? ` '${description}'` : ""}의 요청` : "나루가 이 동작을 하도록 허용할까요?";
      if (!sus.canAllow) title = "이 대화에서는 이 도구를 실행할 수 없습니다.";
      if (isExpired) title = "승인 시간이 만료되었습니다.";
      const cardAttrs = {
        role: "dialog",
        "aria-label": title,
        tabindex: "0",
        "data-role": "approval-card",
        ...(parts.tool ? { "data-tool": parts.tool } : {}),
        ...(parts.isMutating !== undefined ? { "data-mutating": String(parts.isMutating) } : {}),
        ...(isExpired ? { "data-expired": "true" } : {}),
      };
      const cardKids = [
        h(doc, "p", { cls: "ui-card-title", text: title, attrs: { dir: "auto", "data-role": "approval-card-title" } }),
        request,
      ];
      if (expiryEl) cardKids.push(expiryEl);
      cardKids.push(...argsKids, group, rememberLine, errorEl());
      const cardEl = h(doc, "div", { cls: "ui-composer-card suspension-card is-approval", attrs: cardAttrs }, cardKids);
      cardEl.addEventListener("keydown", (event) => {
        if (event.isComposing || event.keyCode === 229) return;
        if (event.key === "ArrowDown" || event.key === "ArrowUp") {
          stop(event);
          approvalSel = (approvalSel + (event.key === "ArrowDown" ? 1 : -1) + options.length) % options.length;
          optionEls.forEach((item, index) => item.setAttribute("aria-checked", String(index === approvalSel)));
        } else if (event.key === "Enter") { stop(event); if (!event.repeat) runApproval(event.ctrlKey || event.metaKey ? "allow" : options[approvalSel].verdict); }
        else if (event.key === "Escape") { stop(event); runApproval("deny"); }
      });
      focusNext = cardEl;
      return cardEl;
    }

    // ---- action confirmation ----
    function artifactEl(artifact) {
      if (!artifact) return null;
      if (artifact.type === "screenshot" && str(artifact.path)) {
        const SV = sessionView();
        const src = SV ? SV.fileUrl(conversationId, artifact.path) : "";
        const kids = [h(doc, "img", { cls: "confirm-shot", attrs: { src, alt: str(artifact.alt) || "산출물 미리보기", "data-role": "confirm-image" } })];
        if (str(artifact.caption)) kids.push(h(doc, "p", { cls: "confirm-caption", text: str(artifact.caption), attrs: { "data-role": "confirm-caption" } }));
        return h(doc, "div", { cls: "confirm-artifact", attrs: { "data-role": "confirm-artifact", "data-type": "screenshot" } }, kids);
      }
      const DP = draftPreview();
      const draft = DP && DP.create(doc, { type: str(artifact.type), data: artifact.data, raw: JSON.stringify(artifact, null, 2) });
      if (draft) return draft; // a draft of a registered type; anything it does not take stays JSON
      return h(doc, "pre", { cls: "confirm-artifact confirm-json", text: JSON.stringify(artifact, null, 2), attrs: { "data-role": "confirm-artifact", "data-type": str(artifact.type) || "unknown", tabindex: "0" } });
    }

    const confirmLabel = () => (inputText() ? "지시 보내기" : "확인");
    async function confirmAction() {
      const revision = cardRevision;
      const draft = input?.value;
      const text = inputText();
      if (!text && !armed()) return; // the card has just appeared: see GUARD_MS
      const ok = text ? await resolve({ verdict: "cancel", instruction: text }) : await resolve({ verdict: "confirm" });
      if (ok && text && revision === cardRevision && input?.value === draft) setInput("");
    }
    async function cancelAction() { await resolve({ verdict: "cancel" }); }

    function buildConfirm() {
      const cancel = h(doc, "button", { cls: "ui-button ui-button--outline", text: "취소", attrs: { type: "button", "data-role": "confirm-cancel" }, on: { click: cancelAction } });
      confirmButton = h(doc, "button", { cls: "ui-button ui-button--solid", text: confirmLabel(), attrs: { type: "button", title: "Ctrl+Enter", "aria-keyshortcuts": "Control+Enter", "data-role": "confirm-ok" }, on: { click: confirmAction } });
      const kids = [
        h(doc, "div", { cls: "suspension-head" }, [
          h(doc, "p", { cls: "ui-caption", text: "확인이 필요합니다", attrs: { "data-role": "confirm-eyebrow" } }),
          h(doc, "p", { cls: "ui-card-title", text: sus.title, attrs: { "data-role": "confirm-title" } }),
        ]),
        h(doc, "p", { cls: "ui-card-text confirm-message", text: sus.message, attrs: { "data-role": "confirm-message" } }),
      ];
      const art = artifactEl(sus.artifact);
      if (art) kids.push(art);
      kids.push(h(doc, "p", { cls: "suspension-hint", text: "계획을 바꾸려면 아래에 답하세요. 지시를 보내는 것은 이 행동을 확인하는 것이 아닙니다.", attrs: { "data-role": "confirm-hint" } }));
      kids.push(errorEl());
      kids.push(h(doc, "div", { cls: "ui-card-actions" }, [cancel, confirmButton]));
      const cardEl = h(doc, "div", { cls: "ui-composer-card suspension-card is-confirm", attrs: { role: "group", "aria-label": "확인이 필요합니다", "data-role": "confirm-card" } }, kids);
      cardEl.addEventListener("keydown", (event) => {
        if (event.isComposing || event.keyCode === 229) return;
        // A held Enter presses nothing: on the button that has the focus it would be a press on "확인".
        if (event.key === "Enter" && event.repeat) { stop(event); return; }
        if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) { stop(event); confirmAction(); }
      });
      focusNext = confirmButton;
      return cardEl;
    }

    // ---- question ----
    const curQ = () => sus.questions[qs.index];
    function currentAnswer() {
      const text = inputText();
      if (text) return `custom: ${text}`;
      const question = curQ();
      const labels = qs.picks[qs.index].slice().sort((a, b) => a - b).map((i) => question.options[i].label);
      return labels.length ? labels.join(", ") : null;
    }
    const lastQuestion = () => qs.index === sus.questions.length - 1;
    const primaryLabel = () => (lastQuestion() ? "제출" : "다음");

    async function advance() {
      const answer = currentAnswer();
      if (answer === null || busy) return false;
      const typed = inputText();
      qs.answers[qs.index] = answer;
      if (!lastQuestion()) {
        setInput("");
        qs.index += 1;
        paintKey = "";
        paint();
        return true;
      }
      const revision = cardRevision;
      const draft = input?.value;
      const ok = await resolve({ answers: sus.questions.map((q, i) => ({ header: q.header, answer: qs.answers[i] })) });
      if (ok && typed && revision === cardRevision && input?.value === draft) setInput("");
      return ok;
    }

    function pick(index) {
      const question = curQ();
      const picks = qs.picks[qs.index];
      if (question.multiple) { const at = picks.indexOf(index); if (at >= 0) picks.splice(at, 1); else picks.push(index); }
      else qs.picks[qs.index] = [index];
      setInput(""); // a choice replaces whatever was typed
      paintKey = "";
      paint();
    }

    function buildQuestion() {
      const question = curQ();
      const total = sus.questions.length;
      const head = [h(doc, "p", { cls: "ui-question-head q-title", text: `Q. ${question.question}`, attrs: { "data-role": "question-title" } })];
      if (total > 1) head.push(h(doc, "span", { cls: "q-counter", text: `${qs.index + 1}/${total}`, attrs: { "data-role": "question-counter" } }));
      const kids = [h(doc, "div", { cls: "q-head" }, head)];
      const optionEls = question.options.map((option, index) => {
        const chosen = qs.picks[qs.index].includes(index);
        // One answer: numbered rows. Several: boxes that are ticked.
        const mark = question.multiple
          ? h(doc, "span", { cls: "ui-choice-box" + (chosen ? " is-on" : ""), attrs: { "aria-hidden": "true" } }, chosen ? [icon("check", 12)] : [])
          : h(doc, "span", { cls: "ui-choice-num", text: `${index + 1}.`, attrs: { "aria-hidden": "true" } });
        const rowKids = [mark, h(doc, "span", { cls: "ui-choice-label", text: option.label })];
        // The description waits behind the mark at the end of the row.
        if (option.description) rowKids.push(h(doc, "span", { cls: "ui-choice-end q-info", attrs: { title: option.description, "aria-label": option.description, role: "img", "data-role": "question-info" } }, [icon("info", 16)]));
        const row = h(doc, "button", { cls: "ui-choice", attrs: { type: "button", role: question.multiple ? "checkbox" : "radio", "aria-checked": String(chosen), "data-role": "question-option", "data-index": String(index) } }, rowKids);
        row.addEventListener("click", () => pick(index));
        const wrap = h(doc, "li", { cls: "q-item" }, [row]);
        return { wrap, row };
      });
      if (optionEls.length) {
        const list = h(doc, "ul", { cls: "ui-choices q-options", attrs: { role: question.multiple ? "group" : "radiogroup", "aria-label": question.question, "data-role": "question-options" } }, optionEls.map((item) => item.wrap));
        list.addEventListener("keydown", (event) => {
          if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
          stop(event);
          const at = optionEls.findIndex((item) => item.row === doc.activeElement);
          const next = at < 0 ? 0 : (at + (event.key === "ArrowDown" ? 1 : -1) + optionEls.length) % optionEls.length;
          optionEls[next].row.focus();
        });
        kids.push(list);
        const chosenAt = qs.picks[qs.index][0];
        focusNext = optionEls[chosenAt !== undefined ? chosenAt : 0].row;
      }
      kids.push(errorEl());
      const actions = [];
      if (qs.index > 0) actions.push(h(doc, "button", { cls: "ui-button", text: "뒤로", attrs: { type: "button", "data-role": "question-back" }, on: { click: back } }));
      actions.push(h(doc, "button", { cls: "ui-button", text: "취소", attrs: { type: "button", "data-role": "question-cancel" }, on: { click: cancelRun } }));
      primary = h(doc, "button", { cls: "ui-button ui-button--solid", text: primaryLabel(), attrs: { type: "button", "data-role": "question-primary" }, on: { click: advance } });
      primary.disabled = currentAnswer() === null || busy;
      actions.push(primary);
      kids.push(h(doc, "div", { cls: "ui-card-actions" }, actions));
      return h(doc, "div", { cls: "ui-composer-card suspension-card is-question", attrs: { role: "group", "aria-label": "질문", "data-role": "question-card" } }, kids);
    }

    function back() {
      if (qs.index === 0) return;
      qs.index -= 1;
      const before = qs.answers[qs.index];
      setInput(typeof before === "string" && before.startsWith("custom: ") ? before.slice(8) : "");
      paintKey = "";
      paint();
    }
    // Cancel is not "close the question": the whole run stops.
    async function cancelRun() {
      const revision = cardRevision;
      const reply = await ctrl.send({ type: "ai_cancel" });
      if (revision === cardRevision && reply && !reply.ok) { errorText = str(reply.error, "중단하지 못했습니다."); paintKey = ""; paint(); }
    }

    // ---- paint ----
    function paint() {
      const signature = sus ? `${key}|${errorText}|${busy}|${qs ? `${qs.index}:${JSON.stringify(qs.picks)}` : ""}` : "";
      const draft = opts.normalDraft ? opts.normalDraft() : held.get(conversationId) || "";
      note.hidden = !sus || draft.trim() === "";
      el.hidden = !sus;
      if (!sus) { clearExpiryTimer(); clear(card); primary = null; confirmButton = null; paintKey = ""; return; }
      if (signature === paintKey) { refresh(); return; }
      clearExpiryTimer();
      paintKey = signature;
      clear(card);
      primary = null;
      confirmButton = null;
      focusNext = null;
      card.appendChild(sus.kind === "approval" ? buildApproval() : sus.kind === "action-confirmation" ? buildConfirm() : buildQuestion());
      refresh();
      if (focusNext && typeof focusNext.focus === "function") focusNext.focus(); // the card takes the focus (arrow keys work at once)
      focusNext = null;
    }
    // Pieces that follow the composer text: the confirm button wording and the question primary state.
    function refresh() {
      if (confirmButton) setText(confirmButton, confirmLabel());
      if (primary) { setText(primary, primaryLabel()); primary.disabled = currentAnswer() === null || busy; }
    }

    // Keys of the view while a card waits and the focus is not on it (docs/CEF_UI_OVERHAUL.md 6.5): the approval card
    // answers Ctrl+Enter (allow) and Esc (deny), the confirmation card Ctrl+Enter, the same as a press on the card.
    // Not while a text is being composed, not while a menu is open, not for a key of a text field, and only for a
    // key that comes from the composer or from the page itself (nothing has the focus).
    function onViewKey(event) {
      if (!sus || busy || !event || event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
      if (sus.kind !== "approval" && sus.kind !== "action-confirmation") return;
      const M = menus();
      if (M && typeof M.anyOpen === "function" && M.anyOpen(doc)) return;
      const target = event.target || null;
      if (target && inside(card, target)) return; // the card has its own handler
      if (target && isTextField(target)) return;
      const scope = opts.scope ? opts.scope() : null;
      const fromPage = !target || target === doc.body || target === doc.documentElement || target === doc;
      if (!fromPage && !(scope && inside(scope, target))) return;
      const ctrlEnter = event.key === "Enter" && (event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey;
      if (ctrlEnter && event.repeat) { stop(event); return; } // a held key answers nothing
      if (sus.kind === "approval") {
        if (ctrlEnter) { stop(event); runApproval("allow"); }
        else if (event.key === "Escape" && !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey) { stop(event); runApproval("deny"); }
      } else if (ctrlEnter) { stop(event); confirmAction(); }
    }
    if (typeof doc.addEventListener === "function") doc.addEventListener("keydown", onViewKey);

    return {
      el,
      render(snap, readOnly = false) {
        const ai = snap.ai;
        const session = readOnly ? null : v1Session(ai);
        const next = normalizeSuspension(session);
        conversationId = ai.workspace.active_id;
        const nextKey = next ? `${conversationId}|${next.id}` : null;
        if (nextKey !== key) {
          key = nextKey;
          cardRevision += 1;
          busy = false;
          errorText = "";
          approvalSel = 0;
          always = false;
          paintKey = "";
          qs = null;
          if (next) {
            shownAt = clock(); // this card appears now: see GUARD_MS
            // The draft goes aside and the input starts empty for this card.
            if (!opts.normalDraft && !held.has(conversationId)) held.set(conversationId, input ? input.value : "");
            if (input) input.value = "";
          } else if (opts.normalDraft && input) {
            input.value = opts.normalDraft();
          }
        }
        sus = next;
        if (!sus) {
          clearExpiryTimer();
          if (conversationId !== null && held.has(conversationId)) {
            if (input) input.value = held.get(conversationId);
            held.delete(conversationId);
          }
        }
        if (sus && sus.kind === "ask-user-question" && !qs) {
          qs = { index: 0, picks: (sus.questions || []).map((q) => (q.options.length ? [0] : [])), answers: [] }; // the first choice is preselected
        }
        paint();
      },
      // The composer text changed (typed, or cleared by a choice).
      onInput() { refresh(); },
      // Enter in the composer while a card waits. opts.ctrl: Ctrl/Cmd+Enter. Resolves true when it did something.
      async submitText(submitOpts = {}) {
        if (!sus) return false;
        if (sus.kind === "ask-user-question") return inputText() ? advance() : false;
        if (sus.kind === "action-confirmation") return inputText() || submitOpts.ctrl === true ? confirmAction().then(() => true) : false;
        return false;
      },
      kind: () => (sus ? sus.kind : null),
      placeholder() {
        if (!sus || sus.kind !== "ask-user-question" || !qs) return null;
        return sus.questions.length === 1 && curQ().options.length === 0 ? "답을 쓰세요" : "또는 이 질문의 답을 직접 쓰세요";
      },
      // Wording of the composer send button while a card waits and text is typed; null = default.
      sendLabel() {
        if (!sus || !inputText()) return null;
        if (sus.kind === "ask-user-question" && qs) return primaryLabel();
        return sus.kind === "action-confirmation" ? "지시 보내기" : null;
      },
      destroy() {
        clearExpiryTimer();
        if (typeof doc.removeEventListener === "function") doc.removeEventListener("keydown", onViewKey);
      },
    };
  }

  // ---- settings: "접근 권한" ------------------------------------------------------------------------------

  const MAX_TURN_TOKEN_BUDGET = 0xffffffff;

  function isTurnTokenBudget(value) {
    return Number.isInteger(value) && value > 0 && value <= MAX_TURN_TOKEN_BUDGET;
  }

  function normalizeAccess(raw) {
    const value = isObj(raw) ? raw : {};
    const roots = (list) => arr(list).filter((item) => typeof item === "string" && item.trim() !== "");
    return {
      default_permission_mode: modeInfo(value.default_permission_mode) ? value.default_permission_mode : "guard",
      follow_up_behavior: value.follow_up_behavior === "steer" ? "steer" : "queue",
      turn_token_budget: isTurnTokenBudget(value.turn_token_budget) ? value.turn_token_budget : null,
      // On unless it was turned off (docs/CEF_R9_SESSIONS.md 5).
      resume_after_restart: value.resume_after_restart !== false,
      ...Object.fromEntries(NOTICES.map((notice) => [notice.field, value[notice.field] !== false])),
      readable_roots: roots(value.readable_roots),
      writable_roots: roots(value.writable_roots),
      tool_rules: arr(value.tool_rules).filter((rule) => isObj(rule) && str(rule.pattern) !== "" && TOOL_ACTIONS.some((a) => a.value === rule.action)).map((rule) => ({ pattern: rule.pattern, action: rule.action })),
    };
  }

  async function completionSoundCommand(file) {
    if (!file) return { type: "ai_completion_sound_reset" };
    const limit = 1024 * 1024;
    const message = "10초 이내, 1 MiB 이하의 PCM WAV 파일을 선택하세요.";
    if (!/\.wav$/i.test(file.name) || !file.size || file.size > limit) throw new Error(message);
    let bytes;
    try { bytes = new Uint8Array(await file.arrayBuffer()); }
    catch { throw new Error("완료 알림 소리 파일을 읽지 못했습니다."); }
    if (!bytes.length || bytes.length > limit) throw new Error(message);
    let binary = "";
    for (let at = 0; at < bytes.length; at += 8192) binary += String.fromCharCode(...bytes.subarray(at, at + 8192));
    return { type: "ai_completion_sound_set", name: file.name, wav_base64: r.btoa(binary) };
  }

  function createRunSettingsControls(doc, { getSettings, busy, save, errorLine, showError }) {
    const budgetInput = h(doc, "input", { cls: "access-input", attrs: { type: "text", inputmode: "numeric", placeholder: "제한 없음", "aria-label": "질문당 토큰 예산", "aria-describedby": "access-turn-budget-note", "data-role": "access-turn-budget-input" } });
    async function saveBudget() {
      const settings = getSettings();
      if (!settings || busy()) return;
      const text = budgetInput.value.trim();
      const budget = text === "" ? null : Number(text);
      if (budget !== null && (!/^\d+$/.test(text) || !isTurnTokenBudget(budget))) {
        showError("turn-budget", "1부터 4,294,967,295까지 정수를 입력하세요. 제한을 끄려면 비워 두세요.");
        return;
      }
      showError("turn-budget", "");
      if (budget !== settings.turn_token_budget) await save("turn-budget", { turn_token_budget: budget });
      else budgetInput.value = budget ?? "";
    }
    budgetInput.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.isComposing && event.keyCode !== 229) { event.preventDefault(); return saveBudget(); }
    });
    const budgetSave = h(doc, "button", { cls: "small-button", text: "예산 저장", attrs: { type: "button", "data-role": "access-turn-budget-save" }, on: { click: saveBudget } });
    const budgetPart = h(doc, "div", { cls: "access-part", attrs: { "data-role": "access-turn-budget-part" } }, [
      h(doc, "h3", { text: "질문당 토큰 예산" }),
      h(doc, "p", { cls: "muted", text: "빈칸으로 저장하면 제한 없이 요청합니다. 제공자가 보고한 총 토큰을 질문별로 합산하고, 예산에 도달하면 다음 모델 요청을 중단합니다. 한 응답이 예산을 넘을 수 있으며, 총 토큰이 보고되지 않은 응답은 합산에서 빠집니다.", attrs: { id: "access-turn-budget-note" } }),
      h(doc, "div", { cls: "row-actions access-add" }, [budgetInput, budgetSave]), errorLine("turn-budget"),
    ]);
    const resumeBox = h(doc, "input", { attrs: { type: "checkbox", "data-role": "access-resume" } });
    resumeBox.addEventListener("change", async () => {
      const settings = getSettings();
      const previous = settings?.resume_after_restart === true;
      if (!settings || busy()) { resumeBox.checked = previous; return; }
      if (resumeBox.checked !== previous) await save("resume", { resume_after_restart: resumeBox.checked });
    });
    const resumeLabel = h(doc, "label", { cls: "access-check", attrs: { "data-role": "access-resume-label" } }, [resumeBox, h(doc, "span", { text: "앱을 다시 시작하면 하던 실행을 이어 갑니다" })]);
    const resumePart = h(doc, "div", { cls: "access-part", attrs: { "data-role": "access-resume-part" } }, [
      h(doc, "h3", { text: "다시 시작한 뒤" }),
      h(doc, "p", { cls: "muted", text: RESUME_NOTE, attrs: { "data-role": "access-resume-note" } }),
      resumeLabel, errorLine("resume"),
    ]);
    return {
      budgetPart, resumePart,
      setDisabled(disabled) { budgetInput.disabled = budgetSave.disabled = resumeBox.disabled = disabled; },
      paint(settings) {
        budgetInput.value = settings.turn_token_budget === null ? "" : String(settings.turn_token_budget);
        resumeBox.checked = settings.resume_after_restart === true;
      },
    };
  }

  /** @param {Document} doc @param {Pick<ReturnType<typeof import("./ai/controller.js").createController>, "send">} ctrl @param {AbortSignal} signal */
  function createAgentRunSettings(doc, ctrl, signal) {
    /** @type {ReturnType<typeof normalizeAccess> | null} */
    let settings = null;
    let pending = false;
    const busy = () => signal.aborted || pending;
    const failure = "에이전트 설정을 불러오지 못했습니다.";
    const errors = new Map();
    function showError(name, text) {
      const line = errors.get(name);
      setText(line, text);
      line.hidden = !text;
    }
    const controls = createRunSettingsControls(doc, { getSettings: () => settings, busy, save, showError, errorLine(name) {
      const line = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": `access-error-${name}` } });
      line.hidden = true;
      errors.set(name, line);
      return line;
    } });
    const loadError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "access-load-error" } });
    const retry = h(doc, "button", { cls: "small-button", text: "다시 불러오기", attrs: { type: "button", "data-role": "access-retry" }, on: { click: load } });
    const el = h(doc, "div", { cls: "access-settings", attrs: { "data-role": "access-settings" } }, [loadError, retry, controls.budgetPart, controls.resumePart]);
    loadError.hidden = retry.hidden = true;
    controls.setDisabled(true);

    async function load() {
      if (busy()) return;
      pending = true;
      loadError.hidden = retry.hidden = true;
      const reply = await ctrl.send({ type: "ai_permission_settings_get" });
      pending = false;
      if (signal.aborted) return;
      if (reply?.ok && isObj(reply.settings)) {
        settings = normalizeAccess(reply.settings);
        controls.paint(settings);
        controls.setDisabled(false);
      } else {
        setText(loadError, str(reply?.error) || failure);
        loadError.hidden = retry.hidden = false;
      }
    }

    async function save(name, patch) {
      pending = true;
      controls.setDisabled(true);
      showError(name, "");
      const reply = await ctrl.send({ type: "ai_permission_settings_set", ...patch });
      pending = false;
      if (signal.aborted) return;
      if (reply?.ok) settings = normalizeAccess(isObj(reply.settings) ? reply.settings : { ...settings, ...patch });
      else showError(name, str(reply?.error) || "저장하지 못했습니다.");
      controls.paint(settings);
      controls.setDisabled(false);
    }

    return { el, load };
  }

  function createAccessSettings(doc, ctrl) {
    let settings = null;
    let loadState = "idle"; // idle | loading | ready | error
    let saving = false;
    let picking = false;
    let savingSound = false;
    let previewing = false;
    let soundRun = 0;
    let soundFile = "";
    let loadError = "";
    // A command whose failure is shown beside the list it belongs to, not in the error banner of the page.
    const quiet = (command) => (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command));

    const loadErrorEl = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "access-load-error" } });
    const retry = h(doc, "button", { cls: "small-button", text: "다시 불러오기", attrs: { type: "button", "data-role": "access-retry" }, on: { click: () => load() } });
    const loadingEl = h(doc, "p", { cls: "muted", text: "불러오는 중입니다.", attrs: { "data-role": "access-loading" } });
    const failBox = h(doc, "div", { cls: "access-fail" }, [loadErrorEl, retry]);
    const body = h(doc, "div", { cls: "access-body", attrs: { "data-role": "access-body" } });
    const el = h(doc, "div", { cls: "access-settings", attrs: { "data-role": "access-settings" } }, [loadingEl, failBox, body]);

    const errors = {};
    function errorLine(name) {
      const line = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": `access-error-${name}` } });
      line.hidden = true;
      errors[name] = line;
      return line;
    }
    const showError = (name, text) => { setText(errors[name], text || ""); errors[name].hidden = !text; };

    // Saves only the given fields; true on success. The core answers with the stored settings when it can.
    async function save(name, patch) {
      if (saving) return false;
      saving = true;
      soundRun++;
      showSoundStatus("");
      showError(name, "");
      paintDisabled();
      const reply = await ctrl.send({ type: "ai_permission_settings_set", ...patch });
      saving = false;
      const ok = !!(reply && reply.ok);
      if (ok) settings = isObj(reply.settings) ? normalizeAccess(reply.settings) : { ...settings, ...patch };
      else showError(name, str(reply && reply.error, "저장하지 못했습니다."));
      paint();
      return ok;
    }

    // default permission
    const modeButtons = PERMISSION_MODES.map((mode) => {
      const item = h(doc, "button", { cls: "perm-item access-mode", attrs: { type: "button", role: "radio", "aria-checked": "false", "data-role": "access-mode", "data-mode": mode.value } }, [
        h(doc, "span", { cls: "perm-item-label", text: mode.label }),
        h(doc, "span", { cls: "perm-item-desc muted", text: mode.description }),
      ]);
      item.addEventListener("click", () => {
        if (!settings || saving || settings.default_permission_mode === mode.value) return;
        if (mode.value === "full-access") { dialog.open(item); return; }
        save("mode", { default_permission_mode: mode.value });
      });
      return item;
    });
    const dialog = fullAccessDialog(doc, { ui: true, onConfirm: () => save("mode", { default_permission_mode: "full-access" }), onCancel: () => {} });
    // follow-up input while a run goes on
    const followButtons = FOLLOW_UPS.map((choice) => {
      const item = h(doc, "button", { cls: "perm-item access-mode", attrs: { type: "button", role: "radio", "aria-checked": "false", "data-role": "access-follow-up", "data-follow-up": choice.value } }, [
        h(doc, "span", { cls: "perm-item-label", text: choice.label }),
      ]);
      item.addEventListener("click", () => {
        if (!settings || saving || settings.follow_up_behavior === choice.value) return;
        save("follow_up", { follow_up_behavior: choice.value });
      });
      return item;
    });
    const followGroup = h(doc, "div", { cls: "access-modes", attrs: { role: "radiogroup", "aria-label": "후속 입력 방식", "data-role": "access-follow-ups" } }, followButtons);
    const runControls = createRunSettingsControls(doc, { getSettings: () => settings, busy: () => saving || picking, save, errorLine, showError });
    const modeGroup = h(doc, "div", { cls: "access-modes", attrs: { role: "radiogroup", "aria-label": "기본 권한", "data-role": "access-modes" } }, modeButtons);
    // which notices are made
    const noticeBoxes = NOTICES.map((notice) => {
      const box = h(doc, "input", { attrs: { type: "checkbox", "data-role": "access-notice", "data-notice": notice.field } });
      box.addEventListener("change", async () => {
        if (!settings || saving) { box.checked = !!(settings && settings[notice.field]); return; }
        await save("notices", { [notice.field]: box.checked === true });
      });
      return box;
    });
    const noticeLabels = NOTICES.map((notice, index) => h(doc, "label", { cls: "access-check", attrs: { "data-role": "access-notice-label" } }, [noticeBoxes[index], h(doc, "span", { text: notice.label })]));

    const soundInput = h(doc, "input", { attrs: { type: "file", accept: ".wav,audio/wav,audio/x-wav", "aria-label": "완료 알림 소리 파일", "data-role": "access-sound-input" } });
    soundInput.hidden = true;
    const soundName = h(doc, "p", { cls: "muted", attrs: { dir: "auto", "data-role": "access-sound-file" } });
    const soundPick = h(doc, "button", { cls: "small-button", text: "소리 파일 선택…", attrs: { type: "button", "data-role": "access-sound-pick" }, on: { click: () => soundInput.click() } });
    const soundReset = h(doc, "button", { cls: "small-button", text: "기본음 복원", attrs: { type: "button", "data-role": "access-sound-reset" }, on: { click: () => changeSound(null) } });
    const soundPreview = h(doc, "button", { cls: "small-button", text: "소리 미리 듣기", attrs: { type: "button", "data-role": "access-sound-preview" }, on: { click: () => previewSound() } });
    const soundStatus = h(doc, "p", { cls: "muted", attrs: { role: "status", "aria-live": "polite", "data-role": "access-sound-preview-status" } });
    soundStatus.hidden = true;
    const soundPart = h(doc, "div", { cls: "access-block", attrs: { "data-role": "access-sound" } }, [
      soundName, h(doc, "div", { cls: "row-actions" }, [soundPick, soundPreview, soundReset]), soundInput, soundStatus, errorLine("sound"),
    ]);
    const showSoundStatus = (text) => { setText(soundStatus, text || ""); soundStatus.hidden = !text; };
    // User-initiated preview through its own scoped core command (no name or path is sent; nothing is
    // notified). The core uses the same switch and WAV as the notice, or the Windows notification sound
    // when no file is chosen. It reports only that playback was requested, not that it was heard.
    // A sound or setting change while the request is open makes its answer stale, so it is dropped.
    async function previewSound() {
      if (!settings || saving || picking || savingSound || previewing) return;
      showSoundStatus("");
      const run = ++soundRun;
      previewing = true;
      paintDisabled();
      let text;
      try {
        const reply = await quiet({ type: "ai_completion_sound_preview" });
        if (!reply || reply.ok !== true) text = str(reply && reply.error) || "소리를 재생하지 못했습니다.";
        else if (reply.enabled === false) text = "‘끝났다는 알림에 소리를 냅니다’가 꺼져 있어 재생하지 않았습니다.";
        else if (reply.requested === true) text = reply.custom === false ? "Windows 기본 알림음 재생을 요청했습니다. 들리는지는 확인하지 않습니다." : "선택한 소리 재생을 요청했습니다. 들리는지는 확인하지 않습니다.";
        else text = reply.custom === false ? "Windows 기본 알림음을 시작하지 못했습니다. 소리 구성표가 ‘소리 없음’이 아닌지 확인하세요." : "소리를 재생하지 못했습니다. 파일과 Windows 소리 설정을 확인하세요.";
      } catch { text = "소리를 재생하지 못했습니다."; }
      previewing = false;
      if (run === soundRun) showSoundStatus(text);
      paintDisabled();
    }
    async function changeSound(file) {
      if (!settings || saving || picking || savingSound) return;
      savingSound = true;
      soundRun++;
      paintDisabled();
      showError("sound", "");
      showSoundStatus("");
      try {
        const reply = await quiet(await completionSoundCommand(file));
        if (reply && reply.ok) soundFile = file ? str(reply.completion_sound_file) || file.name : "";
        else showError("sound", str(reply && reply.error) || "완료 알림 소리를 저장하지 못했습니다.");
      } catch (error) { showError("sound", str(error?.message) || "완료 알림 소리 파일을 읽지 못했습니다."); }
      savingSound = false;
      paint();
    }
    soundInput.addEventListener("change", () => {
      const file = soundInput.files && soundInput.files[0];
      soundInput.value = "";
      if (file) return changeSound(file);
    });

    // folder lists
    function rootsBlock(field, name, title, text) {
      const list = h(doc, "ul", { cls: "access-list", attrs: { "aria-label": title, "data-role": `access-${name}-list` } });
      const empty = h(doc, "p", { cls: "muted", text: "등록된 폴더가 없습니다.", attrs: { "data-role": `access-${name}-empty` } });
      const input = h(doc, "input", { cls: "access-input", attrs: { type: "text", "aria-label": `${title} 경로`, placeholder: "폴더 경로. 예: D:\\자료", "data-role": `access-${name}-input` } });
      const add = h(doc, "button", { cls: "small-button", text: "더하기", attrs: { type: "button", "data-role": `access-${name}-add` } });
      add.addEventListener("click", async () => {
        const path = input.value.trim();
        if (!path) { showError(name, "폴더 경로를 입력하세요."); return; }
        if (settings[field].includes(path)) { showError(name, "이미 목록에 있습니다."); return; }
        if (await save(name, { [field]: [...settings[field], path] })) input.value = "";
      });
      input.addEventListener("keydown", (event) => { if (event.key === "Enter") { stop(event); add.click(); } });
      // The folder window of Windows (docs/CEF_R5_CONTEXT.md 3): what the user chooses there goes the way a typed path goes.
      const pick = h(doc, "button", { cls: "small-button access-pick", text: "폴더 더하기…", attrs: { type: "button", "aria-label": `${title} 더하기`, "data-role": `access-${name}-pick` } });
      pick.addEventListener("click", async () => {
        if (!settings || saving || picking) return;
        picking = true;
        showError(name, "");
        paintDisabled();
        const reply = await quiet({ type: "ai_pick_folder" });
        picking = false;
        paintDisabled();
        if (!reply || !reply.ok) { showError(name, str(reply && reply.error) || "폴더 고르기 창을 열지 못했습니다."); return; }
        const path = isObj(reply.folder) ? str(reply.folder.path) : "";
        if (!path) return; // the window was closed without a choice
        input.value = path;
        add.click();
      });
      // The folder window is the way to add a folder; the field for a path typed by hand is folded away under it.
      const typed = h(doc, "details", { cls: "access-typed", attrs: { "data-role": `access-${name}-typed` } }, [
        h(doc, "summary", { text: "경로 직접 입력" }),
        h(doc, "div", { cls: "row-actions access-add" }, [input, add]),
      ]);
      const block = h(doc, "div", { cls: "access-block", attrs: { "data-role": `access-${name}` } }, [
        h(doc, "h4", { text: title }), h(doc, "p", { cls: "muted", text }), list, empty,
        h(doc, "div", { cls: "access-pick-line" }, [pick]), typed, errorLine(name),
      ]);
      function paintRoots() {
        const paths = settings[field];
        reconcile(list, paths.map((path) => {
          const remove = h(doc, "button", { cls: "small-button is-danger", text: "빼기", attrs: { type: "button", "aria-label": `${path} 빼기`, "data-role": `access-${name}-remove` } });
          remove.addEventListener("click", () => save(name, { [field]: settings[field].filter((item) => item !== path) }));
          return h(doc, "li", { cls: "access-row ui-row ui-row-static", attrs: { "data-role": `access-${name}-row` } }, [h(doc, "code", { text: path, attrs: { dir: "ltr" } }), remove]);
        }));
        empty.hidden = paths.length > 0;
      }
      return { block, paintRoots, controls: [input, add, pick] };
    }
    const readBlock = rootsBlock("readable_roots", "read", "읽기 폴더", "에이전트가 이 폴더의 파일을 볼 수 있습니다");
    const writeBlock = rootsBlock("writable_roots", "write", "쓰기 폴더", "에이전트가 이 폴더에서 파일을 만들고 고치고 지울 수 있습니다. 목록을 작게 유지하세요.");

    // tool rules
    const actionSelect = (label, role) => {
      const select = h(doc, "select", { attrs: { "aria-label": label, "data-role": role } }, TOOL_ACTIONS.map((a) => { const o = h(doc, "option", { text: a.label }); o.value = a.value; return o; }));
      select.value = "ask";
      return select;
    };
    const ruleList = h(doc, "ul", { cls: "access-list", attrs: { "aria-label": "도구 규칙", "data-role": "access-rule-list" } });
    const ruleEmpty = h(doc, "p", { cls: "muted", text: "등록된 규칙이 없습니다.", attrs: { "data-role": "access-rule-empty" } });
    const ruleInput = h(doc, "input", { cls: "access-input", attrs: { type: "text", "aria-label": "도구 이름 또는 글롭", placeholder: TOOL_HINT, "data-role": "access-rule-input" } });
    const ruleAction = actionSelect("동작", "access-rule-action");
    const ruleAdd = h(doc, "button", { cls: "small-button", text: "더하기", attrs: { type: "button", "data-role": "access-rule-add" } });
    ruleAdd.addEventListener("click", async () => {
      const pattern = ruleInput.value.trim();
      if (!pattern) { showError("rules", "도구 이름이나 글롭을 입력하세요."); return; }
      const rules = settings.tool_rules.some((rule) => rule.pattern === pattern)
        ? settings.tool_rules.map((rule) => (rule.pattern === pattern ? { pattern, action: ruleAction.value } : rule))
        : [...settings.tool_rules, { pattern, action: ruleAction.value }];
      if (await save("rules", { tool_rules: rules })) ruleInput.value = "";
    });
    ruleInput.addEventListener("keydown", (event) => { if (event.key === "Enter") { stop(event); ruleAdd.click(); } });
    const rulesBlock = h(doc, "div", { cls: "access-block", attrs: { "data-role": "access-rules" } }, [
      h(doc, "p", { cls: "muted", text: "규칙 우선순위: 막기가 묻기보다 먼저, 그다음 허용.", attrs: { "data-role": "access-rule-note" } }),
      ruleList, ruleEmpty,
      h(doc, "div", { cls: "row-actions access-add" }, [ruleInput, ruleAction, ruleAdd]), errorLine("rules"),
    ]);
    function paintRules() {
      reconcile(ruleList, settings.tool_rules.map((rule, index) => {
        const select = actionSelect(`${rule.pattern} 동작`, "access-rule-select");
        select.value = rule.action;
        select.addEventListener("change", () => save("rules", { tool_rules: settings.tool_rules.map((item, at) => (at === index ? { pattern: item.pattern, action: select.value } : item)) }));
        const remove = h(doc, "button", { cls: "small-button is-danger", text: "빼기", attrs: { type: "button", "aria-label": `${rule.pattern} 빼기`, "data-role": "access-rule-remove" } });
        remove.addEventListener("click", () => save("rules", { tool_rules: settings.tool_rules.filter((_, at) => at !== index) }));
        return h(doc, "li", { cls: "access-row ui-row ui-row-static", attrs: { "data-role": "access-rule-row" } }, [h(doc, "code", { text: rule.pattern, attrs: { dir: "ltr" } }), select, remove]);
      }));
      ruleEmpty.hidden = settings.tool_rules.length > 0;
    }

    const filePart = h(doc, "div", { cls: "access-part" }, [h(doc, "h3", { text: "파일 권한" }), readBlock.block, writeBlock.block]);
    const modePart = h(doc, "div", { cls: "access-part" }, [h(doc, "h3", { text: "기본 권한" }), modeGroup, errorLine("mode")]);
    const toolPart = h(doc, "div", { cls: "access-part" }, [h(doc, "h3", { text: "도구 권한" }), rulesBlock]);
    const followPart = h(doc, "div", { cls: "access-part", attrs: { "data-role": "access-follow-up-part" } }, [
      h(doc, "h3", { text: "후속 입력 방식" }),
      h(doc, "p", { cls: "muted", text: FOLLOW_UP_NOTE, attrs: { "data-role": "access-follow-up-note" } }),
      followGroup, errorLine("follow_up"),
    ]);
    body.appendChild(modePart);
    body.appendChild(followPart);
    body.appendChild(runControls.budgetPart);
    body.appendChild(runControls.resumePart);
    body.appendChild(h(doc, "div", { cls: "access-part", attrs: { "data-role": "access-notices-part" } }, [
      h(doc, "h3", { text: "알림" }),
      h(doc, "p", { cls: "muted", text: NOTICE_NOTE, attrs: { "data-role": "access-notices-note" } }),
      h(doc, "div", { cls: "access-checks" }, noticeLabels), errorLine("notices"), soundPart,
    ]));
    body.appendChild(filePart);
    body.appendChild(toolPart);
    body.appendChild(dialog.el);

    function paintDisabled() {
      soundPick.disabled = saving || picking || savingSound;
      soundReset.disabled = soundPick.disabled;
      soundPreview.disabled = soundPick.disabled || previewing;
      runControls.setDisabled(saving || picking);
      for (const item of [...modeButtons, ...followButtons, ...noticeBoxes, ruleAdd, ruleInput, ruleAction, ...readBlock.controls, ...writeBlock.controls]) item.disabled = saving || picking;
    }
    function paint() {
      loadingEl.hidden = loadState !== "loading";
      failBox.hidden = loadState !== "error";
      setText(loadErrorEl, loadError);
      body.hidden = loadState !== "ready" || !settings;
      if (body.hidden) return;
      modeButtons.forEach((item, index) => item.setAttribute("aria-checked", String(PERMISSION_MODES[index].value === settings.default_permission_mode)));
      followButtons.forEach((item, index) => item.setAttribute("aria-checked", String(FOLLOW_UPS[index].value === settings.follow_up_behavior)));
      runControls.paint(settings);
      noticeBoxes.forEach((box, index) => { box.checked = settings[NOTICES[index].field] === true; });
      setText(soundName, soundFile || "Windows 기본 알림음");
      setText(soundPick, soundFile ? "소리 파일 바꾸기…" : "소리 파일 선택…");
      soundReset.hidden = !soundFile;
      readBlock.paintRoots();
      writeBlock.paintRoots();
      paintRules();
      paintDisabled();
    }

    async function load() {
      loadState = "loading";
      loadError = "";
      paint();
      const reply = await ctrl.send({ type: "ai_permission_settings_get" });
      if (reply && reply.ok && isObj(reply.settings)) {
        settings = normalizeAccess(reply.settings);
        soundFile = str(reply.completion_sound_file);
        loadState = "ready";
      }
      else { loadState = "error"; loadError = str(reply && reply.error, "접근 권한을 불러오지 못했습니다."); }
      paint();
    }

    el.hidden = true;
    return {
      el,
      // Visible only when the core reports agent settings; loads them the first time.
      render(snap) {
        const on = !!snap.ai.agent_settings;
        el.hidden = !on;
        if (!on) { loadState = "idle"; settings = null; return; }
        if (loadState === "idle") load();
      },
      load,
      settings: () => settings,
    };
  }

  const api = {
    FINAL_CONFIRM_KEY, PERMISSION_MODES, FINAL_CHOICES, TOOL_ACTIONS, TOOL_HINT, DRAFT_NOTE, SUSPENSION_KINDS, GUARD_MS,
    readFinalConfirm, writeFinalConfirm, normalizeSuspension, normalizeAccess, maskUrl,
    createPermissionControl, createSuspensionCards, createAccessSettings, createAgentRunSettings, fullAccessDialog, createQueueClearDialog,
    FOLLOW_UPS, FOLLOW_UP_NOTE, QUEUE_CLEAR, FULL_ACCESS, completionSoundCommand,
  };
  r.NaruSessionCards = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
