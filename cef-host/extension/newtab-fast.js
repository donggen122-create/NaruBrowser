// Ultra-lightweight Zero-AI New Tab entrypoint.
// Keeps full Search, Address Suggestions, Shortcuts, Top Sites, Ask handoff (on-demand only),
// and dynamic Local Search loading without pulling ai/index.js or /v1/state subscriptions on every tab.
/** @param {any} root */
(function (root) {
  "use strict";

  const PREF_MODE_KEY = "naru.newtab.defaultMode";
  const LOCAL_SEARCH_MESSAGE = "naru:local-search-open";
  const PROMPT_MAX_CHARS = 8000;

  /**
   * Minimal DOM helper compatible with NewtabShortcuts / NewtabTopSites.
   * @param {Document} doc
   * @param {string} tag
   * @param {{ cls?: string, text?: string, attrs?: Record<string, string>, props?: Record<string, any>, on?: Record<string, Function> }} [opts]
   * @param {any[]} [kids]
   * @returns {HTMLElement}
   */
  function h(doc, tag, opts = {}, kids = []) {
    const el = doc.createElement(tag);
    if (opts.cls) el.className = opts.cls;
    if (opts.text !== undefined) el.textContent = String(opts.text);
    if (opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        if (v !== undefined && v !== null) el.setAttribute(k, String(v));
      }
    }
    if (opts.props) {
      for (const [k, v] of Object.entries(opts.props)) {
        /** @type {any} */ (el)[k] = v;
      }
    }
    if (opts.on) {
      for (const [ev, fn] of Object.entries(opts.on)) {
        if (typeof fn === "function") el.addEventListener(ev, /** @type {EventListener} */ (fn));
      }
    }
    for (const child of Array.isArray(kids) ? kids : []) {
      if (child) el.appendChild(child);
    }
    return el;
  }

  /** @param {HTMLElement} parent @param {HTMLElement[]} desired */
  function reconcile(parent, desired) {
    const list = Array.isArray(desired) ? desired : [];
    const keep = new Set(list);
    for (const child of Array.from(parent.children)) {
      if (!keep.has(/** @type {HTMLElement} */ (child))) parent.removeChild(child);
    }
    for (let i = 0; i < list.length; i++) {
      const node = list[i];
      const cur = parent.children[i] || null;
      if (cur !== node) parent.insertBefore(node, cur);
    }
  }

  /** @param {string} name */
  function iconNode(doc, name) {
    const icons = /** @type {any} */ (root).NaruIcons;
    if (icons && typeof icons.icon === "function") return icons.icon(doc, name, 16);
    return null;
  }

  /** @param {Document} doc @param {Window} win @param {any} chrome @param {any} api */
  function mountNewTab(doc, win, chrome, api) {
    const app = doc.getElementById("app");
    if (!app) return null;

    let alive = true;
    let mode = "search";
    let submitting = false;
    let composing = false;
    let localSearchPromise = null;
    let localSearchCtrl = null;
    let localSearchBtnEl = null;
    /** @type {any[]} */
    let cachedChats = [];

    const status = h(doc, "p", {
      cls: "notice",
      attrs: { role: "status", "aria-live": "polite", "data-role": "start-status" },
    });
    status.hidden = true;
    const notify = (msg) => {
      const text = typeof msg === "string" ? msg.trim() : "";
      status.textContent = text;
      status.hidden = !text;
    };

    const input = /** @type {HTMLInputElement} */ (h(doc, "input", {
      cls: "start-input",
      attrs: {
        type: "search",
        autocomplete: "off",
        spellcheck: "false",
        placeholder: "검색어 또는 웹 주소",
        "aria-label": "검색어 또는 웹 주소",
        "data-role": "start-input",
      },
    }));

    const submitBtn = /** @type {HTMLButtonElement} */ (h(doc, "button", {
      cls: "ui-button ui-button--brand ui-button--sm start-submit-btn",
      text: "이동",
      attrs: { type: "submit", "data-role": "start-submit" },
    }));

    const searchBtn = /** @type {HTMLButtonElement} */ (h(doc, "button", {
      cls: "start-mode-button",
      text: "웹 검색",
      attrs: { type: "button", "aria-pressed": "true", "data-mode": "search" },
      on: { click: () => setMode("search") },
    }));

    const askBtn = /** @type {HTMLButtonElement} */ (h(doc, "button", {
      cls: "start-mode-button",
      text: "AI 질문",
      attrs: { type: "button", "aria-pressed": "false", "data-mode": "ask" },
      on: { click: () => setMode("ask") },
    }));

    const modeBar = h(doc, "div", {
      cls: "start-mode",
      attrs: { role: "group", "aria-label": "입력 방식" },
    }, [searchBtn, askBtn]);

    function updateModeUi() {
      const isAsk = mode === "ask";
      searchBtn.setAttribute("aria-pressed", String(!isAsk));
      askBtn.setAttribute("aria-pressed", String(isAsk));
      input.placeholder = isAsk ? "나루 AI에게 물어보세요" : "검색어 또는 웹 주소";
      input.setAttribute("aria-label", isAsk ? "AI 질문 입력" : "검색어 또는 웹 주소");
      submitBtn.textContent = isAsk ? "묻기" : "이동";
    }

    function setMode(next) {
      const normalized = next === "ask" ? "ask" : "search";
      if (normalized === mode) return;
      mode = normalized;
      updateModeUi();
      notify("");
      if (suggestCtrl && typeof suggestCtrl.setMode === "function") suggestCtrl.setMode();
      input.focus();
    }

    async function navigateUrl(rawUrl, inNewTab = false, checkAlive) {
      const stillAlive = typeof checkAlive === "function" ? checkAlive() : alive;
      if (!stillAlive) return null;
      const disposition = inNewTab ? "beside" : "current";
      if (api && typeof api.newtabNavigate === "function") {
        const res = await api.newtabNavigate({ input: rawUrl, disposition });
        if (res && res.ok === true) return { kind: "url" };
        throw new Error((res && res.error) || "주소를 열 수 없습니다.");
      }
      if (inNewTab && chrome?.tabs?.create) {
        await chrome.tabs.create({ url: rawUrl, active: false });
        return { kind: "url" };
      }
      if (chrome?.tabs?.update) {
        await chrome.tabs.update({ url: rawUrl });
        return { kind: "url" };
      }
      win.location.assign(rawUrl);
      return { kind: "url" };
    }

    async function navigatePageHere(relPath) {
      const target = chrome?.runtime?.getURL ? chrome.runtime.getURL(relPath) : relPath;
      if (chrome?.tabs?.update) {
        try {
          await chrome.tabs.update({ url: target });
          return;
        } catch { /* fall through */ }
      }
      win.location.assign(target);
    }

    async function openPageInNewTab(relPath) {
      const target = chrome?.runtime?.getURL ? chrome.runtime.getURL(relPath) : relPath;
      if (chrome?.tabs?.create) {
        try {
          await chrome.tabs.create({ url: target });
          return;
        } catch { /* fall through */ }
      }
      if (typeof api === "function") {
        const reply = await api("POST", "/v1/frame", { action: "open_naru_page", page: relPath }).catch(() => null);
        if (reply && (reply.ok === true || (reply.json && reply.json.ok === true))) return;
      }
      win.open(target, "_blank", "noopener");
    }

    function newDraftNonce() {
      const c = /** @type {any} */ (win).crypto;
      if (!c || typeof c.getRandomValues !== "function") return "";
      const bytes = new Uint8Array(24);
      c.getRandomValues(bytes);
      let s = "";
      for (let i = 0; i < bytes.length; i++) s += String.fromCharCode(bytes[i]);
      return win.btoa(s).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
    }

    async function submitAsk(prompt) {
      const clean = prompt.trim();
      if (!clean) return;
      if (Array.from(clean).length > PROMPT_MAX_CHARS) {
        notify("메시지는 8,000자까지 보낼 수 있습니다.");
        return;
      }
      if (!api || typeof api !== "function" || typeof api.command !== "function") {
        await navigatePageHere("conversation.html");
        return;
      }
      const stateReply = await api("GET", "/v1/state?since=0");
      const ai = stateReply && stateReply.status === 200 && stateReply.json && stateReply.json.ok === true
        ? stateReply.json.ai
        : null;
      if (!ai) {
        notify("나루 연결 상태를 확인하지 못했습니다.");
        return;
      }
      const providers = Array.isArray(ai.providers) ? ai.providers : [];
      const info = providers.find((item) => item && item.provider === ai.provider) || null;
      const connected = Boolean(info && info.available === true && info.connected === true);
      if (!connected) {
        notify("연결된 AI 계정이 없습니다. 설정에서 계정을 연결해 주세요.");
        return;
      }
      if (!ai.model) {
        notify("사용할 모델을 찾지 못했습니다. 설정에서 모델을 확인해 주세요.");
        return;
      }
      const created = await api.command({
        type: "ai_new_conversation",
        provider: ai.provider || "",
        model: ai.model || "",
        project_id: null,
        return_conversation_id: true,
      });
      if (!created || !created.ok) {
        notify(created?.error || "새 대화를 시작하지 못했습니다.");
        return;
      }
      const convId = typeof created.conversation_id === "string" ? created.conversation_id.trim() : "";
      const draftOnly = Boolean(ai.agent && ai.agent.available && ai.agent.enabled);
      if (draftOnly && convId && typeof chrome?.runtime?.sendMessage === "function") {
        const version = `${newDraftNonce() || "nt"}:1`;
        const staged = await new Promise((resolve) => {
          try {
            chrome.runtime.sendMessage(
              { type: "naru:conversation-drafts", action: "stage", owner: convId, text: clean, version },
              (res) => resolve(res && res.ok === true),
            );
          } catch {
            resolve(false);
          }
        });
        if (staged) {
          await navigatePageHere("conversation.html");
          return;
        }
      }
      if (ai.model) {
        await api.command({
          type: "ai_send",
          provider: ai.provider || "",
          model: ai.model,
          prompt: clean,
          ...(convId ? { expected_active_id: convId } : {}),
        });
      }
      await navigatePageHere("conversation.html");
    }

    async function handleSubmit(inNewTab = false) {
      if (submitting || !alive) return;
      const raw = input.value || "";
      const text = raw.trim();
      if (!text) return;
      submitting = true;
      submitBtn.disabled = true;
      notify("");
      try {
        if (mode === "ask") {
          await submitAsk(text);
          return;
        }
        if (api && typeof api.newtabSearch === "function") {
          const reply = await api.newtabSearch({ text });
          if (reply && reply.ok === true && typeof reply.url === "string" && reply.url) {
            await navigateUrl(reply.url, inNewTab, () => alive);
            return;
          }
          notify((reply && reply.error) || "검색 결과를 열지 못했습니다.");
          return;
        }
        const looksUrl = /^https?:\/\//i.test(text);
        const fallbackUrl = looksUrl ? text : `https://www.google.com/search?q=${encodeURIComponent(text)}`;
        await navigateUrl(fallbackUrl, inNewTab, () => alive);
      } catch (err) {
        notify(err && err.message ? err.message : "요청을 처리하지 못했습니다.");
      } finally {
        submitting = false;
        submitBtn.disabled = false;
      }
    }

    const form = /** @type {HTMLFormElement} */ (h(doc, "form", {
      cls: "start-search",
      attrs: { "data-role": "start-form" },
      on: {
        submit: (/** @type {Event} */ e) => {
          e.preventDefault();
          return handleSubmit(false);
        },
      },
    }, [input, submitBtn]));

    const suggestApi = /** @type {any} */ (root).NaruNewtabSuggestions;
    const suggestCtrl = suggestApi && typeof suggestApi.mount === "function"
      ? suggestApi.mount({
          doc,
          win,
          chrome,
          input,
          form,
          switchLabel: "주소 제안",
          getMode: () => mode,
          navigate: (url, inNewTab, checkAlive) => navigateUrl(url, inNewTab, checkAlive),
          notify,
        })
      : null;

    input.addEventListener("compositionstart", () => { composing = true; });
    input.addEventListener("compositionend", () => { composing = false; });
    // The suggestion list gets first use of Enter when it has a selected address.
    input.addEventListener("keydown", (/** @type {KeyboardEvent} */ e) => {
      if (e.defaultPrevented || composing || e.isComposing || e.keyCode === 229) return;
      if (e.key === "Enter" && e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
        e.preventDefault();
        void handleSubmit(true);
      }
    });

    const searchAnchor = h(doc, "div", { cls: "start-suggest-anchor" }, [
      form,
      suggestCtrl?.el,
      suggestCtrl?.status,
    ]);

    const shortcutsApi = /** @type {any} */ (root).NaruNewtabShortcuts;
    const shortcutsEl = shortcutsApi && typeof shortcutsApi.mount === "function"
      ? shortcutsApi.mount({ doc, win, chrome, h, navigate: navigateUrl })
      : null;

    const options = h(doc, "div", {
      cls: "start-options-panel",
      attrs: { id: "start-options", popover: "auto", role: "group", "aria-label": "새 탭 표시 설정" },
    });
    if (suggestCtrl?.toggle) {
      options.appendChild(h(doc, "div", { cls: "start-option" }, [
        h(doc, "span", { text: "주소 제안" }), suggestCtrl.toggle,
      ]));
    }
    const topSitesApi = /** @type {any} */ (root).NaruNewtabTopSites;
    const topSitesEl = topSitesApi && typeof topSitesApi.mount === "function"
      ? topSitesApi.mount({ doc, win, chrome, h, reconcile, options })
      : null;
    const optionsBtn = h(doc, "button", {
      cls: "ui-button ui-button--sm start-link start-options-button",
      attrs: { type: "button", popovertarget: "start-options", "data-role": "start-options-button", "aria-label": "표시 설정", title: "표시 설정" },
    }, [iconNode(doc, "eye"), h(doc, "span", { text: "표시 설정" })]);

    const localSearchMount = h(doc, "div", { attrs: { "data-role": "local-search-host" } });

    async function ensureLocalSearchLoaded() {
      if (localSearchCtrl) return localSearchCtrl;
      if (!localSearchPromise) {
        localSearchPromise = (async () => {
          if (!doc.querySelector('link[data-naru-local-search]')) {
            const link = doc.createElement("link");
            link.rel = "stylesheet";
            link.href = "local-search.css";
            link.setAttribute("data-naru-local-search", "1");
            doc.head?.appendChild(link);
          }
          if (!/** @type {any} */ (root).NaruLocalSearch) {
            await new Promise((resolve, reject) => {
              const s = doc.createElement("script");
              s.src = "local-search.js";
              s.onload = () => resolve(undefined);
              s.onerror = () => reject(new Error("local-search load failed"));
              doc.body?.appendChild(s);
            });
          }
          const lsApi = /** @type {any} */ (root).NaruLocalSearch;
          if (lsApi && typeof lsApi.mount === "function") {
            localSearchCtrl = lsApi.mount({
              doc,
              win,
              chrome,
              container: localSearchMount,
              listChats: () => cachedChats,
              openChat: async (id) => {
                if (api && typeof api.command === "function" && id) {
                  const res = await api.command({ type: "ai_select_conversation", id });
                  if (!res || !res.ok) return false;
                }
                await navigatePageHere("conversation.html");
                return true;
              },
            });
            if (localSearchCtrl?.el) localSearchMount.appendChild(localSearchCtrl.el);
          }
          return localSearchCtrl;
        })().catch(() => null);
      }
      return localSearchPromise;
    }

    async function refreshCachedChatsOnce() {
      if (typeof api !== "function") return;
      try {
        const reply = await api("GET", "/v1/state?since=0");
        const convs = reply && reply.status === 200 && reply.json && reply.json.ok === true
          ? reply.json.ai?.workspace?.conversations
          : null;
        if (Array.isArray(convs)) {
          cachedChats = convs.filter((c) => c && !c.archived);
        }
      } catch { /* ignore */ }
    }

    async function openLocalSearch() {
      const [, ctrl] = await Promise.all([refreshCachedChatsOnce(), ensureLocalSearchLoaded()]);
      if (ctrl && typeof ctrl.open === "function") {
        ctrl.open({ returnFocusTo: localSearchBtnEl });
      }
    }

    const linkBtn = (label, iconName, role, onClick) => h(doc, "button", {
      cls: "ui-button ui-button--sm start-link",
      attrs: { type: "button", "data-role": role },
      on: { click: onClick },
    }, [iconNode(doc, iconName), h(doc, "span", { text: label })]);

    localSearchBtnEl = linkBtn("내 기록 검색", "search", "open-local-search", () => openLocalSearch());
    localSearchBtnEl.title = "열린 탭, 북마크, 방문 기록과 대화 검색";
    // Keep local history search separate from queries sent to a search engine or AI.
    const searchToolbar = h(doc, "div", { cls: "start-search-toolbar" }, [modeBar, localSearchBtnEl]);
    const searchEntry = h(doc, "div", { cls: "start-search-entry" }, [searchToolbar, searchAnchor]);

    const links = h(doc, "nav", { cls: "start-links", attrs: { "aria-label": "나루 페이지" } }, [
      linkBtn("대화", "chat", "open-conversation", () => { void navigatePageHere("conversation.html"); }),
      linkBtn("금고", "lock", "open-vault", () => { void openPageInNewTab("vault.html"); }),
      linkBtn("작업", "list", "open-tasks", () => { void openPageInNewTab("tasks.html"); }),
      linkBtn("설정", "gear", "open-settings", () => { void openPageInNewTab("settings.html"); }),
    ]);

    const iconsApi = /** @type {any} */ (root).NaruIcons;
    const brandMark = iconsApi && typeof iconsApi.brandMark === "function"
      ? iconsApi.brandMark(doc, { size: 40 })
      : null;
    const brand = h(doc, "h1", { cls: "brand" }, [brandMark, h(doc, "span", { text: "나루" })]);
    const brandWrap = h(doc, "header", { cls: "start-brand-wrap" }, [brand]);
    const siteSections = h(doc, "div", { cls: "start-sites" }, [shortcutsEl, topSitesEl]);

    const inner = h(doc, "div", { cls: "start-inner" }, [
      brandWrap,
      searchEntry,
      status,
      localSearchMount,
      h(doc, "div", { cls: "start-tools" }, [links, optionsBtn, options, siteSections]),
    ]);
    const main = h(doc, "main", { cls: "start", attrs: { "data-role": "start-main" } }, [inner]);
    while (app.firstChild) app.removeChild(app.firstChild);
    app.appendChild(main);

    const readDefaultMode = async () => {
      try {
        const area = chrome?.storage?.local;
        if (!area) return;
        const got = await area.get([PREF_MODE_KEY]);
        if (got && got[PREF_MODE_KEY] === "ask") setMode("ask");
      } catch { /* ignore */ }
    };
    void readDefaultMode();

    const onHashOrMessage = () => {
      if (win.location && win.location.hash === "#local-search") {
        void openLocalSearch();
      }
    };
    win.addEventListener?.("hashchange", onHashOrMessage);
    if (typeof chrome?.runtime?.onMessage?.addListener === "function") {
      chrome.runtime.onMessage.addListener((/** @type {any} */ msg) => {
        if (msg && msg.type === LOCAL_SEARCH_MESSAGE) {
          void openLocalSearch();
        }
        return false;
      });
    }
    onHashOrMessage();
    input.focus();

    return {
      input,
      setMode,
      getMode: () => mode,
      openLocalSearch,
      destroy() {
        alive = false;
        win.removeEventListener?.("hashchange", onHashOrMessage);
        if (suggestCtrl && typeof suggestCtrl.destroy === "function") suggestCtrl.destroy();
        if (localSearchCtrl && typeof localSearchCtrl.destroy === "function") localSearchCtrl.destroy();
      },
    };
  }

  const api = { mountNewTab, h, reconcile };
  (/** @type {any} */ (root)).NaruNewTabFast = api;
  if (typeof module === "object" && module.exports) {
    module.exports = api;
  } else if (root.document) {
    const boot = () => {
      const r = /** @type {any} */ (root);
      mountNewTab(r.document, r, r.chrome, r.naruApi);
    };
    if (root.document.readyState === "loading") {
      root.document.addEventListener("DOMContentLoaded", boot, { once: true });
    } else {
      boot();
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
