// W3 mounts this renderer in the protected settings document.
(function (root) {
  "use strict";

  const globals = /** @type {any} */ (root);
  function library(name, file) {
    return globals[name] || (typeof require === "function" ? require(file) : null);
  }

  function mountPage(route, context, env = /** @type {any} */ ({})) {
    const { doc, main, signal, section, own } = context;
    if (route.pageId !== "channels" || signal.aborted) return;
    const win = env.win || doc.defaultView || root;
    const api = env.api || win.naruApi;
    const ui = library("NaruSettingsUI", "./settings-ui.js");
    const { ROW_BY_ID } = library("NaruSettingsCatalog", "./settings-catalog.js");
    const channels = library("NaruChannelsPanel", "./channels_panel.js");
    const { sanitizeDisplayText: safe, isTrustedActivation } = channels;

    function node(tag, cls = "", text = "", attrs = {}) {
      const element = doc.createElement(tag);
      element.className = cls;
      if (text) element.textContent = text;
      for (const [name, value] of Object.entries(attrs)) element.setAttribute(name, value);
      return element;
    }
    function button(label, action, run, cls = "ui-button") {
      const control = node("button", cls, label, { type: "button", "data-action": action });
      control.addEventListener("click", (event) => {
        if (!signal.aborted && !control.disabled && isTrustedActivation(event, win)) return run(event, control);
      });
      return control;
    }
    function valueText(label) {
      return node("span", "ui-settings-row-desc", label);
    }
    function row(id, control, label = ROW_BY_ID[id].label) {
      return ui.createRow(doc, { ...ROW_BY_ID[id], label }, { control });
    }

    const listSection = section("messengers");
    const detailSection = section("channel-details");
    const listCard = node("div", "ui-settings-card", "", { "data-role": "messenger-list" });
    const detailCard = node("div", "ui-settings-card");
    const status = node("div", "settings-row-error", "", { role: "status", "aria-live": "polite" });
    status.hidden = true;
    const add = button(ROW_BY_ID["add-channel"].label, "add-channel", (_, trigger) => openEditor(trigger));
    const retry = button("새로고침", "reload-messengers", () => load());
    const listControls = node("div", "ui-settings-card");
    listControls.append(row("add-channel", add).el);
    listSection.append(listControls, status, listCard, retry);
    const replyRow = row("channel-replies");
    const repliesHost = node("div", "ui-settings-card");
    repliesHost.append(replyRow.el);
    detailSection.append(detailCard, repliesHost);
    detailSection.hidden = true;

    const advanced = node("details", "ui-disclosure", "", { "data-role": "channel-settings-advanced" });
    const operatorHost = node("div", "ui-disclosure-body");
    advanced.append(node("summary", "", "고급"), operatorHost);
    main.appendChild(advanced);

    let activeId = null;
    let panel;
    let dialog;
    let loaded = false;
    let loading = false;
    let lastChannels;
    let lastReplies;
    let lastActiveId;
    let lastDetail;
    let deleteButton;
    let projectValue;
    let projects = new Map();
    let projectKey = "";
    let refreshProjectSelect;
    const selectedChannel = () => panel.getState().channels.find((entry) => entry.id === activeId);

    function setError(message) {
      status.textContent = safe(message);
      status.hidden = !status.textContent;
    }

    function paint() {
      if (!panel || signal.aborted) return;
      const state = panel.getState();
      let selected = selectedChannel();
      if (!selected && state.channels.length) selected = state.channels[0];
      const nextId = selected?.id ?? null;
      activeId = nextId;
      detailSection.hidden = !selected;
      listCard.hidden = !loaded;

      if (state.channels !== lastChannels || state.pendingReplies !== lastReplies || nextId !== lastActiveId) {
        lastChannels = state.channels;
        lastReplies = state.pendingReplies;
        lastActiveId = nextId;
        const latestReplies = new Map();
        for (const reply of state.pendingReplies) {
          const last = latestReplies.get(reply.channel_id);
          if (!last || (reply.created_at_unix ?? 0) >= (last.created_at_unix ?? 0)) {
            latestReplies.set(reply.channel_id, reply);
          }
        }
        const entries = state.channels.map((channel) => {
          const latest = latestReplies.get(channel.id);
          const title = node("div", "ui-settings-row-info");
          title.append(node("span", "ui-settings-row-title", safe(channel.label)));
          const feedback = [connectionStatus(channel)];
          if (latest) {
            if (latest.dispatched_at_unix != null) feedback.push("전송 완료");
            else if (latest.in_flight_since_unix != null) feedback.push("전송 중");
            else if (latest.last_error_redacted) feedback.push("전송 실패");
            else if (latest.approved_at_unix != null) feedback.push("전송 대기");
            feedback.push(latest.approved_at_unix == null ? "승인 대기" : "승인됨");
            if (latest.last_error_redacted) feedback.push(safe(latest.last_error_redacted));
          }
          title.append(valueText(feedback.join(" · ")));
          const open = button("열기", "open-channel", () => {
            activeId = channel.id;
            paint();
            detailCard.children[0]?.focus();
          });
          open.setAttribute("aria-label", `${safe(channel.label)} 열기`);
          if (channel.id === nextId) open.setAttribute("aria-current", "true");
          const item = node("div", "ui-settings-row");
          item.append(title, open);
          return item;
        });
        listCard.replaceChildren(...(entries.length ? entries : [
          node("div", "ui-settings-row", "등록된 메신저가 없습니다."),
        ]));
      }

      if (selected !== lastDetail) {
        lastDetail = selected;
        deleteButton = null;
        projectValue = null;
        detailCard.replaceChildren();
        if (selected) {
          const controls = node("div", "row-actions");
          controls.append(button("편집", "edit-channel", (_, trigger) => openEditor(trigger, selected)));
          if (!selected.enabled) {
            controls.append(button("연결", "connect-channel", (event) => setEnabled(event, selected.id, true)));
          }
          const connection = ui.createRow(doc, {
            ...ROW_BY_ID["channel-connection"], descriptionSlot: true,
          }, { control: controls, description: `${safe(selected.label)} · ${connectionStatus(selected)}` });
          deleteButton = button("삭제", "remove-channel", (_, trigger) => confirmDelete(trigger, selected));
          const manage = node("div", "row-actions");
          if (selected.enabled) {
            manage.append(button("연결 해제", "disconnect-channel",
              (event) => setEnabled(event, selected.id, false)));
          }
          manage.append(deleteButton);
          projectValue = valueText("");
          detailCard.append(
            connection.el,
            row("channel-project", projectValue).el,
            row("channel-senders", valueText((selected.sender_allowlist || []).map(safe).join(", ") || "없음")).el,
            row("channel-disconnect", manage, selected.enabled ? "연결 해제" : "삭제").el,
          );
        }
      }
      if (projectValue) {
        const id = selected.project_id;
        const entry = id ? projects.get(id) : null;
        projectValue.textContent = id
          ? safe(entry?.name || id) + (entry?.archived ? " (보관됨)" : "")
          : "미지정";
      }
      if (deleteButton) {
        deleteButton.disabled = state.pendingReplies.some((reply) =>
          reply.channel_id === nextId && reply.in_flight_since_unix != null);
      }
      panel.setReplyChannel(nextId);
    }

    function connectionStatus(channel) {
      if (!channel.enabled) return "연결 해제됨";
      return channel.outbound_url || channel.plugin_exe_path ? "전송 설정됨" : "전송 미설정";
    }

    async function setEnabled(event, id, enabled) {
      const current = selectedChannel();
      if (current?.id !== id || current.enabled === enabled) return;
      setError("");
      const result = await panel.submitChannel(event, {
        ...current, enabled, plugin_sha256: null, confirm_repin: false,
      });
      if (result.ok && !signal.aborted) detailCard.children[0]?.focus();
    }

    /**
     * @param {HTMLButtonElement} trigger
     * @param {{
     *   title: string,
     *   body: HTMLElement,
     *   label: string,
     *   danger?: boolean,
     *   initialFocus?: HTMLElement,
     *   action: string,
     *   commit: (event: Event) => Promise<{ ok: boolean, error?: string }>
     * }} options
     */
    function openDialog(trigger, { title, body, label, danger, initialFocus, action, commit }) {
      dialog?.dispose();
      refreshProjectSelect = null;
      const issue = node("p", "settings-row-error", "", { role: "alert" });
      issue.hidden = true;
      body.appendChild(issue);
      const modal = ui.createModal(doc, { title, trigger, body, danger, initialFocus });
      dialog = modal;
      const confirm = button(label, action, async (event) => {
        if (modal.el.hidden || dialog !== modal) return;
        confirm.disabled = true;
        issue.hidden = true;
        try {
          const result = await commit(event);
          if (signal.aborted || modal.el.hidden) return;
          if (result.ok) {
            modal.close();
            detailCard.children[0]?.focus();
            if (!activeId) add.focus();
          } else {
            issue.textContent = safe(result.error || "처리하지 못했습니다. 다시 시도하세요.");
            issue.hidden = false;
          }
        } finally {
          confirm.disabled = false;
        }
      }, danger ? "ui-button ui-button--danger" : "ui-button ui-button--solid");
      modal.cancel.parentNode.appendChild(confirm);
      main.appendChild(modal.el);
      modal.open(trigger);
    }

    /**
     * @param {HTMLButtonElement} trigger
     * @param {import("./channels_panel.js").ChannelConnector | null} [existing]
     */
    function openEditor(trigger, existing = null) {
      if (!loaded) return;
      const id = existing?.id ?? `ch_${(win.crypto || root.crypto).randomUUID()}`;
      const form = node("div", "settings-content-section");
      function field(label, control) {
        const holder = node("label", "settings-field");
        holder.append(node("span", "", label), control);
        form.appendChild(holder);
        return control;
      }
      function input(label, role, value = "", attrs = {}) {
        const control = node("input", "ui-input", "", { type: "text", "data-role": role, ...attrs });
        control.value = value;
        return field(label, control);
      }
      const kind = node("select", "ui-input", "", { "data-role": "messenger-kind" });
      for (const option of channels.CHANNEL_KINDS) {
        kind.appendChild(node("option", "", option.label, { value: option.value }));
      }
      kind.value = existing?.kind || channels.CHANNEL_KINDS[0].value;
      field("메신저", kind);
      const name = input("이름", "messenger-name", existing?.label);
      const url = input("전송 URL", "messenger-url", "", {
        type: "url", autocomplete: "off", spellcheck: "false",
        ...(existing?.outbound_url ? { placeholder: "변경할 때 입력" } : {}),
      });
      const senders = input("허용된 발신자", "messenger-senders", existing?.sender_allowlist?.join(", "), {
        placeholder: "쉼표로 구분",
      });
      const project = field("프로젝트", node("select", "ui-input", "", { "data-role": "messenger-project" }));
      const assigned = existing?.project_id || "";
      function updateProjectChoices(value) {
        const choices = [node("option", "", "미지정", { value: "" })];
        for (const [id, entry] of projects) {
          if (!entry.archived || id === assigned) {
            const title = safe(entry.name || id) + (entry.archived ? " (보관됨)" : "");
            choices.push(node("option", "", title, { value: id }));
          }
        }
        if (assigned && !projects.has(assigned)) choices.push(node("option", "", safe(assigned), { value: assigned }));
        project.replaceChildren(...choices);
        project.value = choices.some((option) => option.getAttribute("value") === value) ? value : assigned;
      }
      updateProjectChoices(assigned);
      const secret = existing?.plugin_exe_path
        ? input("금고 비밀 이름", "messenger-secret-name", existing.vault_secret_name || "", { autocomplete: "off" })
        : null;
      openDialog(trigger, {
        title: existing ? "편집" : "추가",
        body: form,
        label: existing ? "저장" : "연결",
        initialFocus: existing ? name : kind,
        action: "save-messenger",
        async commit(event) {
          const current = existing && selectedChannel();
          if (existing && current !== existing) return { ok: false, error: "연결 설정이 바뀌었습니다. 다시 열어 주세요." };
          if (!name.value.trim()) return { ok: false, error: "이름을 입력하세요." };
          const result = await panel.submitChannel(event, {
            id, kind: kind.value, label: name.value.trim(), enabled: current?.enabled ?? true,
            outbound_url: url.value.trim() || current?.outbound_url,
            sender_allowlist: senders.value.split(",").map((value) => value.trim()).filter(Boolean),
            project_id: project.value.trim(),
            session_id: current?.session_id,
            plugin_exe_path: current?.plugin_exe_path,
            vault_secret_name: secret?.value.trim(),
          });
          if (result.ok && !signal.aborted) {
            activeId = id;
            paint();
          }
          return result;
        },
      });
      refreshProjectSelect = () => updateProjectChoices(project.value);
    }

    function confirmDelete(trigger, channel) {
      openDialog(trigger, {
        title: `‘${safe(channel.label)}’ 삭제`,
        body: node("div", "", "이 채널의 답장 기록도 삭제됩니다."),
        label: "삭제",
        action: "confirm-delete-messenger",
        danger: true,
        commit: (event) => panel.deleteChannel(event, channel.id),
      });
    }

    panel = channels.createChannelsPanel({
      document: doc, window: win, container: operatorHost, signal,
      api: api?.channels ? (payload) => api.channels(payload) : undefined,
      openPage: env.openPage,
      onRender: paint,
      onStatus(message, isError) {
        // The form announces its own validation error while the dialog is open.
        setError(isError && (!dialog || dialog.el.hidden) ? message : "");
      },
    });
    repliesHost.appendChild(panel.elements.repliesSlot);
    panel.setReplyChannel(null);
    own(() => dialog?.dispose());
    if (typeof api?.subscribe === "function") {
      own(api.subscribe((snapshot) => {
        const rawProjects = snapshot?.ai?.workspace?.projects;
        if (signal.aborted || !Array.isArray(rawProjects)) return;
        /** @type {Array<[string, { name?: string, archived: boolean }]>} */
        const entries = rawProjects
          .filter((entry) => entry && typeof entry.id === "string" && entry.id)
          .map(({ id, name, archived }) => [id, { name, archived: archived === true }]);
        const key = JSON.stringify(entries);
        if (key === projectKey) return;
        projectKey = key;
        projects = new Map(entries);
        if (dialog && !dialog.el.hidden) refreshProjectSelect?.();
        paint();
      }));
    }

    async function load() {
      if (signal.aborted || loading) return;
      loading = true;
      add.disabled = true;
      retry.disabled = true;
      setError("");
      try {
        const ok = await panel.refresh();
        if (signal.aborted) return;
        if (ok) loaded = true;
        retry.textContent = ok ? "새로고침" : "다시 시도";
        paint();
      } finally {
        loading = false;
        if (!signal.aborted) {
          add.disabled = !loaded;
          retry.disabled = false;
        }
      }
    }
    return load();
  }

  const api = Object.freeze({ mountPage });
  if (typeof module === "object" && module.exports) module.exports = api;
  else globals.NaruSettingsChannels = api;
})(globalThis);
