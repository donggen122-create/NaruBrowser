// The settings shell owns document navigation. These renderers share its AI controller.
(function (root) {
  "use strict";

  const globals = /** @type {any} */ (root);
  const library = (name, file) => globals[name] || (typeof require === "function" ? require(file) : null);
  const memorySections = Object.freeze({
    memory: "memory-overview",
    "memory-history": "memory-history",
    "memory-configure": "memory-policy",
  });

  /**
   * Use from NaruSettingsUI's mountPage callback with the shared createController instance in env.ctrl.
   * Context awareness belongs to its protected document and is routed by NaruSettingsUI.
   */
  async function mountPage(route, context, env) {
    const { doc, signal, own } = context;
    const { pageId, tabId } = route;
    const plugins = pageId === "plugins";
    if (signal.aborted || route.kind === "compat" || (!plugins && !Object.hasOwn(memorySections, pageId))) return;

    const { ctrl, onOpenConversation } = env;
    const win = env.win || doc.defaultView || globals;
    const ui = library("NaruSettingsUI", "./settings-ui.js");
    const opts = { settings: true, win, ui, signal, own, onOpenConversation };
    const skillsTab = plugins && tabId !== "mcp";

    const section = context.section(skillsTab ? "skill-list" : plugins ? "mcp-list" : memorySections[pageId]);
    const status = doc.createElement("p");
    status.className = "muted";
    status.setAttribute("role", "status");
    status.textContent = "불러오는 중입니다.";
    section.appendChild(status);

    /** @typedef {{el: HTMLElement, render: (snap: any) => void, extra?: HTMLElement, setShown?: (shown: boolean) => void}} KnowledgeView */
    /** @type {KnowledgeView | undefined} */
    let view;
    if (plugins && !skillsTab) {
      const { mcpView } = await import("./ai/mcp.js");
      if (signal.aborted) return;
      view = mcpView(doc, ctrl, opts);
    } else if (!plugins) {
      const { memoryHistoryView, memoryPolicyView, memoryView } = await import("./ai/memory.js");
      if (signal.aborted) return;
      if (pageId === "memory") view = memoryView(doc, ctrl, opts);
      else if (pageId === "memory-history") view = memoryHistoryView(doc, ctrl, opts);
      else {
        const { ROW_BY_ID } = library("NaruSettingsCatalog", "./settings-catalog.js");
        view = memoryPolicyView(doc, ctrl, {
          ...opts, rows: ROW_BY_ID, separateEpisodicConsent: env.isAvailable?.("separateEpisodicConsent") !== false,
        });
      }
    }
    const content = doc.createElement("div");
    section.appendChild(content);
    if (view) {
      content.appendChild(view.el);
      if (view.extra) section.appendChild(view.extra);
    }
    function render(snap) {
      if (signal.aborted) return;
      const failed = snap.connection === "offline";
      // Select the backing store once per route mount, after the host delivers its first state.
      if (skillsTab && !view && snap.loaded && snap.connection === "online") {
        view = /** @type {KnowledgeView} */ (snap.ai.agent_settings
          ? library("NaruSkillsPage", "./skills-page.js").create(doc, ctrl, { ...opts, setWide: context.setWide })
          : library("NaruAiView", "./ai-view.js").skillsView(doc, ctrl, opts));
        content.appendChild(view.el);
      }
      status.hidden = Boolean(view && snap.loaded && !failed);
      status.className = failed ? "notice is-error" : "muted";
      status.textContent = failed ? "설정을 불러오지 못했습니다." : "불러오는 중입니다.";
      content.hidden = !view || !snap.loaded;
      content.inert = failed;
      if (snap.loaded && (!skillsTab || !failed)) view?.render(snap);
      view?.setShown?.(!failed);
    }
    own(ctrl.onChange(render));
    render(ctrl.snapshot());
  }

  const api = Object.freeze({ mountPage });
  if (typeof module === "object" && module.exports) module.exports = api;
  else globals.NaruSettingsKnowledge = api;
})(globalThis);
