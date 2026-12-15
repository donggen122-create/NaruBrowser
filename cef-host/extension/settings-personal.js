// Page renderers for the personal settings group. The settings shell owns routing.
(function (root) {
  "use strict";

  const globals = /** @type {any} */ (root);
  const library = (name, file) => globals[name] || (typeof require === "function" ? require(file) : null);
  const MODE_KEY = "naru.newtab.defaultMode";
  const RECENT_COUNT_KEY = "naru.newtab.recentCount";
  const RECENT_COUNTS = [0, 2, 4, 8];
  const options = (entries) => entries.map(([id, label]) => ({ id, label }));
  const themeChoices = options([["system", "시스템"], ["light", "밝게"], ["dark", "어둡게"]]);
  const modeChoices = options([["search", "검색"], ["ask", "질문"]]);
  const cookieChoices = options([["allow", "허용"], ["block_all", "모두 차단"]]);
  const modeValue = (value) => value === "ask" ? "ask" : "search";

  function element(doc, tag, cls = "", text = "", attrs = {}) {
    const node = doc.createElement(tag);
    node.className = cls;
    if (text) node.textContent = text;
    for (const [key, val] of Object.entries(attrs)) node.setAttribute(key, String(val));
    return node;
  }

  /** @param {{ doc: Document, signal: AbortSignal, own: (cleanup: () => void) => void }} context */
  function createDevicesExtras(context, env = /** @type {any} */ ({})) {
    const { doc, signal, own } = context;
    if (signal.aborted) return [];

    const storage = (env.chrome ?? globals.chrome)?.storage;
    const selectId = "settings-newtab-recent-count";
    const select = /** @type {HTMLSelectElement} */ (element(doc, "select", "ui-input", "", {
      id: selectId, "data-role": "newtab-recent-count",
    }));
    for (const count of RECENT_COUNTS) {
      select.appendChild(element(doc, "option", "", count === 0 ? "표시 안 함" : `${count}개`, { value: count }));
    }
    const row = element(doc, "div", "ui-settings-row");
    const info = element(doc, "div", "ui-settings-row-info");
    const status = element(doc, "span", "settings-row-error", "", { role: "status", "data-role": "newtab-pref-status" });
    info.appendChild(element(doc, "label", "ui-settings-row-title", "새 탭 최근 카드 수", { for: selectId }));
    info.appendChild(status);
    row.appendChild(info);
    const control = element(doc, "div", "ui-settings-row-ctrl");
    control.appendChild(select);
    row.appendChild(control);

    let committed = 4;
    let revision = 0;
    function paint(value) {
      committed = RECENT_COUNTS.includes(value) ? value : 4;
      select.value = String(committed);
    }
    function onStorage(changes, namespace) {
      if (signal.aborted || namespace !== "local" || !changes?.[RECENT_COUNT_KEY]) return;
      revision++;
      paint(changes[RECENT_COUNT_KEY].newValue);
    }
    async function load() {
      const started = revision;
      try {
        const saved = await storage?.local?.get(RECENT_COUNT_KEY);
        if (!signal.aborted && revision === started) paint(saved?.[RECENT_COUNT_KEY]);
      } catch { /* Keep the default or the most recent storage event. */ }
      finally { if (!signal.aborted) select.disabled = false; }
    }
    async function onChange(event) {
      if (signal.aborted || select.disabled || !event.isTrusted) return;
      const next = RECENT_COUNTS.find((count) => String(count) === select.value);
      if (next === undefined) { paint(committed); return; }
      status.textContent = "";
      if (next === committed) return;
      const started = revision;
      select.disabled = true;
      try {
        await storage.local.set({ [RECENT_COUNT_KEY]: next });
        if (!signal.aborted && revision === started) paint(next);
      } catch {
        if (!signal.aborted) {
          paint(committed);
          status.textContent = "새 탭 설정을 저장하지 못했습니다.";
        }
      } finally {
        if (!signal.aborted) select.disabled = false;
      }
    }
    paint(committed);
    select.disabled = true;
    select.addEventListener("change", onChange);
    own(() => select.removeEventListener?.("change", onChange));
    storage?.onChanged?.addListener(onStorage);
    own(() => storage?.onChanged?.removeListener?.(onStorage));
    void load();

    return [
      element(doc, "a", "ui-row", "비밀번호 생성기", { href: "password-generator.html" }),
      element(doc, "a", "ui-row", "사이트 요청 차단", { href: "privacy-filter.html" }),
      row,
    ];
  }

  function requireReply(reply, message) {
    if (reply?.ok !== true) throw new Error(reply?.error || message);
    return reply;
  }

  function preference(state) {
    const support = library("NaruSettingsCatalog", "./settings-catalog.js")?.preferenceSupport?.(state);
    if (support) return support;
    throw new Error("브라우저 설정을 불러오지 못했습니다.");
  }

  function languageName(tag) {
    try { return new Intl.DisplayNames(["ko"], { type: "language" }).of(tag) || tag; }
    catch { return tag; }
  }

  function mountPage(route, context, env = /** @type {any} */ ({})) {
    const renderers = { general, appearance, privacy, "site-permissions": sitePermissions };
    if (!Object.hasOwn(renderers, route.pageId) || context.signal.aborted) return;
    const { doc, signal, own } = context;
    const UI = library("NaruSettingsUI", "./settings-ui.js");
    const { ROW_BY_ID } = library("NaruSettingsCatalog", "./settings-catalog.js");
    const chrome = env.chrome ?? globals.chrome;
    const { api } = env;
    const cards = new Map();
    const entry = (id) => ROW_BY_ID[id];

    function card(id) {
      if (!cards.has(id)) {
        const node = element(doc, "div", "ui-settings-card");
        context.section(id).appendChild(node);
        cards.set(id, node);
      }
      return cards.get(id);
    }
    function row(id, parent = card(entry(id).sectionId), config = {}) {
      let el;
      let content;
      function show(next) {
        content = UI.createRow(doc, entry(id), next);
        if (!el) {
          el = content.el;
          parent.appendChild(el);
          return;
        }
        el.hidden = content.el.hidden;
        // The shell may already have focused the row for a search result.
        while (el.children.length) el.removeChild(el.children[0]);
        while (content.el.children.length) el.appendChild(content.el.children[0]);
      }
      show(config);
      return {
        show, error: (error) => content.setError(error), describe: (value) => content.setDescription(value),
      };
    }
    function button(label, action, attrs = {}) {
      const control = element(doc, "button", "ui-button", label, { type: "button", ...attrs });
      listen(control, "click", (event) => {
        if (event.isTrusted && !control.disabled) return action(event);
      });
      return control;
    }
    function listen(target, event, handler) {
      const active = (event) => { if (!signal.aborted) return handler(event); };
      target.addEventListener(event, active);
      own(() => target.removeEventListener?.(event, active));
    }
    function openRow(id, page, attrs = {}) {
      const open = button("열기", async () => {
        open.disabled = true;
        target.error(null);
        try {
          requireReply(await env.openPage?.(page), "화면을 열지 못했습니다.");
        } catch {
          if (!signal.aborted) target.error("화면을 열지 못했습니다. 다시 시도해 주세요.");
        } finally {
          if (!signal.aborted) open.disabled = false;
        }
      }, { "aria-label": entry(id).label, ...attrs });
      const target = row(id, undefined, { control: open });
    }
    function routeRow(id, destination, parent) {
      row(id, parent, { control: button("열기", () => context.navigate(destination), { "aria-label": entry(id).label }) });
    }
    async function controls(req) {
      return requireReply(await api?.settingsControls?.(req), "설정을 적용하지 못했습니다.");
    }
    async function preferenceRequest(method, request, ...args) {
      const bridge = api?.settingsControls;
      const reply = typeof bridge?.[method] === "function" ? await bridge[method](...args) : await bridge?.(request);
      return requireReply(reply, "설정을 적용하지 못했습니다.");
    }
    function nativeSelect(label, choices) {
      const select = /** @type {HTMLSelectElement} */ (element(doc, "select", "ui-input", "", { "aria-label": label }));
      for (const { id, label } of choices) select.appendChild(element(doc, "option", "", label, { value: id }));
      return select;
    }
    function prefSupport(state) {
      switch (state?.support) {
        case "unsupported": return { status: "unsupported" };
        case "managed": return { status: "managed", reason: "관리 정책에 따라 변경할 수 없습니다." };
        case "supported": return { status: "supported" };
        default: throw new Error("설정을 불러오지 못했습니다.");
      }
    }
    async function load(rows, read, paint, message) {
      try {
        const data = await read();
        if (!signal.aborted) paint(data);
      } catch {
        if (!signal.aborted) for (const item of rows) item.error(message);
      }
    }
    function select(id, target, choices, value, write, config = {}) {
      let committed = value;
      const widget = UI.createSelect(doc, { label: entry(id).label, choices, value, disabled: config.disabled ?? false,
        async onChange(next) {
          if (signal.aborted || widget.trigger.disabled) return;
          widget.trigger.disabled = true;
          target.error(null);
          try {
            const saved = await write(next);
            if (signal.aborted) return;
            if (!choices.some((choice) => choice.id === saved)) throw new Error("저장된 설정을 확인하지 못했습니다.");
            committed = saved;
          } catch (error) { if (!signal.aborted) target.error(error); }
          finally {
            if (!signal.aborted) { widget.setValue(committed); widget.trigger.disabled = false; }
          }
        },
      });
      own(widget.dispose);
      target.show({ support: config.support, control: widget.el });
      return { setValue(next) { committed = next; widget.setValue(next); } };
    }
    function switchRow(id, target, value, write, support = { status: "supported" }) {
      if (support.status === "unsupported") { target.show({ support }); return; }
      const widget = UI.createSwitch(doc, {
        label: entry(id).label, value, disabled: support.status !== "supported", onChange: write, onError: target.error,
      });
      own(widget.dispose);
      target.show({ support, control: widget.el });
    }

    function defaultBrowser() {
      const capability = env.canSetDefaultBrowser ?? env.isAvailable?.("canSetDefaultBrowser");
      const available = typeof capability === "function" ? capability() : capability;
      if (available === false || typeof api !== "function") return;
      const open = button("열기", async () => {
        open.disabled = true;
        target.error(null);
        try {
          const { status, json } = await api("POST", "/v1/default-apps", { action: "open" }, signal);
          if (status < 200 || status >= 300 || json?.action !== "open") throw new Error(json?.error || "Windows 기본 앱 설정 화면을 열지 못했습니다.");
          requireReply(json, "Windows 기본 앱 설정 화면을 열지 못했습니다.");
        } catch (error) { if (!signal.aborted) target.error(error); }
        finally { if (!signal.aborted) open.disabled = false; }
      }, { "aria-label": entry("set-default-browser").label });
      const target = row("set-default-browser", undefined, { control: open });
    }

    function newTabMode(target) {
      const area = chrome?.storage?.local;
      const change = chrome?.storage?.onChanged;
      let revision = 0;
      let mode;
      let busy = false;
      let widget;
      function apply(value) { mode = modeValue(value); widget?.setValue(mode); }
      const onStorage = (changes, namespace) => {
        if (signal.aborted || namespace !== "local" || !changes?.[MODE_KEY]) return;
        revision++;
        apply(changes[MODE_KEY].newValue);
      };
      change?.addListener(onStorage);
      if (change) own(() => change.removeListener(onStorage));
      const started = revision;
      return load([target], async () => (await area.get(MODE_KEY))[MODE_KEY], (initial) => {
        if (started === revision) apply(initial);
        widget = UI.createSegment(doc, { label: entry("new-tab-mode").label, choices: modeChoices, value: mode,
          async onChange(next) {
            if (signal.aborted || busy) return;
            busy = true;
            target.error(null);
            widget.el.setAttribute("aria-busy", "true");
            try {
              await area.set({ [MODE_KEY]: next });
              const stamp = revision;
              const saved = (await area.get(MODE_KEY))[MODE_KEY];
              if (!signal.aborted && stamp === revision) {
                if (saved !== "ask" && saved !== "search") throw new Error("저장된 새 탭 모드를 확인하지 못했습니다.");
                apply(saved);
              }
            } catch { if (!signal.aborted) target.error("새 탭 모드를 저장하지 못했습니다."); }
            finally { busy = false; if (!signal.aborted) widget.el.removeAttribute("aria-busy"); }
          },
        });
        own(widget.dispose);
        target.show({ control: widget.el });
      }, "새 탭 모드를 불러오지 못했습니다.");
    }

    function preferredLanguages(target, state) {
      const id = "preferred-languages";
      const support = preference(state);
      if (support.status === "unsupported") { target.show({ support }); return; }
      let saved = state.value;
      const describe = () => (saved?.effective?.length ? saved.effective : saved?.selected || []).map(languageName).join(", ");
      if (support.status !== "supported") {
        const open = button("편집", () => {}, { "aria-label": entry(id).label });
        open.disabled = true;
        target.show({ support, description: describe(), control: open });
        return;
      }

      let draft = [];
      let selectedIndex = 0;
      let busy = false;
      const body = element(doc, "div", "settings-card-body");
      const ordered = element(doc, "select", "ui-input", "", { size: "5", "aria-label": "기본 언어" });
      const available = element(doc, "select", "ui-input", "", { "aria-label": "추가할 언어" });
      const error = element(doc, "span", "settings-row-error", "", { role: "alert" });
      error.hidden = true;
      const remove = button("삭제", () => { draft.splice(selectedIndex, 1); selectedIndex = Math.min(selectedIndex, draft.length - 1); paint(); });
      const move = (delta) => {
        const next = selectedIndex + delta;
        [draft[selectedIndex], draft[next]] = [draft[next], draft[selectedIndex]];
        selectedIndex = next;
        paint();
      };
      const up = button("위로", () => move(-1));
      const down = button("아래로", () => move(1));
      const add = button("추가", () => {
        if (!available.value || draft.some((tag) => tag.toLowerCase() === available.value.toLowerCase())) return;
        draft.push(available.value);
        selectedIndex = draft.length - 1;
        paint();
      });
      function fill(control, tags, selected) {
        while (control.children.length) control.removeChild(control.children[0]);
        for (const tag of tags) control.appendChild(element(doc, "option", "", languageName(tag), { value: tag }));
        control.value = selected || "";
      }
      function syncActions() {
        remove.disabled = busy || draft.length <= 1 || selectedIndex < 0;
        up.disabled = busy || selectedIndex < 1;
        down.disabled = busy || selectedIndex < 0 || selectedIndex >= draft.length - 1;
        ordered.disabled = busy;
        available.disabled = busy || !available.value;
        add.disabled = available.disabled;
        dialog.confirm.disabled = busy || !draft.length;
      }
      function paint() {
        const chosen = new Set(draft.map((tag) => tag.toLowerCase()));
        const remaining = saved.choices.filter((tag) => !chosen.has(tag.toLowerCase()));
        const previouslyAvailable = available.value;
        fill(ordered, draft, draft[selectedIndex]);
        fill(available, remaining, remaining.includes(previouslyAvailable) ? previouslyAvailable : remaining[0]);
        syncActions();
      }
      function showError(message) { error.textContent = message; error.hidden = !message; }
      listen(ordered, "change", () => { selectedIndex = draft.indexOf(ordered.value); syncActions(); });
      listen(available, "change", syncActions);
      body.appendChild(ordered);
      const actions = element(doc, "div", "row-actions");
      for (const item of [remove, up, down]) actions.appendChild(item);
      body.appendChild(actions);
      const addActions = element(doc, "div", "row-actions");
      addActions.appendChild(available);
      addActions.appendChild(add);
      body.appendChild(addActions);
      body.appendChild(error);
      const open = button("편집", () => {
        if (busy) return;
        draft = [...saved.selected];
        selectedIndex = draft.length ? 0 : -1;
        showError("");
        paint();
        dialog.open(open);
      }, { "aria-label": entry(id).label });
      const dialog = UI.createModal(doc, { title: entry(id).label, body, trigger: open, initialFocus: ordered,
        confirmLabel: "저장", cancelLabel: "취소",
        async onConfirm(dialogSignal) {
          if (!draft.length || busy) return false;
          busy = true;
          syncActions();
          showError("");
          try {
            const value = [...draft];
            const result = await preferenceRequest("setPreferredLanguages", { op: "set_preferred_languages", value }, value);
            const confirmed = result.preferred_languages?.value;
            if (!confirmed || preference(result.preferred_languages).status !== "supported") throw new Error();
            if (!signal.aborted) { saved = confirmed; target.describe(describe()); }
            return true;
          } catch {
            if (!signal.aborted && !dialogSignal.aborted) showError("기본 언어를 저장하지 못했습니다.");
            return false;
          } finally { busy = false; if (!signal.aborted) syncActions(); }
        },
      });
      own(dialog.dispose);
      target.show({ support, description: describe(), control: open });
      context.main.appendChild(dialog.el);
    }

    function general() {
      defaultBrowser();
      const engine = row("default-search-engine");
      const mode = row("new-tab-mode");
      openRow("startup-pages", "startup_settings");
      const shot = row("screenshots");
      const languages = row("preferred-languages");
      const spell = row("spellcheck");
      openRow("import-bookmarks", "bookmark_transfer");
      openRow("import-browser", "browser_import");
      const version = row("browser-version");
      const check = button("업데이트 확인", () => updater?.checkNow());
      check.disabled = true;
      const update = row("check-for-updates", undefined, { control: check });
      const updater = library("NaruUpdateCheck", "./update-check.js")?.createController({
        api, signal, onChange({ currentVersion, status, message, busy, buttonLabel }) {
          version.describe(currentVersion);
          update.describe(status === "configured" ? "확인 전" : message);
          const unconfigured = status === "unconfigured";
          check.hidden = unconfigured;
          check.disabled = busy || unconfigured;
          check.textContent = buttonLabel;
        },
      });
      if (updater) own(updater.destroy);
      else update.error("업데이트 확인을 사용할 수 없습니다.");
      return Promise.all([
        updater?.ready,
        load([engine], async () => requireReply(await api?.browserSettings?.({ action: "get" }), "검색 엔진을 불러오지 못했습니다."), (reply) => {
          const choices = reply.engines?.map(({ id, name }) => ({ id, label: name }));
          if (!choices?.some(({ id }) => id === reply.searchEngine)) throw new Error();
          select("default-search-engine", engine, choices, reply.searchEngine, async (id) =>
            requireReply(await api.browserSettings({ action: "set_search_engine", id }), "검색 엔진을 저장하지 못했습니다.").searchEngine);
        }, "검색 엔진을 불러오지 못했습니다."),
        newTabMode(mode),
        load([shot], () => controls({ op: "get_all" }), (reply) => {
          if (typeof reply.settings?.screenshot_enabled !== "boolean") throw new Error();
          switchRow("screenshots", shot, reply.settings.screenshot_enabled, async (value) =>
            (await controls({ op: "set_screenshot_enabled", value })).settings?.screenshot_enabled);
        }, "스크린샷 설정을 불러오지 못했습니다."),
        load([languages, spell], () => preferenceRequest("getLanguageSettings", { op: "get_language_settings" }), (reply) => {
          for (const [target, render] of /** @type {Array<[ReturnType<typeof row>, () => void]>} */ ([
            [languages, () => preferredLanguages(languages, reply.preferred_languages)],
            [spell, () => switchRow("spellcheck", spell, reply.spellcheck_enabled?.value, async (value) => {
              const state = (await preferenceRequest("setSpellcheckEnabled", { op: "set_spellcheck_enabled", value }, value)).spellcheck_enabled;
              if (preference(state).status !== "supported") throw new Error("맞춤법 검사 설정을 저장하지 못했습니다.");
              return state.value;
            }, preference(reply.spellcheck_enabled))],
          ])) {
            try { render(); }
            catch { target.error("브라우저 설정을 불러오지 못했습니다."); }
          }
        }, "언어 설정을 불러오지 못했습니다."),
      ]);
    }

    function defaultZoom(target, initial) {
      const support = prefSupport(initial);
      if (support.status === "unsupported") { target.show({ support }); return; }
      const steps = initial.steps;
      if (!Array.isArray(steps) || !steps.length || !steps.every(Number.isInteger) || !Number.isInteger(initial.percent)) throw new Error();
      const percentages = steps.includes(initial.percent) ? steps : [...steps, initial.percent].sort((a, b) => a - b);
      const control = nativeSelect(entry("default-zoom").label, percentages.map((percent) => ({ id: percent, label: `${percent}%` })));
      const noticeId = "settings-default-zoom-notice";
      const notice = element(doc, "p", "settings-note", "", { id: noticeId, role: "status" });
      control.setAttribute("aria-describedby", noticeId);
      let saved = initial;
      function paint() {
        control.value = String(saved.percent);
        const same = Number.isFinite(saved.level) && Number.isFinite(saved.host_level)
          ? Math.abs(saved.level - saved.host_level) < 1e-8
          : saved.percent === saved.host_percent;
        notice.hidden = same;
        notice.textContent = same ? "" : `${saved.percent}%로 저장했습니다. 나루를 완전히 종료한 뒤 다시 열면 적용됩니다.`;
      }
      const group = element(doc, "div", "settings-zoom-control");
      group.appendChild(control);
      group.appendChild(notice);
      control.disabled = support.status !== "supported";
      target.show({ support, control: group });
      paint();
      listen(control, "change", async () => {
        if (control.disabled) return;
        const percent = Number(control.value);
        if (!steps.includes(percent) || percent === saved.percent) { paint(); return; }
        control.disabled = true;
        target.error(null);
        try {
          const reply = await preferenceRequest("setDefaultZoom", { op: "set_default_zoom", percent }, percent);
          if (!percentages.includes(reply.percent)) throw new Error();
          saved = { ...saved, ...reply };
        } catch {
          if (!signal.aborted) target.error("확대 비율을 저장하지 못했습니다.");
        } finally {
          if (!signal.aborted) { paint(); control.disabled = false; }
        }
      });
    }

    function defaultFontSize(target, initial) {
      const support = prefSupport(initial);
      if (support.status === "unsupported") { target.show({ support }); return; }
      const valid = (px) => Number.isInteger(px) && px >= 9 && px <= 72;
      if (!Number.isInteger(initial.px)) throw new Error();
      const control = /** @type {HTMLInputElement} */ (element(doc, "input", "ui-input settings-font-size", "", {
        type: "number", min: 9, max: 72, step: 1, "aria-label": entry("default-font-size").label,
      }));
      let committed = initial.px;
      control.value = String(committed);
      control.disabled = support.status !== "supported";
      async function apply() {
        if (control.disabled || control.value === String(committed)) return;
        const px = Number(control.value);
        if (!valid(px)) {
          target.error("글꼴 크기는 9~72 사이의 정수로 입력해 주세요.");
          return;
        }
        control.disabled = true;
        target.error(null);
        try {
          const reply = await preferenceRequest("setDefaultFontSize", { op: "set_default_font_size", px }, px);
          if (!valid(reply.px)) throw new Error();
          committed = reply.px;
        } catch {
          if (!signal.aborted) target.error("글꼴 크기를 저장하지 못했습니다.");
        } finally {
          if (!signal.aborted) { control.value = String(committed); control.disabled = false; }
        }
      }
      listen(control, "change", apply);
      listen(control, "blur", apply);
      listen(control, "input", () => target.error(null));
      target.show({ support, control });
    }

    function sidebarCustomization(target, initial) {
      let committed = initial;
      let pending = false;
      const el = element(doc, "div", "settings-sidebar-menu");
      const trigger = /** @type {HTMLButtonElement} */ (element(doc, "button", "ui-button ui-button--outline", "", { type: "button" }));
      const label = element(doc, "span");
      trigger.appendChild(label);
      const chevron = library("NaruIcons", "./ui-icons.js")?.icon?.(doc, "chevron-down");
      if (chevron) trigger.appendChild(chevron);
      el.appendChild(trigger);
      const title = entry("sidebar-bookmarks").label;
      const summary = (showBookmarks) => showBookmarks ? "채팅, 북마크" : "채팅";
      const items = (showBookmarks, busy = false) => [
        { id: "chats", label: "채팅", role: "checkbox", checked: true, disabled: true, keepOpen: true,
          attrs: { title: "채팅은 항상 사이드바에 표시됩니다." } },
        { id: "bookmarks", label: "북마크", role: "checkbox", checked: showBookmarks, disabled: busy, keepOpen: true },
      ];
      function paint() {
        const text = summary(committed);
        label.textContent = text;
        trigger.setAttribute("aria-label", `${title}, ${text}`);
      }
      const menu = library("NaruMenu", "./ui-menu.js").create(doc, {
        trigger, items: items(committed), label: title, placement: "bottom-end",
        win: env.win ?? doc.defaultView ?? globals,
        async onSelect(item, checked) {
          if (item.id !== "bookmarks") return;
          if (signal.aborted || pending || trigger.disabled) {
            menu.updateItem("bookmarks", { checked: committed, disabled: pending });
            return;
          }
          pending = true;
          trigger.disabled = true;
          menu.updateItem("bookmarks", { checked: committed, disabled: true });
          target.error(null);
          try {
            const saved = (await controls({ op: "set_sidebar_bookmarks", value: Boolean(checked) })).settings?.sidebar_bookmarks;
            if (signal.aborted) return;
            if (typeof saved !== "boolean") throw new Error("저장된 설정을 확인하지 못했습니다.");
            committed = saved;
          } catch (error) {
            if (!signal.aborted) target.error(error);
          } finally {
            pending = false;
            if (!signal.aborted) {
              trigger.disabled = false;
              menu.updateItem("bookmarks", { checked: committed, disabled: false });
              paint();
            }
          }
        },
      });
      menu.mount(el);
      own(menu.dispose);
      listen(trigger, "click", () => { if (!trigger.disabled) menu.toggle(); });
      paint();
      target.show({ control: el });
    }

    function appearance() {
      const theme = env.appearance ?? globals.NaruAppearance;
      const themeRow = row("theme");
      if (theme) {
        const menu = select("theme", themeRow, themeChoices, theme.read(), (value) => {
          if (!theme.set(value)) throw new Error("테마를 저장하지 못했습니다.");
          return theme.read();
        });
        own(theme.subscribe?.(menu.setValue));
      } else themeRow.error("테마 설정을 불러오지 못했습니다.");
      const zoom = row("default-zoom");
      const fontSize = row("default-font-size");
      const bookmarks = row("sidebar-bookmarks");
      const recent = row("sidebar-recent-chats");
      const order = row("tab-switch-order");
      const position = row("new-tab-position");
      const shortcutSection = context.section("keyboard-shortcuts");
      const shortcuts = library("NaruShortcutsSettings", "./shortcuts-settings.js")?.create(doc, {
        api, win: env.win ?? doc.defaultView ?? globals, signal,
      }, { compact: true });
      if (shortcuts) {
        shortcutSection.appendChild(shortcuts.el);
        own(shortcuts.dispose);
      }
      routeRow("extension-shortcuts", "extensions", shortcuts?.card || shortcutSection);
      return Promise.all([
        shortcuts?.load(),
        load([zoom], () => preferenceRequest("getDefaultZoom", { op: "get_default_zoom" }), (reply) => defaultZoom(zoom, reply),
          "확대 비율을 불러오지 못했습니다."),
        load([fontSize], () => preferenceRequest("getDefaultFontSize", { op: "get_default_font_size" }), (reply) => defaultFontSize(fontSize, reply),
          "글꼴 크기를 불러오지 못했습니다."),
        load([bookmarks, recent, order, position], () => controls({ op: "get_all" }), ({ settings }) => {
          if (typeof settings?.sidebar_bookmarks !== "boolean") throw new Error();
          sidebarCustomization(bookmarks, settings.sidebar_bookmarks);
          for (const [id, target, field, choices] of [
            ["sidebar-recent-chats", recent, "sidebar_recent_chats", options([[3, "3개"], [5, "5개"], [10, "10개"]])],
            ["tab-switch-order", order, "tab_switch_order", options([["mru", "최근 사용순"], ["tab_order", "탭 순서"]])],
            ["new-tab-position", position, "new_tab_position", options([["top", "맨 위"], ["bottom", "맨 아래"]])],
          ]) {
            if (choices.some(({ id: value }) => value === settings[field])) {
              select(id, target, choices, settings[field], async (value) =>
                (await controls({ op: `set_${field}`, value })).settings?.[field]);
            } else target.error("설정값을 불러오지 못했습니다.");
          }
        }, "모양 설정을 불러오지 못했습니다."),
      ]);
    }

    function adBlocking() {
      const id = "ad-tracker-blocking";
      const shieldIcons = library("NaruIcons", "./ui-icons.js");
      if (shieldIcons?.spot && typeof doc.createElementNS === "function") {
        const banner = element(doc, "div", "settings-shield-banner", "", { "data-role": "settings-shield-banner" });
        const copy = element(doc, "div", "ui-settings-row-info");
        copy.appendChild(element(doc, "div", "settings-shield-banner-title", "나루 방패 활성"));
        copy.appendChild(element(doc, "div", "settings-shield-banner-desc", "일반 광고, 추적기, YouTube 플레이어 광고를 로컬에서 3중 차단합니다."));
        banner.appendChild(shieldIcons.spot(doc, "shield", { size: 32 }));
        banner.appendChild(copy);
        const sec = context.section("ad-blocking");
        if (typeof sec.insertBefore === "function") sec.insertBefore(banner, sec.children?.[0] || null);
        else sec.appendChild(banner);
      }
      const enabled = row(id);
      const panelId = "settings-filter-editor";
      const disclosure = button("열기", () => {
        editor.el.hidden = !editor.el.hidden;
        disclosure.textContent = editor.el.hidden ? "열기" : "닫기";
        disclosure.setAttribute("aria-expanded", String(!editor.el.hidden));
      }, { "aria-label": entry("manage-filters").label, "aria-expanded": "false", "aria-controls": panelId });
      const manage = row("manage-filters", undefined, { control: disclosure });
      let ready = false;
      let busy = false;
      const widget = UI.createSwitch(doc, { label: entry(id).label,
        disabled: true, value: false, onChange: async (value) => (await run({ action: "set_enabled", enabled: value })).enabled,
        onError: enabled.error,
      });
      own(widget.dispose);
      const editor = library("NaruSettingsPanels", "./settings-panels.js").createFilterEditor(doc, {
        async run(payload) {
          try { return Boolean(await run(payload)); }
          catch (error) { if (!signal.aborted) manage.error(error); return false; }
        },
      });
      editor.el.setAttribute("id", panelId);
      editor.el.hidden = true;
      card(entry(id).sectionId).appendChild(editor.el);
      async function run(payload) {
        if (signal.aborted || busy) return null;
        busy = true;
        editor.setDisabled(true);
        widget.setDisabled(true);
        if (payload.action !== "set_enabled") manage.error(null);
        try {
          const reply = requireReply(await api?.adblock?.(payload), "광고 차단 설정을 적용하지 못했습니다.");
          if (signal.aborted) return null;
          if (typeof reply.enabled !== "boolean" || !Array.isArray(reply.subscriptions) || !Array.isArray(reply.custom_rules)) {
            throw new Error("광고 차단 상태를 확인하지 못했습니다.");
          }
          if (!ready) { enabled.show({ control: widget.el }); ready = true; }
          if (payload.action !== "set_enabled") widget.setValue(reply.enabled);
          editor.paint(reply, payload.action);
          const count = reply.subscription_rule_count;
          const builtinCount = reply.builtin_rule_count;
          if (!reply.enabled) {
            manage.describe(Number.isSafeInteger(count) && count >= 0 ? "활성 구독 규칙 0개" : "");
          } else if (Number.isSafeInteger(count) && count > 0) {
            manage.describe(`활성 구독 규칙 ${count}개`);
          } else if (Number.isSafeInteger(builtinCount) && builtinCount > 0) {
            manage.describe(`기본 규칙 ${builtinCount}개`);
          } else {
            manage.describe(Number.isSafeInteger(count) && count >= 0 ? `활성 구독 규칙 ${count}개` : "");
          }
          return reply;
        } finally {
          busy = false;
          if (!signal.aborted) { editor.setDisabled(!ready); widget.setDisabled(!ready); }
        }
      }
      return load([enabled, manage], () => run({ action: "get" }), () => {}, "광고 차단 설정을 불러오지 못했습니다.");
    }

    function privacy() {
      openRow("clear-browsing-data", "history_clear", { "data-role": "open-native-clear" });
      openRow("view-browsing-history", "history_view");
      routeRow("site-settings", "site-permissions");
      const cookies = row("third-party-cookies", undefined,
        typeof env.setAvailable === "function" && env.isAvailable?.("thirdPartyCookies") === false
          ? { support: { status: "unsupported" } }
          : {});
      return Promise.all([
        adBlocking(),
        load([cookies], () => preferenceRequest("getCookiePolicy", { op: "get_cookie_policy" }), ({ third_party_cookies: state }) => {
          const support = preference(state);
          env.setAvailable?.("thirdPartyCookies", support.status !== "unsupported");
          if (support.status === "unsupported") { cookies.show({ support }); return; }
          if (support.status === "supported" && !cookieChoices.some(({ id }) => id === state.value)) throw new Error();
          select("third-party-cookies", cookies, cookieChoices, state.value, async (value) => {
            const saved = (await preferenceRequest("setThirdPartyCookies", { op: "set_third_party_cookies", value }, value)).third_party_cookies;
            if (preference(saved).status !== "supported") throw new Error("서드 파티 쿠키 설정을 저장하지 못했습니다.");
            return saved.value;
          }, { support, disabled: support.status === "managed" });
        }, "서드 파티 쿠키 설정을 불러오지 못했습니다."),
      ]);
    }

    async function sitePermissions() {
      const permissions = options([
        ["notifications", "알림"], ["camera", "카메라"], ["microphone", "마이크"],
        ["geolocation", "위치"], ["clipboard", "클립보드"],
      ]);
      const decisions = options([["ask", "물어보기"], ["allow", "허용"], ["block", "차단"]]);
      const originInput = /** @type {HTMLInputElement} */ (element(doc, "input", "ui-input", "", {
        type: "url", placeholder: "https://example.com", "aria-label": "사이트 주소", autocomplete: "off", spellcheck: "false",
      }));
      const permissionInput = nativeSelect("권한", permissions);
      const decisionInput = nativeSelect("권한 설정", decisions);
      const save = /** @type {HTMLButtonElement} */ (element(doc, "button", "ui-button", "저장", { type: "submit" }));
      const form = element(doc, "form", "settings-site-permission-form row-actions", "", { novalidate: "" });
      for (const control of [originInput, permissionInput, decisionInput, save]) form.appendChild(control);
      const error = element(doc, "p", "settings-row-error", "", { role: "alert" });
      error.hidden = true;
      const list = element(doc, "ul", "ui-settings-card settings-site-permission-list", "", { "aria-label": "저장된 사이트 권한" });
      const empty = element(doc, "p", "settings-note", "저장된 사이트 권한이 없습니다.");
      empty.hidden = true;
      for (const node of [form, error, list, empty]) context.main.appendChild(node);

      const invalidOrigin = "사이트 주소를 https://example.com 형식으로 입력해 주세요.";
      function normalizeOrigin(text) {
        const raw = String(text || "").trim();
        if (!/^https?:\/\/[^\s/\\?#@*]+\/?$/i.test(raw)) return "";
        try { return new URL(raw).origin; }
        catch { return ""; }
      }
      const highlighted = normalizeOrigin(route.origin);
      originInput.value = highlighted;
      let busy = false;
      const ruleControls = new Map();
      function setError(message) {
        error.textContent = message;
        error.hidden = !message;
      }
      function disable(value) {
        busy = value;
        for (const control of [save, ...ruleControls.values()]) control.disabled = value;
      }
      function paint(rules) {
        if (!Array.isArray(rules)) throw new Error();
        while (list.children.length) list.removeChild(list.children[0]);
        ruleControls.clear();
        for (const rule of rules) {
          const permission = permissions.find(({ id }) => id === rule.permission);
          if (!permission || !decisions.some(({ id }) => id === rule.decision) || rule.decision === "ask") continue;
          const row = element(doc, "li", "ui-settings-row");
          if (rule.origin === highlighted) row.setAttribute("data-highlighted", "true");
          const info = element(doc, "div", "ui-settings-row-info");
          info.appendChild(element(doc, "span", "ui-settings-row-title", rule.origin));
          info.appendChild(element(doc, "span", "ui-settings-row-desc", permission.label));
          row.appendChild(info);
          const select = nativeSelect(`${rule.origin} ${permission.label}`, decisions);
          select.value = rule.decision;
          const key = `${rule.origin} ${rule.permission}`;
          ruleControls.set(key, select);
          select.addEventListener("change", async () => {
            if (signal.aborted || busy) return;
            const wasFocused = doc.activeElement === select;
            const saved = await update({ origin: rule.origin, permission: rule.permission, decision: select.value });
            if (signal.aborted) return;
            if (!saved) select.value = rule.decision;
            if (wasFocused && (!doc.activeElement || doc.activeElement === doc.body)) {
              (ruleControls.get(key) || originInput).focus();
            }
          });
          row.appendChild(select);
          list.appendChild(row);
        }
        empty.hidden = ruleControls.size > 0;
      }
      async function update(rule) {
        disable(true);
        setError("");
        try {
          const reply = await preferenceRequest("setSitePermission", { op: "set_site_permission", ...rule }, rule);
          if (!signal.aborted) paint(reply.rules);
          return true;
        } catch (failure) {
          if (!signal.aborted) setError(failure?.message === "invalid_origin" ? invalidOrigin : "사이트 권한을 저장하지 못했습니다.");
          return false;
        } finally {
          if (!signal.aborted) disable(false);
        }
      }
      listen(form, "submit", (event) => {
        event.preventDefault();
        if (busy) return;
        if (!normalizeOrigin(originInput.value)) {
          setError(invalidOrigin);
          originInput.focus();
          return;
        }
        return update({ origin: originInput.value.trim(), permission: permissionInput.value, decision: decisionInput.value });
      });
      disable(true);
      try {
        const reply = await preferenceRequest("listSitePermissions", { op: "list_site_permissions" });
        if (!signal.aborted) paint(reply.rules);
      } catch {
        if (!signal.aborted) setError("사이트 권한을 불러오지 못했습니다.");
      } finally {
        if (!signal.aborted) disable(false);
      }
    }

    return renderers[route.pageId]();
  }

  const exported = Object.freeze({ mountPage, createDevicesExtras });
  if (typeof module === "object" && module.exports) module.exports = exported;
  else globals.NaruSettingsPersonal = exported;
})(globalThis);
