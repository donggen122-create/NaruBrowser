// Page renderers for the settings shell. Provider and permission commands use the existing bridge.
(function (root) {
  "use strict";

  const TAB_CHANGE = "naru.panel.tabChange";
  const NOTICES = [
    ["notify_needs_attention", "확인 요청"],
    ["notify_task_completions", "작업 완료"],
    ["notify_routine_completions", "루틴 완료"],
  ];
  const TOOL_ACTIONS = [
    { id: "allow", label: "허용" },
    { id: "ask", label: "확인" },
    { id: "deny", label: "거부" },
  ];
  const string = (value) => typeof value === "string" ? value : "";

  function node(doc, tag, { cls = "", text = "", attrs = {} } = {}, children = []) {
    const el = doc.createElement(tag);
    if (cls) el.className = cls;
    if (text) el.textContent = text;
    for (const [name, value] of Object.entries(attrs)) el.setAttribute(name, value);
    for (const child of children) el.appendChild(child);
    return el;
  }

  function button(doc, text, action, attrs = {}) {
    const el = node(doc, "button", { cls: "ui-button ui-button--outline", text, attrs: { type: "button", ...attrs } });
    el.addEventListener("click", action);
    return el;
  }

  function actionGroup(doc, children = []) {
    return node(doc, "div", { cls: "row-actions" }, children);
  }

  async function command(api, plan, failure) {
    const reply = await api.command(plan);
    if (reply?.ok === true) return reply;
    throw new Error(string(reply?.error) || failure);
  }

  function mountAgents(context, { api, chrome, catalog, ui, sessionCards }) {
    const { doc, signal, own } = context;
    const chat = context.section("chat");
    const access = context.section("access");
    const files = context.section("file-permissions");
    const tools = context.section("tool-permissions");
    let settings = null;
    let busy = false;
    let soundFile = "";
    const paintControls = [];
    const paintValues = [];
    const card = (section) => section.appendChild(node(doc, "div", { cls: "ui-settings-card" }));
    const chatCard = card(chat);
    const accessCard = card(access);
    const filesCard = card(files);
    function appendRow(parent, id, control) {
      const row = ui.createRow(doc, catalog.ROW_BY_ID[id], { control });
      parent.appendChild(row.el);
      return row;
    }

    const tabChoices = [{ id: "keep", label: "현재 대화 유지" }, { id: "new", label: "탭마다 새 대화" }];
    const storage = chrome?.storage?.local;
    let tabReady = false;
    let tabSaving = false;
    let storageRevision = 0;
    const normalizeTab = (value) => value === "new" ? "new" : "keep";
    const tabControl = ui.createSegment(doc, { label: catalog.ROW_BY_ID["tab-change-chat"].label, choices: tabChoices, value: "keep", onChange: saveTab });
    own(tabControl.dispose);
    const tabRow = appendRow(chatCard, "tab-change-chat", tabControl.el);
    function paintTab() {
      for (const item of tabControl.el.children) item.disabled = !tabReady || tabSaving;
    }
    function storageChanged(changes, area) {
      if (signal.aborted || (area && area !== "local") || !Object.hasOwn(changes, TAB_CHANGE)) return;
      storageRevision++;
      tabControl.setValue(normalizeTab(changes[TAB_CHANGE].newValue));
    }
    async function loadTab() {
      paintTab();
      const revision = storageRevision;
      try {
        const values = await storage.get([TAB_CHANGE]);
        if (signal.aborted) return;
        if (revision === storageRevision) tabControl.setValue(normalizeTab(values[TAB_CHANGE]));
        tabReady = true;
      } catch {
        if (!signal.aborted) tabRow.setError("탭 전환 설정을 불러오지 못했습니다.");
      }
      if (!signal.aborted) paintTab();
    }
    async function saveTab(next) {
      if (signal.aborted || !tabReady || tabSaving) return;
      tabSaving = true;
      paintTab();
      tabRow.setError(null);
      const revision = storageRevision;
      try {
        await storage.set({ [TAB_CHANGE]: next });
        if (!signal.aborted && revision === storageRevision) tabControl.setValue(next);
      } catch {
        if (!signal.aborted) tabRow.setError("탭 전환 설정을 저장하지 못했습니다.");
      } finally {
        tabSaving = false;
        if (!signal.aborted) paintTab();
      }
    }
    const storageEvents = chrome?.storage?.onChanged || storage?.onChanged;
    if (storageEvents) {
      storageEvents.addListener(storageChanged);
      own(() => storageEvents.removeListener(storageChanged));
    }
    void loadTab();

    const locked = () => signal.aborted || !settings || busy;
    function paint() {
      for (const update of paintControls) update(locked());
      if (settings) for (const update of paintValues) update();
    }
    function track(...controls) {
      paintControls.push((disabled) => { for (const el of controls) el.disabled = disabled; });
    }
    async function operate(row, action, failure = "저장하지 못했습니다.") {
      if (locked()) return false;
      busy = true;
      row.setError(null);
      paint();
      try {
        await action();
        return !signal.aborted;
      } catch (error) {
        if (!signal.aborted) row.setError(string(error?.message) || failure);
        return false;
      } finally {
        busy = false;
        if (!signal.aborted) paint();
      }
    }
    async function readSettings() {
      const failure = "에이전트 설정을 불러오지 못했습니다.";
      const result = await command(api, { type: "ai_permission_settings_get" }, failure);
      if (signal.aborted) return;
      if (!result.settings || typeof result.settings !== "object" || Array.isArray(result.settings)) throw new Error(failure);
      settings = sessionCards.normalizeAccess(result.settings);
      soundFile = string(result.completion_sound_file);
    }
    async function writePatch(field, value) {
      if (Array.isArray(value)) {
        const before = JSON.stringify(settings[field]);
        await readSettings();
        if (signal.aborted) return;
        if (before !== JSON.stringify(settings[field])) {
          throw new Error("다른 곳에서 목록을 변경했습니다. 목록을 확인한 뒤 다시 시도하세요.");
        }
      }
      const result = await command(api, { type: "ai_permission_settings_set", [field]: value }, "저장하지 못했습니다.");
      if (!signal.aborted) settings = sessionCards.normalizeAccess(result.settings || { ...settings, [field]: value });
    }
    function patch(row, field, value) {
      return operate(row, () => writePatch(field, value));
    }
    function segment(parent, id, field, choices, confirm) {
      const control = ui.createSegment(doc, { label: catalog.ROW_BY_ID[id].label, choices, value: null, onChange(value) {
        if (locked()) return;
        if (confirm && value === "full-access") return confirm.open(doc.activeElement);
        return patch(row, field, value);
      } });
      own(control.dispose);
      track(...control.el.children);
      paintValues.push(() => control.setValue(settings[field]));
      const row = appendRow(parent, id, control.el);
      return row;
    }
    segment(chatCard, "follow-up-behavior", "follow_up_behavior", [
      { id: "queue", label: "대기열" }, { id: "steer", label: "바로 전달" },
    ]);

    function settingSwitch(label, field, getRow) {
      const control = ui.createSwitch(doc, { label, onChange: async (value) => {
        await patch(getRow(), field, value);
        return settings[field];
      } });
      own(control.dispose);
      paintControls.push(control.setDisabled);
      paintValues.push(() => control.setValue(settings[field]));
      return control.el;
    }
    const notificationControls = node(doc, "div", { cls: "access-checks" }, NOTICES.map(([field, label]) =>
      node(doc, "div", { cls: "access-check" }, [
        node(doc, "span", { text: label }),
        settingSwitch(label, field, () => noticeRow),
      ])));
    const noticeRow = appendRow(chatCard, "task-notifications", notificationControls);

    const soundInput = node(doc, "input", { attrs: { type: "file", accept: ".wav,audio/wav,audio/x-wav", "aria-label": "완료 소리 파일", "data-role": "completion-sound-file" } });
    soundInput.hidden = true;
    const soundName = node(doc, "span", { cls: "muted settings-sound-name", attrs: { dir: "auto", "data-role": "completion-sound-name" } });
    const preview = button(doc, "미리 듣기", () => operate(soundRow, async () => {
      const reply = await command(api, { type: "ai_completion_sound_preview" }, "소리를 재생하지 못했습니다.");
      if (reply.enabled === false) throw new Error("완료 소리가 꺼져 있습니다.");
      if (!reply.requested) throw new Error("소리를 재생하지 못했습니다.");
    }));
    const pickSound = button(doc, "변경", () => { if (!locked()) soundInput.click(); });
    const resetSound = button(doc, "기본값으로 복원", () => updateSound(null));
    const soundSwitch = settingSwitch("완료 소리", "completion_sound", () => soundRow);
    const soundActions = node(doc, "div", { cls: "settings-sound-actions row-actions", attrs: { "data-role": "completion-sound-actions" } }, [
      preview, pickSound, soundName, soundInput,
    ]);
    const soundRow = appendRow(chatCard, "completion-sound", soundSwitch);
    soundRow.el.appendChild(soundActions);
    track(preview, pickSound, resetSound);
    paintValues.push(() => {
      soundName.textContent = soundFile;
      soundName.hidden = !soundFile;
      if (soundFile) {
        if (resetSound.parentNode !== soundActions) soundActions.insertBefore(resetSound, soundName);
      } else if (resetSound.parentNode === soundActions) {
        soundActions.removeChild(resetSound);
      }
    });
    function updateSound(file) {
      return operate(soundRow, async () => {
        const plan = await sessionCards.completionSoundCommand(file);
        if (signal.aborted) return;
        const result = await command(api, plan, "완료 소리를 저장하지 못했습니다.");
        if (!signal.aborted) soundFile = file ? string(result.completion_sound_file) || file.name : "";
      });
    }
    soundInput.addEventListener("change", () => {
      const file = soundInput.files?.[0];
      soundInput.value = "";
      if (file) return updateSound(file);
    });

    const fullAccess = sessionCards.FULL_ACCESS;
    const modeDialog = ui.createModal(doc, {
      title: fullAccess.title,
      body: node(doc, "p", { text: fullAccess.text }),
      confirmLabel: fullAccess.confirm,
      danger: true,
      async onConfirm() { await patch(modeRow, "default_permission_mode", "full-access"); },
    });
    own(modeDialog.dispose);
    const modeRow = segment(accessCard, "default-permission-mode", "default_permission_mode",
      sessionCards.PERMISSION_MODES.map(({ value, label }) => ({ id: value, label })), modeDialog);
    accessCard.appendChild(node(doc, "div", { cls: "ui-settings-row" }, [
      node(doc, "a", { cls: "ui-link", text: "고급 에이전트 설정", attrs: { href: "#agent-controls" } }),
    ]));
    access.appendChild(modeDialog.el);

    function renderList(list, read, renderItem, beforeReplace = () => {}) {
      let rendered;
      paintValues.push(() => {
        const items = read();
        const key = JSON.stringify(items);
        if (key === rendered) return;
        rendered = key;
        beforeReplace();
        while (list.children.length) list.removeChild(list.children[0]);
        for (const item of items) list.appendChild(renderItem(item));
        list.hidden = !items.length;
      });
      paintControls.push((disabled) => { list.inert = disabled; });
    }
    function folderList(field, id) {
      const title = catalog.ROW_BY_ID[id].label;
      const list = node(doc, "ul", { cls: "access-list", attrs: { "aria-label": title } });
      const add = button(doc, "폴더 추가", () => operate(row, async () => {
        const result = await command(api, { type: "ai_pick_folder" }, "폴더 선택 창을 열지 못했습니다.");
        const path = string(result.folder?.path);
        if (signal.aborted || !path) return;
        if (settings[field].includes(path)) throw new Error("이미 목록에 있습니다.");
        const count = settings[field].length;
        await writePatch(field, [...settings[field], path]);
        if (!signal.aborted && settings[field].length === count) throw new Error("이미 목록에 있습니다.");
      }), { "aria-label": `${title} 폴더 추가` });
      track(add);
      const row = appendRow(filesCard, id, add);
      filesCard.appendChild(list);
      renderList(list, () => settings[field], (path) => node(doc, "li", { cls: "access-row ui-row ui-row-static" }, [
        node(doc, "code", { text: path, attrs: { dir: "ltr" } }),
        button(doc, "삭제", () => patch(row, field, settings[field].filter((item) => item !== path)), { "aria-label": `${path} 삭제` }),
      ]));
    }
    folderList("readable_roots", "readable-folders");
    folderList("writable_roots", "writable-folders");

    function actionSelect(label, value, change) {
      return ui.createSelect(doc, { label, choices: TOOL_ACTIONS, value, small: true, onChange: change });
    }
    let draftAction = "ask";
    const pattern = node(doc, "input", { cls: "ui-input", attrs: { type: "text", placeholder: "패턴", "aria-label": "패턴" } });
    const action = actionSelect("도구 권한", draftAction, (value) => { draftAction = value; action.setValue(value); });
    own(action.dispose);
    const addRule = button(doc, "추가", saveRule);
    track(pattern, action.trigger, addRule);
    const toolCard = card(tools);
    const toolRow = appendRow(toolCard, "tool-permissions", actionGroup(doc, [pattern, action.el, addRule]));
    const rules = toolCard.appendChild(node(doc, "ul", { cls: "access-list", attrs: { "aria-label": "도구 권한" } }));
    async function saveRule() {
      if (locked()) return;
      const value = pattern.value.trim();
      if (!value || settings.tool_rules.some((rule) => rule.pattern === value)) {
        toolRow.setError(value ? "이미 목록에 있는 패턴입니다." : "패턴을 입력하세요.");
        return;
      }
      if (await patch(toolRow, "tool_rules", [...settings.tool_rules, { pattern: value, action: draftAction }])) pattern.value = "";
    }
    pattern.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.isComposing && event.keyCode !== 229) {
        event.preventDefault();
        return saveRule();
      }
    });
    // Rule rows own their menu and keep it until the committed list changes.
    const ruleMenus = new Set();
    function closeRuleMenus() {
      for (const menu of ruleMenus) menu.dispose();
      ruleMenus.clear();
    }
    own(closeRuleMenus);
    renderList(rules, () => settings.tool_rules, (rule) => {
      const select = actionSelect(`${rule.pattern} 권한`, rule.action, (value) => patch(toolRow, "tool_rules",
        settings.tool_rules.map((item) => item.pattern === rule.pattern ? { ...item, action: value } : item)));
      ruleMenus.add(select);
      return node(doc, "li", { cls: "access-row ui-row ui-row-static" }, [
        node(doc, "code", { text: rule.pattern, attrs: { dir: "ltr" } }),
        select.el,
        button(doc, "삭제", () => patch(toolRow, "tool_rules", settings.tool_rules.filter((item) => item.pattern !== rule.pattern)),
          { "aria-label": `${rule.pattern} 삭제` }),
      ]);
    }, closeRuleMenus);

    const retry = button(doc, "다시 시도", load);
    retry.hidden = true;
    access.appendChild(retry);
    async function load() {
      retry.hidden = true;
      modeRow.setError(null);
      try {
        await readSettings();
        if (!signal.aborted) paint();
      } catch (error) {
        if (signal.aborted) return;
        modeRow.setError(string(error?.message) || "에이전트 설정을 불러오지 못했습니다.");
        retry.hidden = false;
      }
    }
    paint();
    return load();
  }

  async function mountModels(context, { api, aiView, catalog, ui }) {
    const { doc, signal, own } = context;
    const providers = context.section("providers");
    const work = context.section("work-model");
    const accountView = aiView.accounts(doc, { send: (plan) => api.command(plan) }, { settings: true });
    own(accountView.dispose);
    accountView.render({ ai: aiView.normalizeAi(null) });
    for (const [id, group] of Object.entries(accountView.groups)) {
      const { label, mountTarget, testId } = catalog.ROW_BY_ID[id];
      const heading = node(doc, "h3", {
        text: label,
        attrs: { id: mountTarget, "data-testid": testId, "data-settings-row": id, tabindex: "-1" },
      });
      let body = group;
      if (id === "subscription-providers") {
        // The body aligns the card with its siblings and supplies the outer margin.
        group.style.setProperty("margin-inline", "0");
        body = node(doc, "div", { cls: "account-group-body" }, [group]);
      }
      providers.appendChild(node(doc, "section", {
        cls: "settings-provider-group", attrs: { "aria-labelledby": mountTarget },
      }, [heading, body]));
    }

    const modelSlot = node(doc, "div");
    const entry = catalog.ROW_BY_ID["default-model"];
    const row = ui.createRow(doc, entry, { control: modelSlot });
    work.appendChild(row.el);
    let select;
    let reply = null;
    let modelChoices = new Map();
    let choicesKey;
    let saving = false;
    let refresh = null;
    let revision = 0;
    let providerKey;
    let loadError = false;
    const auto = "auto";
    const lastUsed = "마지막으로 사용한 모델";
    const unavailable = "사용할 수 없음";
    const pairId = (provider, model) => JSON.stringify([provider, model]);
    const name = (provider) => provider === "local-openai" ? "로컬 모델" : aiView.providerName(provider);
    const identify = (provider, model) => `${name(provider)} · ${model}`;
    own(() => select?.dispose());

    function availableChoices() {
      const choices = new Map(modelChoices);
      if (reply?.effective_provider && reply.effective_model && !reply.unavailable) {
        const { effective_provider: provider, effective_model: model } = reply;
        const id = pairId(provider, model);
        if (!choices.has(id)) choices.set(id, { id, provider, model, label: identify(provider, model) });
      }
      return choices;
    }
    function paint() {
      const choices = availableChoices();
      const fixed = reply?.mode === "fixed";
      const modeLabel = fixed ? "직접 지정" : "자동";
      const effective = reply?.effective_provider && reply.effective_model && !reply.unavailable
        ? identify(reply.effective_provider, reply.effective_model) : "";
      let modelLabel = effective || (reply?.unavailable ? unavailable : lastUsed);
      const automatic = ["자동", lastUsed];
      if (!fixed && reply?.unavailable) automatic.push(unavailable);
      else if (!fixed && effective) automatic.push(effective);
      let value = auto;
      if (fixed) {
        value = pairId(reply.provider, reply.model);
        const configured = identify(reply.provider, reply.model);
        modelLabel = reply.unavailable ? `${configured} · ${unavailable}` : effective || configured;
        if (reply.unavailable || !choices.has(value)) {
          const label = choices.get(value)?.label || configured;
          choices.set(value, { id: value, label: reply.unavailable ? `${label} · ${unavailable}` : label, disabled: reply.unavailable });
        }
      }
      const items = [{ id: auto, label: automatic.join(" · ") }, ...choices.values()];
      const key = JSON.stringify(items);
      if (key !== choicesKey) {
        const restoreFocus = modelSlot.contains(doc.activeElement);
        select?.dispose();
        if (select) modelSlot.removeChild(select.el);
        select = ui.createSelect(doc, { label: entry.label, choices: items, value, onChange: saveModel });
        select.trigger.children[0].style.setProperty("white-space", "pre-line");
        modelSlot.appendChild(select.el);
        if (restoreFocus) select.trigger.focus();
        choicesKey = key;
      } else select.setValue(value);
      select.trigger.children[0].textContent = `${modeLabel}\n${modelLabel}`;
      select.trigger.setAttribute("aria-label", `${entry.label}, ${modeLabel} · ${modelLabel}`);
      select.trigger.disabled = !reply || saving;
    }

    async function refreshModel() {
      if (signal.aborted || saving || refresh) return refresh;
      const requested = revision;
      refresh = (async () => {
        try {
          const result = await command(api, { type: "ai_default_model_get" }, "기본 모델을 불러오지 못했습니다.");
          if (!signal.aborted && requested === revision) {
            reply = result;
            if (loadError) row.setError(null);
            loadError = false;
            retry.hidden = true;
            paint();
          }
        } catch (error) {
          if (!signal.aborted && requested === revision) {
            row.setError(string(error?.message) || "기본 모델을 불러오지 못했습니다.");
            loadError = true;
            retry.hidden = false;
          }
        }
      })();
      await refresh;
      refresh = null;
      if (requested !== revision) return refreshModel();
    }
    const retry = button(doc, "다시 시도", refreshModel);
    retry.hidden = true;
    modelSlot.appendChild(retry);
    async function saveModel(id) {
      if (signal.aborted || !reply || saving) return;
      const choice = availableChoices().get(id);
      if (id !== auto && !choice) return;
      const restoreFocus = doc.activeElement === select.trigger;
      saving = true;
      const started = ++revision;
      paint();
      row.setError(null);
      loadError = false;
      try {
        const plan = id === auto
          ? { type: "ai_default_model_set", mode: "auto" }
          : { type: "ai_default_model_set", mode: "fixed", provider: choice.provider, model: choice.model };
        const result = await command(api, plan, "기본 모델을 저장하지 못했습니다.");
        if (!signal.aborted) {
          reply = result;
          retry.hidden = true;
        }
      } catch (error) {
        if (!signal.aborted) row.setError(string(error?.message) || "기본 모델을 저장하지 못했습니다.");
      } finally {
        saving = false;
        if (!signal.aborted) {
          paint();
          if (restoreFocus && doc.activeElement === doc.body) select.trigger.focus({ preventScroll: true });
          if (revision !== started) void refreshModel();
        }
      }
    }

    function update({ ai: raw }) {
      if (signal.aborted) return;
      const ai = aiView.normalizeAi(raw);
      accountView.render({ ai });
      const choices = new Map();
      for (const info of ai.providers) {
        if (!info.connected) continue;
        const providerModels = /** @type {any} */ (info).models;
        const models = Array.isArray(providerModels) && providerModels.length
          ? providerModels
          : (info.provider === ai.provider ? ai.models : (info.custom_models || []).map((id) => ({ id, name: id })));
        for (const model of models) {
          if (!model?.id) continue;
          const id = pairId(info.provider, model.id);
          const label = model.name && model.name !== model.id ? `${model.name} (${model.id})` : model.id;
          choices.set(id, { id, provider: info.provider, model: model.id, label: identify(info.provider, label) });
        }
      }
      const key = JSON.stringify([ai.provider, ai.model, ai.providers.map((info) => {
        const { provider, connected, testing, detail } = info;
        return [provider, connected, testing, detail, /** @type {any} */ (info).models];
      }), [...choices.values()]]);
      if (providerKey === key) return;
      providerKey = key;
      modelChoices = choices;
      revision++;
      paint();
      void refreshModel();
    }
    paint();
    if (api.subscribe) own(api.subscribe(update, () => {}));
    void Promise.resolve(api.command({ type: "ai_status" })).catch(() => {});
    await refreshModel();
  }

  // W3 supplies the shell context. The optional dependency bag is also used by the Node fixtures.
  /** @param {{api?: Pick<import("./types/naru-api.d.ts").HostApi, "command" | "subscribe">, chrome?: typeof chrome, aiView?: any}} [env] */
  async function mountPage(route, context, env = {}) {
    if (context.signal.aborted) return;
    const library = (global, file) => root[global] || (typeof require === "function" ? require(file) : null);
    const api = env.api || /** @type {typeof globalThis & {naruApi?: Window["naruApi"]}} */ (root).naruApi;
    const catalog = library("NaruSettingsCatalog", "./settings-catalog.js");
    const ui = library("NaruSettingsUI", "./settings-ui.js");
    if (route.pageId === "agents") {
      return mountAgents(context, { api, chrome: env.chrome || root.chrome, catalog, ui,
        sessionCards: library("NaruSessionCards", "./session-cards.js") });
    }
    if (route.pageId === "models") {
      const aiView = env.aiView || root.NaruAiView || (await import("./ai/index.js")).default;
      if (!context.signal.aborted) await mountModels(context, { api, aiView, catalog, ui });
    }
  }

  /**
   * @param {{doc: Document, main: HTMLElement, signal: AbortSignal, own: (dispose: () => void) => void}} context
   * @param {{ctrl: ReturnType<typeof import("./ai/controller.js").createController>, aiView: Pick<typeof import("./ai/index.js").default, "sitePermissions" | "bind">}} env
   */
  function mountAgentControls(context, { ctrl, aiView }) {
    const { doc, main, signal, own } = context;
    if (signal.aborted) return;
    const permissions = aiView.sitePermissions(doc, ctrl, { signal });
    const sessionCards = root.NaruSessionCards || require("./session-cards.js");
    const runSettings = sessionCards.createAgentRunSettings(doc, ctrl, signal);
    main.appendChild(node(doc, "section", { cls: "settings-section", attrs: { "aria-labelledby": "ai-site-permissions-title" } }, [
      node(doc, "h2", { cls: "settings-content-heading", text: "AI 사이트 권한", attrs: { id: "ai-site-permissions-title" } }),
      permissions.el,
    ]));
    main.appendChild(runSettings.el);
    own(aiView.bind(ctrl, [permissions]));
    return runSettings.load();
  }

  const api = Object.freeze({ mountPage, mountAgentControls });
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.NaruSettingsAgents = api;
})(globalThis);
