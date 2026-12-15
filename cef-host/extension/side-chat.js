/* The side panel keeps its conversation binding separate from the full chat. */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const V = r.NaruAiView || (nodeRequire ? nodeRequire("./ai-view.js") : null);
  const T = r.NaruComposerTools || (nodeRequire ? nodeRequire("./composer-tools.js") : null);
  const { h } = V || {};
  const lookup = (ai, id) => ai.workspace.conversations.find((item) => item.id === id && !item.archived && item.runtime === "v1" && !item.routine_run && !item.routine_home) || null;
  const explicit = new Set([
    "ai_session_rows", "ai_session_row", "ai_session_reveal", "ai_session_copy_file", "ai_session_open_with", "ai_session_edit_message", "ai_session_resolve", "ai_session_continue",
    "ai_session_queue_move", "ai_session_queue_update", "ai_session_queue_remove", "ai_session_queue_send_now", "ai_session_set",
  ]);
  const context = new Set(["ai_context_tabs", "ai_context_selection", "ai_context_region", "ai_pick_folder", "ai_attachment_discard", "ai_conversation_read", "ai_status"]);

  function createPanelController(base) {
    const listeners = new Set();
    let binding = null;
    let summary = null;
    let chats = [];
    let commandError = "";
    let loading = false;
    let submitting = false;
    let created = null;
    let flight = null;
    let refreshPending = false;
    let followFrom = null;

    const showsActiveParent = (target, ai) => !!target && target.id === target.parent.id &&
      ai.workspace.active_id === target.id && ai.session?.id === target.id;
    const canEditArtifacts = (id) => binding?.id === id && showsActiveParent(binding, base.snapshot().ai);

    function snapshot() {
      const snap = base.snapshot();
      if (!binding) return snap;
      const { ai } = snap;
      const { parent, id } = binding;
      const selected = id === parent.id ? lookup(ai, id) || parent : chats.find((item) => item.id === id);
      const showingParent = showsActiveParent(binding, ai);
      const provider = (showingParent ? ai.provider : summary?.provider) || selected?.provider || parent.provider;
      const model = (showingParent ? ai.model : summary?.model) || selected?.model || parent.model;
      const session = showingParent ? ai.session : summary?.session || null;
      const draft = id === null;
      return {
        ...snap, commandError,
        ai: {
          ...ai, provider, model, running: false, agent: { ...ai.agent, running: false }, messages: [], error: "",
          session, sidePanel: { parentId: parent.id, sideChat: id !== parent.id, canUseActiveArtifacts: showingParent, draft, submitting },
          workspace: {
            ...ai.workspace, ready: ai.workspace.ready && (showingParent || !!summary), active_id: draft ? "side-draft:" + parent.id : id,
            project_id: parent.project_id || null,
          },
        },
      };
    }

    const notify = () => { for (const listener of [...listeners]) listener(snapshot()); };
    /** @param {any} parent @param {any} id @param {string | null} [origin] */
    function makeBinding(parent, id, origin = null) {
      binding = { parent, id, origin };
      summary = null;
      if (id === parent.id) {
        const { ai } = base.snapshot();
        if (ai.session?.id === id && ai.workspace.active_id === id) summary = { session: ai.session, provider: ai.provider, model: ai.model };
      }
      flight = null;
      refreshPending = false;
      loading = true;
      commandError = "";
      notify();
      void refresh();
    }

    async function refresh() {
      if (!binding) return;
      if (flight) { refreshPending = true; return; }
      const target = binding;
      const token = {};
      flight = token;
      const response = await base.query({ type: "ai_side_chat_state", parent_id: target.parent.id, ...(target.id ? { conversation_id: target.id } : {}) });
      if (binding !== target || flight !== token) return;
      flight = null;
      loading = false;
      if (response.ok && Array.isArray(response.side_chats)) {
        summary = response;
        chats = response.side_chats.filter((item) => item && typeof item.id === "string");
      } else {
        summary = null;
        chats = [];
        commandError = response.error || "패널 대화를 불러오지 못했습니다.";
      }
      const again = refreshPending;
      refreshPending = false;
      notify();
      if (again) void refresh();
    }

    function bindParent(id) {
      const parent = lookup(base.snapshot().ai, id);
      if (!parent || submitting) return false;
      if (binding?.parent.id !== id) chats = [];
      makeBinding(parent, parent.id);
      return true;
    }

    async function route(command, quiet) {
      const target = binding;
      const method = quiet ? base.query : base.send;
      const reading = ["ai_session_rows", "ai_session_row", "ai_session_reveal", "ai_session_copy_file", "ai_session_open_with"].includes(command.type);
      if (command.type === "ai_select_conversation" && (!target || target.id === target.parent.id) && bindParent(command.id)) return { ok: true };
      if (command.type === "ai_session_artifact_rename" || command.type === "ai_session_artifact_trash") {
        if (!canEditArtifacts(command.conversation_id)) return { ok: false, error: "이 패널 대화에서는 이 동작을 사용할 수 없습니다." };
        return base.query(command);
      }
      if (!target) return method(command);
      if (context.has(command.type)) return method(command);
      if (command.type === "ai_skills_list") {
        // Read-only: the account's skills, or those of the project the parent is bound to; never another project's.
        const asked = command.project_id;
        const own = target.parent.project_id || null;
        if (asked !== undefined && (typeof asked !== "string" || !own || asked !== own)) return { ok: false, error: "이 패널에서는 다른 프로젝트의 스킬을 읽을 수 없습니다." };
        return base.query(asked === undefined ? { type: "ai_skills_list" } : { type: "ai_skills_list", project_id: own });
      }
      if (command.type === "ai_session_branch" && target.id === target.parent.id && command.conversation_id === target.id) {
        const response = await base.query(command);
        if (response.ok && binding === target && response.conversation_id) bindParent(response.conversation_id);
        return response;
      }
      if (command.type === "ai_select_conversation") {
        // Inline links within a parent (for example subagent history) keep their existing behavior.
        if (target.id !== target.parent.id || submitting) return { ok: false };
        closeBinding();
        return method(command);
      }
      if (command.type === "ai_new_conversation" && target.id === target.parent.id && !submitting) {
        closeBinding();
        return method(command);
      }

      let scoped;
      if (command.type === "ai_send") {
        if (submitting) return { ok: false };
        submitting = true;
        const explicitTab = command.attachments?.some((item) => item.type === "tab" && item.current !== true);
        scoped = { type: "ai_side_chat_send", parent_id: target.parent.id, ...(target.id ? { conversation_id: target.id } : {}),
          prompt: command.prompt, ...(command.attachments ? { attachments: command.attachments } : {}),
          ...(explicitTab ? { expected_provider: command.provider } : {}),
          ...(target.id && command.steer ? { steer: true, expected_turn_id: command.expected_turn_id } : {}),
          ...(target.id && typeof command.clear_queue === "boolean" ? { clear_queue: command.clear_queue } : {}),
        };
      } else if (command.type === "ai_cancel" && target.id) {
        scoped = { type: "ai_side_chat_stop", parent_id: target.parent.id, conversation_id: target.id };
      } else if (target.id && explicit.has(command.type) && command.conversation_id === target.id) {
        scoped = command;
      } else return { ok: false, error: "이 패널 대화에서는 이 동작을 사용할 수 없습니다." };

      if (command.type === "ai_send") notify();
      const response = await base.query(scoped);
      if (binding !== target) return { ok: false };
      if (command.type === "ai_send") {
        if (response.ok && !target.id) {
          if (typeof response.conversation_id === "string" && response.conversation_id) {
            created = { target, id: response.conversation_id };
            return response;
          }
          submitting = false;
          commandError = "곁대화 식별자를 받지 못했습니다.";
          notify();
          return { ok: false, error: commandError };
        }
        submitting = false;
      }
      if (!quiet && !reading) { commandError = response.ok ? "" : response.error || "명령을 처리하지 못했습니다."; notify(); }
      if (response.ok && !reading) void refresh();
      return response;
    }

    function closeBinding() {
      followFrom = base.snapshot().ai.workspace.active_id;
      binding = null;
      summary = null;
      chats = [];
      loading = false;
      submitting = false;
      created = null;
      flight = null;
      refreshPending = false;
      commandError = "";
      notify();
    }

    base.onChange((snap) => {
      const { ai } = snap;
      if (binding && snap.loaded && ai.workspace.ready && !ai.workspace.query && !lookup(ai, binding.parent.id)) {
        closeBinding();
        followFrom = null;
      }
      // The first v1 conversation shown supplies the panel's parent. A later selection in another
      // surface has no effect on this binding. Legacy conversations continue to use the base controller.
      if (!binding && ai.workspace.active_id && ai.workspace.active_id !== followFrom && ai.session?.id === ai.workspace.active_id) {
        if (bindParent(ai.workspace.active_id)) return;
      }
      if (binding) void refresh();
      notify();
    });

    return {
      snapshot, canEditArtifacts, upload: base.upload,
      send: (command) => route(command, false),
      query: (command) => route(command, true),
      onChange(listener) { listeners.add(listener); return () => listeners.delete(listener); },
      panel() { return { binding, chats, loading, submitting }; },
      // `origin` "tab": an unsaved draft the panel opened because the browser tab changed (createTabFollower).
      open(id, origin) {
        if (!binding || submitting) return;
        if (id !== null && id !== binding.parent.id && !chats.some((item) => item.id === id)) return;
        makeBinding(binding.parent, id, id === null && origin === "tab" ? "tab" : null);
      },
      sent() {
        if (!created || created.target !== binding) return;
        const { id } = created;
        created = null;
        submitting = false;
        makeBinding(binding.parent, id);
      },
    };
  }

  function createNavigation(doc, ctrl, win, select) {
    const add = h(doc, "button", { cls: "ui-button ui-button--icon", attrs: { type: "button", "data-role": "side-chat-menu-button", "aria-label": "곁대화", title: "곁대화" } }, [T.icon(doc, "side-panel", 16)]);
    const menuHost = h(doc, "div", { cls: "side-chat-menu-host" }, [add]);
    const menu = T.menuButton(doc, { button: add, parent: menuHost, win, label: "곁대화", dataRole: "side-chat-menu", placement: "bottom-end",
      items: () => [
        { id: "draft", label: "새 곁대화", dataRole: "side-chat-new", onSelect: () => select(null) },
        ...ctrl.panel().chats.map((item) => ({ id: item.id, label: item.title || "곁대화", dataRole: "side-chat-reopen", attrs: { "data-conversation": item.id }, onSelect: () => select(item.id) })),
      ],
      key: () => JSON.stringify(ctrl.panel().chats),
    });
    const label = h(doc, "span", { cls: "panel-switcher-label", attrs: { "data-role": "side-chat-title", dir: "auto" } });
    const back = h(doc, "button", { cls: "ui-button ui-button--sm ui-button--outline", text: "상위 대화로", attrs: { type: "button", "data-role": "side-chat-back" }, on: { click: () => {
      const { binding } = ctrl.panel();
      if (binding) select(binding.parent.id);
    } } });
    const current = h(doc, "div", { cls: "side-chat-current" }, [label, back]);
    menuHost.hidden = true;
    current.hidden = true;
    return { menuHost, current, render({ ai }) {
      const { binding, chats, submitting } = ctrl.panel();
      const side = ai.sidePanel?.sideChat === true;
      menuHost.hidden = !binding || side;
      add.disabled = submitting || !ai.workspace.ready;
      if (menuHost.hidden && menu.isOpen()) menu.close();
      menu.refresh(false);
      current.hidden = !side;
      back.disabled = submitting;
      if (side) {
        const title = chats.find((item) => item.id === binding.id)?.title;
        label.textContent = title || (binding.id === null && binding.origin === "tab" ? "이 탭의 새 곁대화" : "곁대화");
      }
    } };
  }

  // ai.panel "탭을 바꾸면 새 곁대화": each browser tab of the panel's window gets its own panel conversation, kept in
  // memory by transient tab id only (no address or title). A tab seen for the first time gets an unsaved 곁대화 draft
  // under the panel's parent; nothing is stored by the core until the user sends. Coming back to a tab reopens what
  // it showed. The panel stays as it is (the activation is passed over) while it sends, while its conversation runs
  // or waits for an answer, while the composer holds unsent text or attachments, and when a hidden 곁대화 draft would
  // come up in this tab. Only the panel binding moves: the full conversation page and the mini chat are untouched.
  // opts: { isEmpty(): the composer holds nothing unsent, pendingDraft(key): a kept draft under that panel key,
  //         hold(on): optional; true when only unsent content kept the panel from following the tab }.
  function createTabFollower(ctrl, opts) {
    const tabs = new Map(); // tabId -> { parentId, id } (id null: an unsaved draft)
    let owner = null; // the tab whose conversation the panel shows
    // Why the panel stays: "busy" (sending, running, waiting, or its state is still unknown while loading) or
    // "unsent" (the composer holds text or attachments; the only case worth telling the user about).
    function blocked() {
      const { binding, loading, submitting } = ctrl.panel();
      if (!binding || submitting) return "busy";
      const status = ctrl.snapshot().ai.session?.status;
      if (status === "running" || status === "suspended") return "busy"; // also while refreshing
      if (loading && !status) return "busy"; // nothing known yet about this conversation
      return opts.isEmpty() ? null : "unsent";
    }
    return {
      // Starts over with `tabId` (or nobody) as the tab the panel's conversation belongs to.
      reset(tabId) { tabs.clear(); owner = Number.isInteger(tabId) ? tabId : null; opts.hold?.(false); },
      forget(tabId) { tabs.delete(tabId); if (owner === tabId) owner = null; },
      owner: () => owner,
      // The user activated `tabId` in the panel's own window. True when the panel moved to that tab's conversation.
      activate(tabId) {
        if (!Number.isInteger(tabId) || tabId === owner) return false;
        const why = blocked();
        if (why) { if (typeof opts.hold === "function") opts.hold(why === "unsent"); return false; }
        const { binding, chats } = ctrl.panel();
        const parentId = binding.parent.id;
        const saved = tabs.get(tabId);
        const known = saved && saved.parentId === parentId && (saved.id === null || saved.id === parentId || chats.some((item) => item.id === saved.id));
        const target = known ? saved.id : null;
        if (target === null && opts.pendingDraft("side-draft:" + parentId)) return false;
        if (typeof opts.hold === "function") opts.hold(false);
        if (owner !== null) tabs.set(owner, { parentId, id: binding.id });
        owner = tabId;
        ctrl.open(target, "tab");
        return true;
      },
    };
  }

  const api = { createPanelController, createNavigation, createTabFollower };
  r.NaruSideChat = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
