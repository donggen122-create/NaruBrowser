import { button, h, reconcile, setText } from "./dom.js";
import { composerToolsApi, sessionAttachApi, sessionCardsApi } from "./legacy.js";
import { offeredProjects, projectLabel } from "./projects.js";
import { QUEUE, queueFull } from "./queue-state.js";
import { LIMITS, MENU_SEARCH_FROM, PROVIDERS, arr, chars, providerName, str } from "./shared.js";
import {
  THINKING_LEVELS,
  THINKING_NAMES,
  activeSubagent,
  archivedActive,
  busy,
  canEdit,
  isConnected,
  newRuntime,
  providerInfo,
  unmovedActive,
  v1Draft,
  v1Session,
} from "./state.js";

// ---- composer ------------------------------------------------------------------------

const claudeText = (ai) => ai.provider === "claude-code" &&
  !!(v1Session(ai) || (v1Draft(ai) && (!ai.workspace.active_id || ai.sidePanel?.draft)));

// One rounded box (docs/CEF_UI_OVERHAUL.md 6.1): the waiting card (when there is one), the chip row, the text
// input and the tool row. In the new runtime (a v1 conversation, or a new conversation of an agent core) the
// tool row holds "+", the final-confirmation choice, the project, the model and the round send button; in the
// old runtime it holds only "취소" and the worded send button.
// opts: { rows, win, chrome, openSettings(section), onSent, urlApi, FileCtor, guardActiveConversation, panelDrafts, draftStorage }.
function composer(doc, ctrl, opts = {}) {
  const T = composerToolsApi();
  const input = h(doc, "textarea", {
    cls: "ui-composer-input composer-input",
    attrs: { rows: opts.rows || "3", maxlength: String(LIMITS.prompt), "aria-label": "메시지", "data-role": "prompt", placeholder: "메시지를 입력하세요" },
  });
  const drafts = opts.panelDrafts || new Map();
  const pendingSends = new Map();
  const seenDraftOwners = new Set();
  let editedDuringRestore = opts.draftStorage ? new Set() : null;
  const draftStorageErrors = new Set();
  // undefined means the first workspace has not loaded, null means it has no selected conversation.
  let draftOwner;
  let draftScope = 0;
  // The send button shows an arrow (or the stop square) and keeps its wording for screen readers; where the
  // wording is the point (the old runtime, an answer to a waiting card) it shows the words.
  const sendIcon = T ? T.iconSlot(doc, null, 16) : null;
  const sendLabel = h(doc, "span", { cls: "composer-send-label", text: "보내기" });
  const send = h(doc, "button", { cls: "ui-button ui-button--solid composer-send", attrs: { type: "submit", "aria-label": "보내기", "data-role": "send" } }, [...(sendIcon ? [sendIcon.el] : []), sendLabel]);
  const cancel = button(doc, "취소", () => ctrl.send({ type: "ai_cancel" }), "ui-button ui-button--outline", "cancel");
  const note = h(doc, "p", { cls: "composer-note is-error", attrs: { "data-role": "composer-note" } });
  const claudeNote = h(doc, "p", { cls: "composer-note", text: "첨부한 탭의 내용을 Claude가 읽을 때마다 승인이 필요합니다.", attrs: { "data-role": "claude-text-note" } });
  const routineNote = h(doc, "p", { cls: "composer-note", attrs: { "data-role": "routine-busy" } });
  const fullNote = h(doc, "p", { cls: "composer-note is-error", attrs: { "data-role": "queue-full" } });
  const draftStorageNote = opts.draftStorage ? h(doc, "p", {
    cls: "composer-note", text: "이 탭에서 초안을 복원할 수 없습니다.", attrs: { role: "status", "data-role": "draft-storage-note" },
  }) : null;
  note.hidden = true;
  claudeNote.hidden = true;
  fullNote.hidden = true;
  routineNote.hidden = true;
  if (draftStorageNote) draftStorageNote.hidden = true;
  const setNote = (text) => { setText(note, text); note.hidden = !text; };
  const openSettings = (section) => { if (opts.openSettings) opts.openSettings(section); };
  const connectButton = button(doc, "연결", () => ctrl.send({ type: "ai_connect", provider: ctrl.snapshot().ai.provider }), "ui-button ui-button--outline ui-button--sm", "composer-connect");
  const settingsButton = button(doc, "설정에서 계정 보기", () => openSettings("accounts"), "ui-button ui-button--sm", "open-settings");
  const hintText = h(doc, "span", { cls: "ui-notice-text", attrs: { "data-role": "hint-text" } });
  const hint = h(doc, "div", { cls: "ui-notice ui-notice--quiet connect-hint", attrs: { "data-role": "connect-hint" } }, [...(T ? [T.icon(doc, "info", 16)] : []), hintText, connectButton, settingsButton]);
  const skillMenu = h(doc, "ul", { cls: "skill-menu", attrs: { role: "listbox", "aria-label": "스킬", "data-role": "skill-menu" } });
  skillMenu.hidden = true;
  // v1 only: the permission mode and the final confirmation; question / confirmation / approval cards wait in the box
  // (docs/CEF_R4_PERMISSIONS.md). Without session-cards.js the composer works as before.
  const cardsApi = sessionCardsApi();
  const perm = cardsApi ? cardsApi.createPermissionControl(doc, ctrl, {
    win: opts.win, v1Session, textOnly: claudeText, openSettings, focusAfter: () => (attach ? attach.addButton : null), onChange: () => paintTools(),
  }) : null;
  // A new message while the queue is paused asks what happens to the waiting ones (docs/CEF_R9_SESSIONS.md 3).
  const clearDialog = cardsApi && cardsApi.createQueueClearDialog ? cardsApi.createQueueClearDialog(doc) : null;
  const cards = cardsApi ? cardsApi.createSuspensionCards(doc, ctrl, {
    input, win: opts.win, now: opts.now, v1Session, onInput: () => repaintSend(), scope: () => form,
    normalDraft: () => drafts.get(draftOwner)?.text || "",
  }) : null;
  // v1 only (docs/CEF_R5_CONTEXT.md): chips above the input, the "+" button leading the tool row, the "@" tab menu.
  const attachApi = sessionAttachApi();
  const attach = attachApi ? attachApi.createAttachments(doc, ctrl, {
    win: opts.win, chrome: opts.chrome, input, allowRegion: opts.allowRegion, urlApi: opts.urlApi, FileCtor: opts.FileCtor,
    isActive: (ai) => newRuntime(ai),
    textOnly: claudeText,
    waiting: () => (cards ? cards.kind() : null),
    locked: () => locked(),
    onChange: () => repaintSend(),
    onMenuChange: () => { if (plusMenu) plusMenu.refresh(false); },
  }) : null;

  // ---- tool row of the new runtime: "+" menu, project, model ----
  const projectButton = T ? T.toolButton(doc, { icon: "project", label: "프로젝트", role: "project-button" }) : null;
  const projectWrap = h(doc, "div", { cls: "composer-tool", attrs: { "data-role": "project-control" } }, projectButton ? [projectButton.el] : []);
  const modelButton = T ? T.toolButton(doc, { icon: "sparkle", label: "모델", role: "model-button", cls: "ui-tool--model" }) : null;
  const modelWrap = h(doc, "div", { cls: "composer-tool composer-tool--model", attrs: { "data-role": "model-control" } }, modelButton ? [modelButton.el] : []);
  projectWrap.hidden = true;
  modelWrap.hidden = true;

  // The project of the conversation: what "프로젝트로 옮기기" of the header menu sends (shell-frame.js).
  function assignProject(id) {
    const snap = ctrl.snapshot();
    const w = snap.ai.workspace;
    const now = w.projects.some((p) => p.id === w.project_id) ? w.project_id : "";
    if (!w.active_id || !canEdit(snap) || id === now) return;
    ctrl.send({ type: "ai_assign_project", id: w.active_id, project_id: id || null });
  }
  function projectItems(role) {
    const snap = ctrl.snapshot();
    const w = snap.ai.workspace;
    const now = w.projects.some((p) => p.id === w.project_id) ? w.project_id : "";
    const off = !canEdit(snap) || !w.active_id;
    const offered = offeredProjects(w, now);
    const list = [{ id: "", name: "프로젝트 없음" }, ...offered.map((p) => ({ id: p.id, name: projectLabel(p) }))].map((p) => ({
      id: p.id, label: p.name, role: "radio", group: "project", checked: p.id === now, disabled: off, dataRole: role, onSelect: () => assignProject(p.id),
    }));
    return offered.length > MENU_SEARCH_FROM ? [{ type: "search", placeholder: "프로젝트 검색", label: "프로젝트 검색" }, ...list] : list;
  }
  const projectKey = () => {
    const snap = ctrl.snapshot();
    const w = snap.ai.workspace;
    return JSON.stringify([w.active_id, w.project_id, canEdit(snap), w.projects.map((p) => [p.id, str(p.name), p.archived === true])]);
  };
  // The model and service switches both use the selection command of the old runtime.
  function selectModel(id) {
    const { ai } = ctrl.snapshot();
    if (ai.sidePanel || busy(ai) || id === ai.model || !ai.models.some((item) => item.id === id)) return;
    ctrl.send({ type: "ai_select", provider: ai.provider, model: id });
  }
  function alternateProviders(ai) {
    if (!newRuntime(ai) || !ai.workspace.ready || ai.sidePanel || busy(ai) || activeSubagent(ai)) return [];
    const session = v1Session(ai);
    const activeId = ai.workspace.active_id;
    if (pendingSends.has(activeId)) return [];
    if (activeId) {
      const conversation = ai.workspace.conversations.find((item) => item.id === activeId);
      if (!conversation || conversation.archived || conversation.migrated === false || conversation.routine_run || conversation.routine_home ||
          session?.status !== "idle" || session.run_id || arr(session.queued).length) return [];
    }
    return PROVIDERS.filter((provider) => provider !== ai.provider && isConnected(ai, provider));
  }
  function selectProvider(provider, id) {
    const { ai } = ctrl.snapshot();
    if (ai.workspace.active_id !== id || !alternateProviders(ai).includes(provider)) return;
    ctrl.send({ type: "ai_select", provider, model: "" });
  }
  // What the model menu shows besides the model: the effort in use and the fast mode, of the open session or,
  // for a draft, or the account default when starting a fresh session.
  function modelOptions(ai) {
    const model = ai.models.find((item) => item.id === ai.model) || null;
    const listed = model && Array.isArray(model.thinking_levels) ? THINKING_LEVELS.filter((level) => model.thinking_levels.includes(level)) : [];
    const session = v1Session(ai);
    const defaults = ai.agent_settings || {};
    const chosen = session ? session.thinking_level : defaults.default_thinking_level;
    const real = session ? session.effective_thinking_level : null;
    // Nothing chosen is "자동", whatever the model then does by itself; a choice the model does not list shows as
    // the level that is really sent.
    const level = !chosen ? "auto" : listed.includes(chosen) ? chosen : listed.includes(real) ? real : "auto";
    // What "자동" amounts to for this model, when the model list says it.
    const own = model && listed.includes(model.default_thinking_level) ? model.default_thinking_level : null;
    const fastSupported = !!model && model.supports_fast_mode === true;
    const fast = fastSupported && (session ? session.fast_mode === true : defaults.default_fast_mode === true);
    return { session, listed, level, own, fastSupported, fast };
  }
  // Changes the effort or the fast mode: of the open session, and of the account default, so the next new conversation
  // starts from the same choice (as the model does: what is picked in the composer stays picked). With no session yet
  // only the default changes. Allowed during a run (it applies from the next model call). A failure shows the notice
  // of the command, the default is left alone and the menu is built again from the state.
  async function setModelOption(field, value) {
    const { ai } = ctrl.snapshot();
    if (ai.sidePanel?.draft || !newRuntime(ai) || claudeText(ai)) return;
    const session = v1Session(ai);
    const asDefault = { type: "ai_permission_settings_set", [field === "thinking_level" ? "default_thinking_level" : "default_fast_mode"]: value };
    let reply = await ctrl.send(session ? { type: "ai_session_set", conversation_id: session.id, [field]: value } : asDefault);
    if (reply && reply.ok && session && !ai.sidePanel) reply = await ctrl.send(asDefault);
    if (!reply || !reply.ok) { if (modelMenu) modelMenu.refresh(true); }
  }
  function modelOptionItems(ai) {
    if (!newRuntime(ai) || claudeText(ai)) return [];
    const now = modelOptions(ai);
    /** @type {({ type: "separator" } | { type: "heading", label: string } | {
     *   id: string, label: string, role: string, group: string, checked: boolean,
     *   dataRole: string, attrs: Record<string, string>, onSelect: () => void
     * } | {
     *   id: string, label: string, type: "switch", checked: boolean,
     *   dataRole: string, attrs: Record<string, string>, onChange: (checked: boolean) => void
     * })[]} */
    const items = [
      { type: "separator" },
      { type: "heading", label: "추론 강도" },
      ...["auto", ...now.listed].map((level) => ({
        id: level, label: level === "auto" ? (now.own ? `자동 (${THINKING_NAMES[now.own]})` : "자동") : THINKING_NAMES[level], role: "radio", group: "effort", checked: level === now.level, dataRole: "effort-option", attrs: { "data-level": level },
        onSelect: () => { if (level !== now.level) setModelOption("thinking_level", level === "auto" ? null : level); },
      })),
    ];
    if (now.fastSupported) {
      items.push({ type: "heading", label: "옵션" }, {
        id: "fast", label: "빠른 모드", type: "switch", checked: now.fast, dataRole: "fast-mode", attrs: { title: "훨씬 빠르지만 사용량을 더 씁니다" },
        onChange: (checked) => setModelOption("fast_mode", checked),
      });
    }
    return items;
  }
  function modelItems() {
    const { ai } = ctrl.snapshot();
    const off = busy(ai) || !!ai.sidePanel;
    const missing = ai.model && !ai.models.some((item) => item.id === ai.model) ? ai.model : "";
    const list = ai.models.map((item) => ({
      id: item.id, label: str(item.name, item.id), role: "radio", group: "model", checked: item.id === ai.model, disabled: off, dataRole: "model-option", onSelect: () => selectModel(item.id),
    }));
    if (missing) list.unshift({ id: missing, label: `${missing} · 사용 불가`, role: "radio", group: "model", checked: true, disabled: true, dataRole: "model-option" });
    if (!list.length) list.push({ id: "", label: "사용 가능한 모델 없음", disabled: true, dataRole: "model-empty" });
    const providers = alternateProviders(ai);
    const id = ai.workspace.active_id;
    return [
      ...(ai.models.length > MENU_SEARCH_FROM ? [{ type: "search", placeholder: "모델 검색", label: "모델 검색" }] : []),
      ...list,
      ...modelOptionItems(ai),
      ...(providers.length ? [{ type: "separator" }, { type: "heading", label: "서비스 변경" }, ...providers.map((provider) => ({
        id: provider, label: providerName(provider), dataRole: "composer-provider-option", onSelect: () => selectProvider(provider, id),
      }))] : []),
      { type: "separator" },
      { id: "settings", label: "설정", external: true, dataRole: "model-settings", onSelect: () => openSettings("accounts") },
    ];
  }
  const modelKey = () => {
    const { ai } = ctrl.snapshot();
    const now = modelOptions(ai);
    return JSON.stringify([ai.provider, ai.model, busy(ai), ai.models.map((item) => [item.id, str(item.name, item.id), item.thinking_levels, item.supports_fast_mode === true]), newRuntime(ai), ai.workspace.active_id, alternateProviders(ai), now.listed, now.level, now.own, now.fastSupported, now.fast]);
  };
  // "+": the permission mode and the project in submenus, then what can be attached.
  function plusItems() {
    const attachmentItems = attach ? attach.menuItems() : [];
    if (claudeText(ctrl.snapshot().ai)) return attachmentItems;
    const state = perm ? perm.state() : null;
    const items = [];
    if (state) {
      items.push({
        id: "permission", label: "권한", icon: "shield", meta: state.label, disabled: state.locked, dataRole: "perm-button", attrs: { "data-mode": state.mode },
        submenuRole: "perm-menu", submenu: perm.modeItems(),
      });
    }
    if (!ctrl.snapshot().ai.sidePanel) items.push({ id: "project", label: "프로젝트", icon: "project", dataRole: "plus-project", submenuRole: "plus-project-menu", submenu: projectItems("plus-project-option") });
    if (attachmentItems.length) items.push({ type: "separator" }, ...attachmentItems);
    return items;
  }
  const plusKey = () => JSON.stringify([perm ? perm.key() : null, attach ? attach.menuKey() : null, projectKey()]);
  const plusMenu = T && attach ? T.menuButton(doc, { button: attach.addButton, parent: attach.addEl, placement: "top-start", label: "추가", dataRole: "attach-add-menu", win: opts.win, items: plusItems, key: plusKey }) : null;
  const projectMenu = projectButton ? T.menuButton(doc, { button: projectButton.el, parent: projectWrap, placement: "top-start", label: "프로젝트", dataRole: "project-menu", win: opts.win, items: () => projectItems("project-option"), key: projectKey }) : null;
  const modelMenu = modelButton ? T.menuButton(doc, { button: modelButton.el, parent: modelWrap, placement: "top-end", label: "모델", dataRole: "model-menu", win: opts.win, items: modelItems, key: modelKey }) : null;
  const toolMenus = [[plusMenu, attach ? attach.addButton : null], [projectMenu, projectButton && projectButton.el], [modelMenu, modelButton && modelButton.el]].filter(([menu]) => menu);

  // Labels and states of the project and model buttons, and the entries of the three menus.
  function paintTools() {
    const snap = ctrl.snapshot();
    const { ai } = snap;
    const modern = newRuntime(ai);
    projectWrap.hidden = !modern || !!ai.sidePanel;
    modelWrap.hidden = !modern;
    if (!modern) { for (const [menu] of toolMenus) if (menu.isOpen()) menu.close(); return; }
    const waiting = cards ? cards.kind() : null; // while a card waits the row stays, its controls rest
    const w = ai.workspace;
    const project = w.projects.find((p) => p.id === w.project_id) || null;
    if (projectButton) {
      const name = project ? str(project.name) || "이름 없는 프로젝트" : "";
      projectButton.setLabel(name || "프로젝트");
      projectButton.setName("프로젝트", name || "프로젝트 없음");
      projectButton.el.disabled = !canEdit(snap) || !w.active_id || !!waiting;
    }
    if (modelButton) {
      const model = ai.models.find((item) => item.id === ai.model) || null;
      const name = model ? str(model.name, model.id) : ai.model;
      const now = modelOptions(ai);
      const extra = claudeText(ai) ? "" : (now.level !== "auto" ? ` · ${THINKING_NAMES[now.level]}` : "") + (now.fast ? " · 빠름" : "");
      modelButton.setLabel((name || "모델") + extra);
      modelButton.setName("모델", (name || "없음") + extra);
      // The menu stays reachable during a run: the models rest in it, the effort and the fast mode apply from the next model call.
      modelButton.el.disabled = !!ai.login_busy || !!waiting || ai.sidePanel?.draft === true;
    }
    for (const [menu, trigger] of toolMenus) {
      if (menu.isOpen() && trigger && (trigger.disabled || trigger.hidden)) menu.close();
      menu.refresh(false);
    }
  }

  const dictation = globalThis.NaruDictation?.createDictation(doc, {
    win: opts.win, input, icon: () => T?.icon(doc, "mic", 16),
    onInput: () => input.dispatchEvent(new (opts.win || globalThis).Event("input", { bubbles: true })),
  });
  const notes = h(doc, "div", { cls: "composer-notes", attrs: { "data-role": "composer-notes" } }, [claudeNote, note, routineNote, fullNote, ...(draftStorageNote ? [draftStorageNote] : []), ...(perm ? [perm.errorEl] : []), ...(dictation ? [dictation.status] : [])]);
  const toolRow = h(doc, "div", { cls: "ui-composer-tools composer-tools", attrs: { "data-role": "composer-tools" } }, [
    ...(attach ? [attach.addEl] : []), ...(perm ? [perm.el] : []), projectWrap, h(doc, "span", { cls: "ui-spacer" }), modelWrap, cancel, ...(dictation ? [dictation.button] : []), send,
  ]);
  // The tab list ("@", "열린 탭 추가") opens above the box without moving it: it is laid over what is above (session-attach.css).
  const field = attach ? h(doc, "div", { cls: "composer-field", attrs: { "data-role": "composer-field" } }, [attach.menuEl, input]) : input;
  const box = h(doc, "div", { cls: "ui-composer composer-box", attrs: { "data-role": "composer-box" } }, [
    ...(cards ? [cards.el] : []), ...(attach ? [attach.chipsEl] : []), field, skillMenu, notes, toolRow,
  ]);
  // The box is a size container, so a fixed layer inside it would be laid out against the box: the full-access
  // dialog stays outside, next to it.
  const form = h(doc, "form", { cls: "composer", attrs: { "data-role": "composer" } }, [hint, box, ...(perm ? [perm.dialogEl] : []), ...(clearDialog ? [clearDialog.el] : [])]);
  if (attach) attach.watch(form);

  function showDraftStorageStatus() {
    if (draftStorageNote) draftStorageNote.hidden = !draftStorageErrors.has(draftOwner);
  }

  function watchDraftSave(id, draft, operation) {
    if (!operation) return;
    void operation.then((result) => {
      if (drafts.get(id) !== draft) return;
      if (result?.ok) draftStorageErrors.delete(id);
      else if (result?.storageFailed) draftStorageErrors.add(id);
      showDraftStorageStatus();
    });
  }

  function writeDraft(id, draft, persist = true) {
    const previousText = drafts.get(id)?.text || "";
    const text = draft?.text || "";
    if (text && !draft.version && opts.draftStorage) draft = { text, version: opts.draftStorage.version() };
    if (draft) drafts.set(id, draft);
    else drafts.delete(id);
    if (previousText !== text) {
      editedDuringRestore?.add(id);
      if (persist && opts.draftStorage) {
        watchDraftSave(id, drafts.get(id), opts.draftStorage.edit(id, draft));
      } else if (!text) {
        draftStorageErrors.delete(id);
        showDraftStorageStatus();
      }
    }
  }

  function rememberDraft() {
    if (draftOwner === undefined || cards?.kind()) return;
    const text = input.value;
    if (text !== (drafts.get(draftOwner)?.text || "")) writeDraft(draftOwner, { text });
  }

  function renderDraft(workspace) {
    rememberDraft();
    // A panel binding changes immediately, even while its session is being loaded.
    if (!workspace.ready && !opts.panelDrafts) return;
    const owner = workspace.active_id;
    if (owner !== draftOwner) {
      const previous = draftOwner;
      const send = pendingSends.get(previous);
      if (send?.createsConversation && !send.departure) send.departure = { draft: drafts.get(previous) };
      draftOwner = owner;
      draftScope += 1;
      showDraftStorageStatus();
      if (previous === undefined && input.value !== "") rememberDraft(); // prefilled by the new tab before the first workspace state
      else {
        input.value = drafts.get(owner)?.text || "";
        if (clearDialog?.isOpen()) clearDialog.close();
        setNote("");
      }
    }
    if (!opts.guardActiveConversation) return; // a panel's side chats are never in the full workspace list
    if (owner !== null) seenDraftOwners.add(owner);
    if (!workspace.query) {
      const existing = new Set(workspace.conversations.map((conversation) => conversation.id));
      for (const id of seenDraftOwners) {
        if (id === owner || existing.has(id)) continue;
        seenDraftOwners.delete(id);
        writeDraft(id);
      }
    }
  }

  function acceptSend(source, createdId) {
    rememberDraft();
    const current = drafts.get(source.id);
    if (current === source.draft) {
      writeDraft(source.id, null, false); // the worker removes the matching submitted version
      if (draftOwner === source.id && !cards?.kind()) input.value = "";
    } else if (createdId && current?.text && !drafts.has(createdId) && (!source.departure || source.departure.draft === current)) {
      // A first send creates the destination. Carry subsequent typing only to the conversation the core names.
      writeDraft(createdId, current, false);
      writeDraft(source.id, null, false);
      watchDraftSave(createdId, current, opts.draftStorage?.move(source.id, createdId, current));
      if (!cards?.kind()) {
        if (draftOwner === createdId) input.value = current.text;
        else if (draftOwner === source.id) input.value = "";
      }
    }
  }

  // While an answer runs the input stays open: a send goes to the queue (docs/CEF_C10_QUEUE.md).
  function locked() {
    const { ai } = ctrl.snapshot();
    // A conversation that could not be moved is read only until a retry moves it.
    // The conversation of a subagent is written to by the conversation that started it only.
    return !ai.workspace.ready || !isConnected(ai) || !ai.model || unmovedActive(ai) || !!activeSubagent(ai) || archivedActive(ai);
  }
  // v1 runtime: running comes from the session state; the queue is the core's (docs/CEF_R2_AGENT_RUNTIME.md 8.1).
  // A waiting card (question, confirmation, approval) is not a running turn: no Stop button while it is open.
  const v1Running = (ai) => { const session = v1Session(ai); return !!session && session.status === "running" && !(cards && cards.kind()); };
  const v1CanStop = (ai) => {
    const session = v1Session(ai);
    return v1Running(ai) || (!!session && session.status === "idle" && !(cards && cards.kind()) &&
      arr(session.subagents).some((child) => child && child.background === true && (child.status === "running" || child.status === "waiting_approval")));
  };
  // What Enter does with a message sent while a run goes on: the setting of the core (default: queue).
  const followUpSteers = (ai) => !!ai.agent_settings && ai.agent_settings.follow_up_behavior === "steer";
  const active = (ai) => ai.running || ai.agent.running;
  const working = (ai) => active(ai) || !!(ai.routines && ai.routines.running);
  const blocked = (ai) => (v1Session(ai) ? false : queueFull(ai));
  // Nothing typed and no chip that counts as content (a tab chip alone is not content, docs/CEF_R5_CONTEXT.md 6.1).
  const draftEmpty = () => input.value.trim() === "" && !(attach && attach.hasContent());
  // Wording and picture of the send button. v1: "중지" (the square) with an empty draft while work is active,
  // "대기열에 추가" (or "끼워 넣기" when Enter steers) with a draft; the words of a waiting card are shown as words.
  function paintSend(ai) {
    const v1 = v1Session(ai);
    let label;
    let picture = null;
    let tip = "";
    if (v1) {
      const answer = cards ? cards.sendLabel() : null;
      const running = v1Running(ai);
      const stops = draftEmpty() && v1CanStop(ai);
      const steers = followUpSteers(ai);
      label = answer || (stops ? "중지" : running ? (steers ? "끼워 넣기" : "대기열에 추가") : "보내기");
      picture = answer ? null : stops ? "stop" : "arrow-up";
      send.setAttribute("data-mode", stops ? "stop" : running ? "queue" : "send");
      tip = running ? (steers ? "Enter와 Ctrl+Enter: 진행 중인 실행에 끼워 넣기" : "Enter: 대기열에 추가, Ctrl+Enter: 바로 끼워 넣기") : answer ? "" : label;
    } else {
      // A message to a conversation that will become v1 does not wait for a routine: sessions run side by side.
      const draft = v1Draft(ai);
      label = (draft ? active(ai) : working(ai)) ? "대기열에 추가" : ai.agent.enabled && !claudeText(ai) ? (ai.agent.mode === "act" ? "페이지 조작 시작" : ai.agent.mode === "navigate" ? "탭 작업 시작" : "조사 시작") : "보내기";
      picture = draft ? "arrow-up" : null;
      tip = draft ? label : "";
      if (send.getAttribute("data-mode") !== null) send.setAttribute("data-mode", "");
    }
    setText(sendLabel, label);
    if (send.getAttribute("aria-label") !== label) send.setAttribute("aria-label", label);
    if ((send.getAttribute("title") || "") !== tip) send.setAttribute("title", tip);
    const round = !!picture && !!sendIcon;
    if (sendIcon) sendIcon.set(round ? picture : null);
    const labelClass = "composer-send-label" + (round ? " ui-sr-only" : "");
    if (sendLabel.className !== labelClass) sendLabel.className = labelClass;
    const sendClass = "ui-button ui-button--solid composer-send" + (round ? " is-round" : "");
    if (send.className !== sendClass) send.className = sendClass;
  }
  function repaintSend() {
    rememberDraft();
    sync();
    paintSend(ctrl.snapshot().ai);
  }
  function sync() {
    const { ai } = ctrl.snapshot();
    const stop = draftEmpty() && v1CanStop(ai);
    // An approval card stands in the place of the input: nothing can be sent from under it.
    const approval = !!cards && cards.kind() === "approval";
    send.disabled = locked() || ai.sidePanel?.submitting === true || pendingSends.has(draftOwner) || blocked(ai) || approval || (draftEmpty() && !stop) || !!(attach && attach.uploading());
  }

  // opts.stop lets the send button stop active work when the draft is empty.
  async function submit(submitOpts = {}) {
    dictation?.cancel();
    // While a card waits the text answers it (question: the answer, confirmation: instructions); it is never a new message.
    if (cards && cards.kind()) { await cards.submitText({ ctrl: submitOpts.steer === true }); sync(); return; }
    const initial = ctrl.snapshot().ai;
    if (draftOwner === undefined || draftOwner !== initial.workspace.active_id || pendingSends.has(draftOwner)) return;
    rememberDraft();
    const sideDraft = initial.sidePanel?.draft === true;
    const source = {
      id: draftOwner, scope: draftScope, draft: drafts.get(draftOwner),
      createsConversation: sideDraft || (opts.guardActiveConversation && draftOwner === null),
    };
    const text = input.value.trim();
    const chips = attach && attach.isActive() ? attach.collect() : null;
    if (!text && submitOpts.stop === true && !locked() && v1CanStop(ctrl.snapshot().ai) && !(chips && chips.hasContent)) { await ctrl.send({ type: "ai_cancel" }); return; }
    if ((!text && !(chips && chips.hasContent)) || locked() || blocked(ctrl.snapshot().ai)) return;
    if (chips && chips.uploading) { setNote("파일을 올리는 중입니다. 끝난 뒤에 보내 주세요."); return; }
    if (chars(text) > (chips ? LIMITS.promptV1 : LIMITS.prompt)) { setNote(chips ? "메시지는 256,000자까지 보낼 수 있습니다." : "메시지는 8,000자까지 보낼 수 있습니다."); return; }
    setNote("");
    // Stopped by the user with messages waiting: the user decides whether they stay (cancel: nothing is sent, the text stays).
    let clearQueue = null;
    const stopped = v1Session(ctrl.snapshot().ai);
    const waiting = stopped && stopped.queue_paused === true && !v1Running(ctrl.snapshot().ai) ? arr(stopped.queued).length : 0;
    if (waiting > 0 && clearDialog) {
      const choice = await clearDialog.ask(input, waiting);
      if (choice === null || source.scope !== draftScope || source.draft !== drafts.get(source.id) || cards?.kind() || locked()) { repaintSend(); return; }
      clearQueue = choice === "clear";
    }
    const { ai } = ctrl.snapshot();
    if (source.id !== ai.workspace.active_id || pendingSends.has(source.id) || claudeText(initial) !== claudeText(ai)) return;
    pendingSends.set(source.id, source);
    send.disabled = true;
    let draftToken = "";
    if (opts.draftStorage && source.draft?.text) {
      // Hide only the submitted version from a reloaded document. A failure received here can put it back.
      draftToken = await opts.draftStorage.begin(source.id, source.draft);
    }
    const tabRemoved = chips && !chips.claudeTabsStillSelected();
    if (tabRemoved || source.scope !== draftScope || locked() || cards?.kind() || claudeText(ai) !== claudeText(ctrl.snapshot().ai)) {
      if (opts.draftStorage && source.draft?.text) {
        watchDraftSave(source.id, source.draft, opts.draftStorage.end(source.id, source.draft, draftToken, false));
      }
      pendingSends.delete(source.id);
      if (tabRemoved && source.scope === draftScope) setNote("첨부한 탭이 바뀌었습니다. 메시지를 다시 보내 주세요.");
      repaintSend();
      return;
    }
    // A steered message names the turn it was written for: if that turn has ended the core refuses it.
    const steered = submitOpts.steer === true && v1Running(ai);
    const openTurn = steered && v1Session(ai) && typeof v1Session(ai).open_turn_id === "string" && v1Session(ai).open_turn_id !== "" ? v1Session(ai).open_turn_id : null;
    // The first message of a new conversation carries the mode and final-confirm choices made before it existed.
    const extras = perm ? perm.sendExtras(ai) : {};
    const reply = await ctrl.send({
      type: "ai_send", provider: ai.provider, model: ai.model, prompt: text, ...extras,
      ...(opts.guardActiveConversation ? { expected_active_id: source.id ?? "" } : {}),
      ...(chips && chips.items.length ? { attachments: chips.items } : {}),
      ...(steered ? { steer: true, ...(openTurn ? { expected_turn_id: openTurn } : {}) } : {}),
      ...(clearQueue !== null ? { clear_queue: clearQueue } : {}),
    });
    pendingSends.delete(source.id);
    if (opts.draftStorage && source.draft?.text) {
      if (reply?.ok) void opts.draftStorage.end(source.id, source.draft, draftToken, true);
      else if (drafts.get(source.id) === source.draft) {
        watchDraftSave(source.id, source.draft, opts.draftStorage.end(source.id, source.draft, draftToken, false));
      }
    }
    if (reply?.ok) {
      if (perm && source.scope === draftScope) perm.sent();
      const createdId = source.createsConversation ? str(reply.conversation_id) : "";
      acceptSend(source, createdId);
      if (cards?.kind()) cards.render({ ai: ctrl.snapshot().ai });
      chips?.sent(sideDraft ? createdId : "");
      updateMenu();
      if (sideDraft && createdId) opts.onSent?.();
    }
    repaintSend();
  }
  // ---- slash menu: "/" in the first word lists the enabled skills (docs/CEF_C12_SKILLS.md) ----
  let menuItems = [];
  let menuIndex = 0;
  let menuKey = null;
  let menuDismissed = false;
  let menuBlurred = false;
  const menuOpen = () => !skillMenu.hidden && menuItems.length > 0;
  // Text typed after the "/" while the caret is still inside the first word; null otherwise.
  function slashQuery() {
    const value = input.value;
    if (!value.startsWith("/")) return null;
    const caret = typeof input.selectionStart === "number" ? input.selectionStart : value.length;
    if (caret < 1) return null;
    const head = value.slice(1, caret);
    if (/\s/.test(head) || head.startsWith("/")) return null;
    return head;
  }
  function paintMenu() {
    menuItems.forEach((item, index) => {
      item.row.setAttribute("aria-selected", String(index === menuIndex));
      item.row.className = "skill-option" + (index === menuIndex ? " is-active" : "");
    });
  }
  // The menu also opens in a v1 conversation: `/name` is read by the core when the message is sent
  // (docs/CEF_CUTOVER.md 2.2). While a card waits the text answers that card and calls no skill.
  function updateMenu() {
    // The new runtime reads skills itself (docs/CEF_R7_SKILLS.md 4): "/" opens no menu there.
    const query = menuDismissed || menuBlurred || input.disabled || (cards && cards.kind()) || newRuntime(ctrl.snapshot().ai) ? null : slashQuery();
    if (query === null) { menuItems = []; menuKey = null; skillMenu.hidden = true; input.setAttribute("aria-expanded", "false"); return; }
    const needle = query.toLowerCase();
    const found = ctrl.snapshot().ai.skills.items.filter((skill) => skill.enabled && (needle === "" || [skill.name, skill.title, skill.argument_hint].some((part) => part.toLowerCase().includes(needle))));
    found.sort((a, b) => Number(!a.name.toLowerCase().startsWith(needle)) - Number(!b.name.toLowerCase().startsWith(needle)));
    const shown = found.slice(0, 50);
    const key = query + "\n" + shown.map((skill) => skill.name).join("\n");
    if (key !== menuKey) {
      menuKey = key;
      menuIndex = 0;
      menuItems = shown.map((skill) => {
        const row = h(doc, "li", { cls: "skill-option", attrs: { role: "option", "data-role": "skill-option", "data-name": skill.name, "aria-selected": "false" } }, [
          h(doc, "span", { cls: "skill-option-name", text: "/" + skill.name }),
          h(doc, "span", { cls: "skill-option-title", text: skill.title }),
          ...(skill.argument_hint ? [h(doc, "span", { cls: "muted skill-option-hint", text: skill.argument_hint })] : []),
        ]);
        row.addEventListener("mousedown", (event) => { if (event.preventDefault) event.preventDefault(); });
        row.addEventListener("click", () => pickSkill(skill));
        return { skill, row };
      });
      reconcile(skillMenu, menuItems.map((item) => item.row));
    }
    skillMenu.hidden = menuItems.length === 0;
    input.setAttribute("aria-expanded", String(menuItems.length > 0));
    paintMenu();
  }
  // Replaces the first word with "/name " and keeps the rest of the text.
  function pickSkill(skill) {
    const value = input.value;
    const end = value.search(/\s/);
    const rest = (end === -1 ? "" : value.slice(end)).replace(/^[ \t]+/, "");
    const head = "/" + skill.name + " ";
    input.value = (head + rest).slice(0, attach && attach.isActive() ? LIMITS.promptV1 : LIMITS.prompt);
    const caret = Math.min(head.length, input.value.length);
    if (typeof input.setSelectionRange === "function") input.setSelectionRange(caret, caret);
    else { input.selectionStart = caret; input.selectionEnd = caret; }
    menuDismissed = false;
    menuBlurred = false;
    input.focus();
    sync();
    updateMenu();
  }

  form.addEventListener("submit", (event) => { event.preventDefault(); submit({ stop: true }); });
  input.addEventListener("input", () => { menuDismissed = false; menuBlurred = false; if (cards) cards.onInput(); if (attach) attach.onInput(); updateMenu(); repaintSend(); });
  input.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return; // IME in progress: keys belong to the IME
    if (attach && attach.handleKey(event)) return; // the "@" tab menu
    if (menuOpen() && !event.shiftKey) {
      const stop = () => { if (event.preventDefault) event.preventDefault(); };
      if (event.key === "ArrowDown") { stop(); menuIndex = (menuIndex + 1) % menuItems.length; paintMenu(); return; }
      if (event.key === "ArrowUp") { stop(); menuIndex = (menuIndex - 1 + menuItems.length) % menuItems.length; paintMenu(); return; }
      if (event.key === "Enter" || event.key === "Tab") { stop(); pickSkill(menuItems[menuIndex].skill); return; }
    }
    if (event.key === "Escape" && menuOpen()) { if (event.preventDefault) event.preventDefault(); menuDismissed = true; updateMenu(); return; }
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) { event.preventDefault(); submit(event.ctrlKey || event.metaKey ? { steer: true } : {}); }
  });
  input.addEventListener("keyup", (event) => { if (["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key) && !event.isComposing) updateMenu(); });
  input.addEventListener("click", () => updateMenu());
  input.addEventListener("compositionend", () => updateMenu());
  input.addEventListener("blur", () => { menuBlurred = true; if (attach) attach.onBlur(); updateMenu(); });
  input.addEventListener("focus", () => { menuBlurred = false; if (attach) attach.onFocus(); updateMenu(); });

  function fill(text) {
    input.value = String(text).slice(0, attach && attach.isActive() ? LIMITS.promptV1 : LIMITS.prompt);
    rememberDraft();
    sync();
    updateMenu();
  }

  return {
    el: form,
    input,
    submit,
    // No unsent text and no attachment (the side panel's tab follower moves only an empty composer).
    isEmpty: () => draftEmpty() && !attach?.hasClaudeTab(),
    fill,
    restoreDrafts(entries) {
      rememberDraft();
      for (const [id, draft] of arr(entries)) {
        if (!editedDuringRestore?.has(id) && !drafts.has(id)) drafts.set(id, draft);
      }
      editedDuringRestore = null;
      if (draftOwner !== undefined && !cards?.kind()) input.value = drafts.get(draftOwner)?.text || "";
      if (cards?.kind()) cards.render({ ai: ctrl.snapshot().ai });
      repaintSend();
      updateMenu();
    },
    draftHandoff() {
      const scope = draftScope;
      return (text, owner, version) => {
        if (scope !== draftScope || draftOwner !== owner || input.value !== "" || cards?.kind()) return false;
        if (version) {
          if (drafts.has(owner) || !draftEmpty()) return false;
          writeDraft(owner, { text, version }, false);
          input.value = text;
          sync();
          updateMenu();
        } else fill(text);
        return true;
      };
    },
    render({ ai }) {
      // No composer under the conversation of a subagent (docs/CEF_R13_SUBAGENTS.md 2.6).
      const child = !!activeSubagent(ai);
      if (form.hidden !== child) form.hidden = child;
      renderDraft(ai.workspace);
      if (cards) cards.render({ ai }, child); // it may swap the draft in or out of the input
      if (cards?.kind() && clearDialog?.isOpen()) clearDialog.close();
      if (perm) perm.render({ ai });
      if (attach) attach.render({ ai }); // after the cards: it hides its chips while one waits
      input.setAttribute("maxlength", String(attach && attach.isActive() ? LIMITS.promptV1 : LIMITS.prompt));
      const waiting = cards ? cards.kind() : null;
      input.hidden = waiting === "approval"; // the approval card takes the input's place; the tool row stays below it
      if (field !== input) field.hidden = input.hidden;
      dictation?.render({ key: ai.workspace.active_id, enabled: !child && !waiting && !locked() });
      const modern = newRuntime(ai);
      const session = v1Session(ai);
      const textOnly = claudeText(ai);
      claudeNote.hidden = !attach?.canPickClaudeTabs();
      if (form.getAttribute("data-runtime") !== (modern ? "v1" : "legacy")) form.setAttribute("data-runtime", modern ? "v1" : "legacy");
      const started = !!session && (!!session.last_row_id || session.status !== "idle");
      const archived = archivedActive(ai);
      const placeholder = archived
        ? "보관된 대화입니다. 보관 해제 후 메시지를 보낼 수 있습니다."
        : !modern || textOnly ? "메시지를 입력하세요" : started ? "이어서 지시하기" : "나루에게 일을 맡기거나 무엇이든 물어보세요";
      input.setAttribute("placeholder", (cards && cards.placeholder()) || placeholder);
      const connected = isConnected(ai);
      const info = providerInfo(ai, ai.provider);
      hint.hidden = connected;
      setText(hintText, `${providerName(ai.provider)} 계정이 연결되어 있지 않습니다. 계정을 연결하면 바로 대화할 수 있습니다.`);
      connectButton.disabled = !info || info.available !== true || busy(ai);
      input.disabled = locked();
      const isActive = active(ai);
      // A message to a v1 conversation (or one that will become it) does not wait for a routine: sessions run side by side.
      const ownRun = !!session || v1Draft(ai);
      setText(cancel, ai.agent.running ? (ai.agent.mode === "act" ? "페이지 조작 중지" : ai.agent.mode === "navigate" ? "탭 작업 중지" : "조사 중지") : "취소");
      const routine = !ownRun && ai.routines && ai.routines.running && !isActive ? ai.routines.running : null;
      routineNote.hidden = !routine;
      setText(routineNote, routine ? "루틴이 끝나면 차례로 보냅니다." : "");
      const full = blocked(ai);
      fullNote.hidden = !full;
      setText(fullNote, full ? `대기열이 가득 찼습니다(${QUEUE.max}개).` : "");
      send.hidden = false;
      cancel.hidden = session ? true : !isActive;
      cancel.disabled = session ? true : !isActive;
      paintTools();
      paintSend(ai);
      sync();
      updateMenu();
    },
  };
}

export { composer };
