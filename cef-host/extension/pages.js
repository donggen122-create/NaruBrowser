// Page builders for the Naru extension. Each page script calls NaruPages.boot("<name>").
// `env` = { doc, win, chrome, api } so tests can supply fakes.
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);
  const V = r.NaruAiView || (typeof require === "function" ? require("./ai-view.js") : null);
  const { h } = V;
  // The frame of the conversation page (shell-frame.js); only conversation.html loads it.
  const toolsApi = () => r.NaruComposerTools || (typeof require === "function" ? require("./composer-tools.js") : null);
  const sideChatApi = () => r.NaruSideChat || (typeof require === "function" ? require("./side-chat.js") : null);
  const frameApi = () => r.NaruShellFrame || (typeof require === "function" ? require("./shell-frame.js") : null);

  // New-tab preferences in the profile-local extension storage (chrome.storage.local, "storage" is already a
  // permission). Unknown, corrupt or unreadable values fall back to Search and four cards.
  const PREF_MODE_KEY = "naru.newtab.defaultMode";
  const PREF_COUNT_KEY = "naru.newtab.recentCount";
  const PREF_COUNTS = [0, 2, 4, 8];
  const normalizeMode = (value) => (value === "ask" ? "ask" : "search");
  const normalizeCount = (value) => (PREF_COUNTS.includes(value) ? value : 4);
  const storageArea = (env) => { try { return env.chrome?.storage?.local || null; } catch { return null; } };
  async function readNewtabPrefs(env) {
    const area = storageArea(env);
    try {
      const got = (area && (await area.get([PREF_MODE_KEY, PREF_COUNT_KEY]))) || {};
      return { mode: normalizeMode(got[PREF_MODE_KEY]), count: normalizeCount(got[PREF_COUNT_KEY]) };
    } catch { return { mode: "search", count: 4 }; }
  }
  // Calls `fn(changes)` for changes of the two keys made anywhere in the profile; false when storage has no event.
  function watchNewtabPrefs(env, fn) {
    try {
      const event = env.chrome?.storage?.onChanged;
      if (!event || typeof event.addListener !== "function") return false;
      event.addListener((changes, area) => { if (area && area !== "local") return; if (changes && (PREF_MODE_KEY in changes || PREF_COUNT_KEY in changes)) fn(changes); });
      return true;
    } catch { return false; }
  }

  // ai.panel: what the side panel does when the user activates another tab of its window, kept in the same profile
  // storage. "keep" (the default; also for unknown, corrupt or unreadable values): the panel keeps its conversation.
  // "new": each tab gets its own panel conversation, a fresh unsaved 곁대화 the first time (side-chat.js createTabFollower).
  const PANEL_TAB_KEY = "naru.panel.tabChange";
  const normalizePanelTab = (value) => (value === "new" ? "new" : "keep");
  async function readPanelTabPref(env) {
    const area = storageArea(env);
    try { return normalizePanelTab(((area && (await area.get([PANEL_TAB_KEY]))) || {})[PANEL_TAB_KEY]); } catch { return "keep"; }
  }
  // Calls `fn(value)` when the preference changes anywhere in the profile.
  function watchPanelTabPref(env, fn) {
    try {
      const event = env.chrome?.storage?.onChanged;
      if (!event || typeof event.addListener !== "function") return;
      event.addListener((changes, area) => { if ((!area || area === "local") && changes && PANEL_TAB_KEY in changes) fn(normalizePanelTab(changes[PANEL_TAB_KEY].newValue)); });
    } catch { /* no storage events here */ }
  }

  function pageUrl(env, path) { return env.chrome.runtime.getURL(path); }

  async function openInNewTab(env, path) {
    let chromeErr = null;
    if (env.chrome?.tabs?.create) {
      try {
        await env.chrome.tabs.create({ url: pageUrl(env, path) });
        return;
      } catch (err) {
        chromeErr = err;
      }
    }
    if (typeof env.api === "function") {
      const reply = await env.api("POST", "/v1/frame", { action: "open_naru_page", page: path }).catch(() => null);
      if (reply && (reply.ok || (reply.json && reply.json.ok))) return;
    }
    if (chromeErr) throw chromeErr;
  }

  // Replaces the current tab's page (falls back to plain navigation outside a tab).
  async function navigateHere(env, path) {
    try {
      const tab = await env.chrome.tabs.getCurrent();
      if (tab && typeof tab.id === "number") {
        await env.chrome.tabs.update(tab.id, { url: pageUrl(env, path) });
        return;
      }
    } catch { /* fall through */ }
    env.win.location.href = path;
  }

  async function openSidePanel(env) {
    if (typeof env.api === "function") {
      const reply = await env.api("POST", "/v1/frame", { action: "set_sidepanel_open", open: true }).catch(() => null);
      if (reply && (reply.ok === true || (reply.json && reply.json.ok === true))) return;
    }
    if (env.chrome?.sidePanel?.open && env.chrome?.windows?.getCurrent) {
      const current = await env.chrome.windows.getCurrent();
      await env.chrome.sidePanel.open({ windowId: current.id });
    }
  }

  // Older builds used a shared slot for Ask. It has no reliable tab or conversation owner.
  const DRAFT_KEY = "naru.ask-draft";
  function discardLegacyAskDraft(env) {
    try { env.win.localStorage.removeItem(DRAFT_KEY); } catch { /* no local storage */ }
  }

  function conversationDraftStorage(env) {
    // The worker derives the tab from the browser. New tabs may only stage into a fresh conversation.
    if (!env.chrome.storage?.session || typeof env.chrome.runtime?.sendMessage !== "function") return null;
    const documentNonce = newDraftNonce(env);
    if (!documentNonce) return null;
    let revision = 0;
    const version = () => `${documentNonce}:${++revision}`;
    const request = (action, fields) => workerReply(env, { type: "naru:conversation-drafts", action, ...fields });
    return {
      load: async () => (await request("load"))?.drafts,
      version,
      stage: (owner, text) => request("stage", { owner, text, version: version() }),
      edit: (owner, draft) => request("edit", { owner, text: draft?.text || "", version: draft?.version }),
      async begin(owner, draft) {
        const token = newDraftNonce(env);
        return token && (await request("begin", { owner, version: draft.version, token }))?.ok ? token : "";
      },
      end(owner, draft, token, accepted) {
        if (token) return request(accepted ? "accepted" : "failed", { owner, text: accepted ? undefined : draft.text, token });
        if (accepted) return request("forget", { owner, version: draft.version });
      },
      move: (owner, destination, draft) => request("move", { owner, destination, version: draft.version }),
    };
  }

  // The conversation page and the side panel also answer the searches of the browsing history a run waits for
  // (history-bridge.js; the service worker does it too, for the runs nobody watches).
  const historyBridgeApi = () => r.NaruHistoryBridge || (typeof require === "function" ? require("./history-bridge.js") : null);

  // A page that listens only while it is displayed (the new tab): the subscription starts when the
  // document is visible, its pending state read is cancelled on hide/pagehide, and the latest snapshot
  // comes back on visibilitychange/pageshow (also from the back-forward cache). The controller keeps its
  // last state, so the draft and the view stay as they were; commands are never cancelled.
  function listenWhileShown(env, ctrl) {
    const { doc, win } = env;
    const shown = () => !doc.visibilityState || doc.visibilityState === "visible";
    const sync = () => { if (shown()) ctrl.start(); else ctrl.stop(); };
    if (typeof doc.addEventListener === "function") doc.addEventListener("visibilitychange", sync);
    if (win && typeof win.addEventListener === "function") {
      win.addEventListener("pagehide", () => ctrl.stop());
      win.addEventListener("pageshow", sync);
    }
    sync();
  }

  function start(env, answersHistory = false, observeState, autoStart = true) {
    const bridgeApi = answersHistory ? historyBridgeApi() : null;
    const bridge = bridgeApi && env.api ? bridgeApi.createHistoryBridge({ chrome: env.chrome, api: env.api }) : null;
    const ctrl = V.createController({ api: env.api, onState: bridge ? bridge.onState : observeState });
    if (autoStart) ctrl.start();
    return ctrl;
  }

  // The composer opens the settings at a section: "access" (the "전역 설정" of its permission menu) or the accounts.
  const composerSettings = (env) => (name) => openInNewTab(env, "settings.html#" + (name === "access" ? "access" : "accounts"));
  // In the new runtime the model is chosen in the composer (docs/CEF_UI_OVERHAUL.md 6.1): the provider and model
  // selects (the header of the conversation page, the top of the side panel) are not shown. In the old runtime
  // they stay. Hidden until the first state says which it is.
  const pickerGate = (picker) => ({ render(snap) { picker.el.hidden = !snap.loaded || V.usesNewRuntime(snap.ai); } });

  // One section of the settings page: its title, then what the section holds. Only the chosen one is shown.
  const section = (doc, title, body, id) => h(doc, "section", { cls: "settings-section", attrs: id ? { id } : {} }, [h(doc, "h2", { cls: "settings-title", text: title }), ...body]);

  // ---- 0.8 import status ---------------------------------------------------------------

  const IMPORT_DISMISS_KEY = "naru.import-notice-dismissed";
  const num = (v) => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null);

  // Status only: `peek=1` keeps the host from handing the job out (that is the service worker's call).
  async function loadImportStatus(env, signal) {
    if (typeof env.api !== "function") return null;
    try {
      const reply = await env.api("GET", "/v1/import?peek=1", undefined, signal);
      const json = reply && reply.json;
      return json && typeof json === "object" && typeof json.status === "string" ? json : null;
    } catch { return null; }
  }

  // Reads the summary tolerantly; fields the host does not send are simply left out.
  function readImportSummary(summary) {
    const s = summary && typeof summary === "object" ? summary : {};
    // Host shape (src/import_v08.rs): created{tabs,groups,bookmarks,history}
    // once done, staged{…} before; AI counts under ai{conversations,projects};
    // not_migrated{extensions[{name,path}], search_engine{id,name}}.
    const src = [s.created, s.counts, s.imported, s.staged].find((x) => x && typeof x === "object") || s;
    const ai = s.ai && typeof s.ai === "object" ? s.ai : {};
    const counts = {};
    for (const key of ["tabs", "groups", "bookmarks", "history", "conversations", "projects"]) {
      const n = num(src[key] !== undefined ? src[key] : ai[key]);
      if (n !== null) counts[key] = n;
    }
    const notMigrated = s.not_migrated && typeof s.not_migrated === "object" ? s.not_migrated : {};
    const skipped = [];
    if (s.skipped && typeof s.skipped === "object") {
      for (const [key, value] of Object.entries(s.skipped)) { const n = num(value); if (n !== null && n > 0) skipped.push([key, n]); }
    } else if (num(s.skipped) !== null && s.skipped > 0) skipped.push(["", s.skipped]);
    const extensions = [notMigrated.extensions, s.unpacked_extensions, s.skipped_extensions, s.extensions].find(Array.isArray) || [];
    const extList = extensions.map((e) => (e && typeof e === "object" ? { name: String(e.name || ""), path: String(e.path || "") } : { name: String(e), path: "" }));
    const engine = notMigrated.search_engine !== undefined ? notMigrated.search_engine : s.search_engine;
    const searchEngine = engine === undefined || engine === null || engine === ""
      ? ""
      : typeof engine === "string" ? engine : String(engine.name || engine.id || "");
    const errors = Array.isArray(s.errors) ? s.errors.map(String) : [];
    const reason = typeof s.reason === "string" ? s.reason : (typeof s.error === "string" ? s.error : "");
    return { counts, skipped, extensions: extList, searchEngine, errors, reason };
  }

  const IMPORT_STATUS_TEXT = {
    none: "0.8에서 가져온 기록이 없습니다.",
    staged: "가져올 준비가 되었습니다. 곧 시작합니다.",
    claimed: "가져오는 중입니다.",
    done: "0.8에서 가져오기를 마쳤습니다.",
    done_with_errors: "0.8에서 가져왔지만 일부 항목에서 오류가 있었습니다.",
    failed: "0.8에서 가져오지 못했습니다.",
  };
  const COUNT_LABELS = [["tabs", "탭"], ["groups", "탭 그룹"], ["bookmarks", "북마크"], ["history", "방문 기록"], ["conversations", "대화"], ["projects", "프로젝트"]];

  function importNoticeText(counts) {
    const parts = [["tabs", "탭"], ["bookmarks", "북마크"], ["history", "방문 기록"], ["conversations", "대화"]]
      .map(([key, label]) => `${label} ${counts[key] || 0}개`);
    return `0.8에서 ${parts.join(", ")}를 가져왔습니다.`;
  }

  function importSection(env, { signal, navigate }) {
    const { doc } = env;
    const body = h(doc, "div", { attrs: { "data-role": "import-body" } });
    const refresh = h(doc, "button", { cls: "small-button", text: "새로 고침", attrs: { type: "button", "data-role": "import-refresh" }, on: { click: () => load() } });
    const el = section(doc, "0.8에서 가져오기", [body, h(doc, "div", { cls: "row-actions" }, [refresh])], "import");
    const list = (items) => h(doc, "ul", {}, items.map((t) => h(doc, "li", { text: t })));
    function render(json) {
      while (body.children.length) body.removeChild(body.children[0]);
      if (!json) {
        body.appendChild(h(doc, "p", { cls: "muted", text: "가져오기 상태를 확인하지 못했습니다.", attrs: { "data-role": "import-status" } }));
        return;
      }
      const info = readImportSummary(json.summary);
      body.appendChild(h(doc, "p", { text: IMPORT_STATUS_TEXT[json.status] || `상태: ${json.status}`, attrs: { "data-role": "import-status" } }));
      if (json.status === "failed" && info.reason) body.appendChild(h(doc, "p", { cls: "notice is-error", text: info.reason, attrs: { "data-role": "import-reason" } }));
      const counted = COUNT_LABELS.filter(([key]) => key in info.counts).map(([key, label]) => `${label} ${info.counts[key]}개`);
      if (counted.length) body.appendChild(h(doc, "div", { attrs: { "data-role": "import-counts" } }, [h(doc, "h3", { text: "가져온 것" }), list(counted)]));
      if (info.skipped.length) body.appendChild(h(doc, "div", { attrs: { "data-role": "import-skipped" } }, [h(doc, "h3", { text: "건너뛴 것" }), list(info.skipped.map(([key, n]) => { const label = (COUNT_LABELS.find(([k]) => k === key) || [])[1] || key; return `${label ? `${label} ` : ""}${n}개`; }))]));
      if (info.errors.length) body.appendChild(h(doc, "div", { attrs: { "data-role": "import-errors" } }, [h(doc, "h3", { text: "오류" }), list(info.errors)]));
      const unmoved = [];
      for (const e of info.extensions) unmoved.push(`압축 해제 확장: ${e.name}${e.path ? ` (${e.path})` : ""}`);
      if (info.searchEngine) unmoved.push(`0.8 검색 엔진 설정: ${info.searchEngine}`);
      unmoved.push("쿠키와 사이트 로그인은 옮기지 않았습니다. 사이트에 다시 로그인해 주세요.");
      unmoved.push("방문 기록의 원래 방문 시각은 남지 않고, 가져온 시각으로 기록됩니다.");
      body.appendChild(h(doc, "div", { attrs: { "data-role": "import-unmoved" } }, [h(doc, "h3", { text: "옮기지 않은 것" }), list(unmoved)]));
      if (info.searchEngine) {
        body.appendChild(h(doc, "button", { cls: "small-button", text: "현재 프로필의 기본 검색 엔진 선택",
          attrs: { type: "button", "data-role": "import-choose-search" },
          on: { click(event) {
            if (!event.isTrusted || signal.aborted) return;
            return navigate({ pageId: "general", sectionId: "preferences", rowId: "default-search-engine" });
          } } }));
      }
    }
    let pending = 0;
    async function load() {
      if (signal.aborted) return;
      const request = ++pending;
      const result = await loadImportStatus(env, signal);
      if (!signal.aborted && request === pending) render(result);
    }
    void load();
    return { el };
  }

  function importNotice(env) {
    const { doc } = env;
    const text = h(doc, "span", { attrs: { "data-role": "import-notice-text" } });
    const more = h(doc, "button", { cls: "plain-button", text: "자세히", attrs: { type: "button", "data-role": "import-notice-more" }, on: { click: () => openInNewTab(env, "settings.html#import") } });
    const close = h(doc, "button", { cls: "plain-button", text: "닫기", attrs: { type: "button", "data-role": "import-notice-close" }, on: {
      click: () => {
        try { env.win.localStorage.setItem(IMPORT_DISMISS_KEY, "1"); } catch { /* ignore */ }
        el.hidden = true;
      },
    } });
    const el = h(doc, "div", { cls: "notice", attrs: { role: "status", "data-role": "import-notice" } }, [text, more, close]);
    el.hidden = true;
    const ready = (async () => {
      try { if (env.win.localStorage.getItem(IMPORT_DISMISS_KEY)) return; } catch { /* show anyway */ }
      let json = await loadImportStatus(env);
      // The first new tab usually opens while the import is still running:
      // look again for a while instead of missing the result.
      for (let tries = 0; json && (json.status === "staged" || json.status === "claimed") && tries < 30; tries += 1) {
        await new Promise((resolve) => (env.win.setTimeout || setTimeout)(resolve, 2000));
        json = await loadImportStatus(env);
      }
      if (!json || (json.status !== "done" && json.status !== "done_with_errors")) return;
      text.textContent = importNoticeText(readImportSummary(json.summary).counts);
      el.hidden = false;
    })();
    return { el, ready };
  }

  // ---- move of the conversations into the new structure (docs/CEF_CUTOVER.md 3.4, 3.5) ------------

  const MIGRATION_DISMISS_KEY = "naru.migration-notice-dismissed";

  // The one line of the new tab after a run: how many conversations moved and how many did not.
  function migrationNoticeText(migration) {
    const failed = migration.failed.length;
    return failed > 0 ? `대화 ${migration.migrated}개를 옮겼고 ${failed}개는 옮기지 못했습니다.` : `대화 ${migration.migrated}개를 새 구조로 옮겼습니다.`;
  }

  function migrationNotice(env, ctrl) {
    const { doc } = env;
    const text = h(doc, "span", { attrs: { "data-role": "migration-notice-text" } });
    const more = h(doc, "button", { cls: "plain-button", text: "자세히", attrs: { type: "button", "data-role": "migration-notice-more" }, on: { click: () => openInNewTab(env, "settings.html#migration") } });
    const close = h(doc, "button", { cls: "plain-button", text: "닫기", attrs: { type: "button", "data-role": "migration-notice-close" }, on: {
      click: () => {
        const { migration } = ctrl.snapshot().ai;
        try { if (migration) env.win.localStorage.setItem(MIGRATION_DISMISS_KEY, migrationNoticeText(migration)); } catch { /* ignore */ }
        el.hidden = true;
      },
    } });
    const el = h(doc, "div", { cls: "notice", attrs: { role: "status", "data-role": "migration-notice" } }, [text, more, close]);
    el.hidden = true;
    return {
      el,
      render(snap) {
        const { migration } = snap.ai;
        const done = snap.loaded && !!migration && (migration.status === "done" || migration.status === "done_with_errors");
        if (!done) { el.hidden = true; return; }
        const line = migrationNoticeText(migration);
        let dismissed = false;
        try { dismissed = env.win.localStorage.getItem(MIGRATION_DISMISS_KEY) === line; } catch { /* show anyway */ }
        if (text.textContent !== line) text.textContent = line;
        el.hidden = dismissed;
      },
    };
  }

  // The settings section "대화 옮기기": counts, the conversations that could not be moved (each with a retry), one
  // button for all that are left, the backup file, and the messages that waited in the old queue.
  function migrationSection(env, ctrl, signal) {
    const { doc } = env;
    const counts = h(doc, "p", { attrs: { "data-role": "migration-counts" } });
    const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "migration-message" } });
    message.hidden = true;
    const failedBox = h(doc, "div", { attrs: { "data-role": "migration-failed" } });
    const run = h(doc, "button", { cls: "ui-button ui-button--outline", text: "남은 대화 모두 옮기기", attrs: { type: "button", "data-role": "migration-run" } });
    const backup = h(doc, "p", { cls: "muted", attrs: { "data-role": "migration-backup" } });
    const queueBox = h(doc, "div", { attrs: { "data-role": "migration-queue" } });
    const el = section(doc, "대화 옮기기", [counts, message, failedBox, h(doc, "div", { cls: "row-actions" }, [run]), backup, queueBox], "migration");
    el.setAttribute("data-role", "migration-section");
    let signature = "";
    async function retry(id) {
      if (signal.aborted || V.migrationRunning(ctrl.snapshot().ai)) return;
      message.hidden = true;
      const reply = await ctrl.send(id ? { type: "ai_migration_retry", id } : { type: "ai_migration_retry" });
      if (!signal.aborted && (!reply || !reply.ok)) { message.textContent = (reply && reply.error) || "대화를 옮기지 못했습니다."; message.hidden = false; }
    }
    run.addEventListener("click", () => { if (!run.disabled) return retry(null); });
    function render(snap) {
      const { ai } = snap;
      const migration = ai.migration || { status: "none", done: 0, total: 0, migrated: 0, failed: [], queue_items: [], backup: null };
      const running = V.migrationRunning(ai);
      const left = ai.workspace.conversations.filter((item) => V.oldShapeConversation(ai, item)).length;
      run.disabled = running || left === 0;
      const next = JSON.stringify([migration, left, running]);
      if (next === signature) return;
      signature = next;
      counts.textContent = running
        ? `옮기는 중입니다 (${migration.done}/${migration.total})`
        : `옮긴 대화 ${migration.migrated}개, 옮기지 못한 대화 ${migration.failed.length}개`;
      while (failedBox.children.length) failedBox.removeChild(failedBox.children[0]);
      if (migration.failed.length) {
        failedBox.appendChild(h(doc, "h3", { text: "옮기지 못한 대화" }));
        failedBox.appendChild(h(doc, "ul", { cls: "migration-list" }, migration.failed.map((item) => {
          const again = h(doc, "button", { cls: "ui-button ui-button--outline ui-button--sm", text: "다시 시도", attrs: { type: "button", "data-role": "migration-retry" }, on: { click: () => retry(item.id) } });
          again.disabled = running;
          return h(doc, "li", { cls: "migration-row", attrs: { "data-id": item.id } }, [
            h(doc, "strong", { text: item.title || "제목 없음" }),
            h(doc, "span", { cls: "muted", text: item.reason, attrs: { dir: "auto", "data-role": "migration-reason" } }),
            again,
          ]);
        })));
      }
      backup.hidden = !migration.backup;
      backup.textContent = migration.backup ? `백업 파일: ${migration.backup}` : "";
      while (queueBox.children.length) queueBox.removeChild(queueBox.children[0]);
      if (migration.queue_items.length) {
        queueBox.appendChild(h(doc, "h3", { text: "옛 대기열에 남아 있던 메시지" }));
        queueBox.appendChild(h(doc, "p", { cls: "muted", text: "새 구조로는 옮기지 않았습니다. 필요하면 복사해서 다시 보내세요." }));
        queueBox.appendChild(h(doc, "ul", { cls: "migration-list" }, migration.queue_items.map((item) => h(doc, "li", { attrs: { "data-conversation-id": item.conversation_id } }, [
          h(doc, "strong", { text: item.title || "제목 없음" }),
          h(doc, "p", { cls: "migration-prompt", text: item.prompt, attrs: { dir: "auto", "data-role": "migration-queue-prompt" } }),
        ]))));
      }
    }
    return { el, render };
  }

  // ---- tasks link / page ---------------------------------------------------------------

  // "작업" entry for the menus; the marker shows while an approval waits.
  function tasksLink(env, kind) {
    const { doc } = env;
    const marker = h(doc, "span", { cls: "ui-badge ui-badge--warn tasks-marker", text: "승인 대기", attrs: { "data-role": "tasks-attention" } });
    marker.hidden = true;
    const label = h(doc, "span", { text: "작업" });
    let el;
    if (kind === "anchor") {
      el = h(doc, "a", { cls: "ui-row", attrs: { href: "tasks.html", "data-role": "open-tasks" } }, [label, marker]);
    } else {
      const go = kind === "here" ? () => navigateHere(env, "tasks.html") : () => openInNewTab(env, "tasks.html");
      el = h(doc, "button", { cls: kind === "here" ? "ui-button ui-button--sm start-link" : "small-button", attrs: { type: "button", "data-role": "open-tasks" }, on: { click: go } }, [...(kind === "here" ? [toolsApi().icon(doc, "list", 16)] : []), label, marker]);
    }
    return { el, render: (snap) => { marker.hidden = !snap.ai.tasks.attention.approval; } };
  }

  // Shows the conversation page: an open tab of it is brought forward, otherwise this tab goes there.
  // New pages get the target in a one-time fragment. Open tabs receive it without reloading and keep their draft.
  const SOURCE_ROUTES = {
    memory: { message: "naru:memory-source-open", sender: "settings.html", fragment: /^#naru-memory-source=(\d{1,16})\.(\d{1,16})\.(.{1,300})$/ },
    search: { message: "naru:search-match-open", sender: "tasks.html", fragment: /^#naru-search-match=(\d{1,16})\.(\d{1,16})\.(user|assistant)\.(.{1,300})$/ },
  };
  const validSourceTarget = (target) => !!target && typeof target.conversationId === "string" && target.conversationId !== "" &&
    Number.isSafeInteger(target.rowId) && target.rowId >= 0 && Number.isSafeInteger(target.at) && target.at >= 0;
  const validSearchTarget = (target) => validSourceTarget(target) && (target.role === "user" || target.role === "assistant");

  async function showConversationPage(env, target, signal) {
    const isSearch = target?.kind === "search";
    const wanted = (isSearch ? validSearchTarget(target) : validSourceTarget(target)) ? target : null;
    const route = isSearch ? SOURCE_ROUTES.search : SOURCE_ROUTES.memory;
    const path = wanted ? (isSearch
      ? `conversation.html#naru-search-match=${wanted.rowId}.${wanted.at}.${wanted.role}.${encodeURIComponent(wanted.conversationId)}`
      : `conversation.html#naru-memory-source=${wanted.rowId}.${wanted.at}.${encodeURIComponent(wanted.conversationId)}`) : "conversation.html";
    try {
      const base = pageUrl(env, "conversation.html");
      const tabs = await env.chrome.tabs.query({ url: base });
      if (signal?.aborted) return;
      const existing = tabs.find((tab) => !tab.discarded && tab.status === "complete") || tabs[0];
      if (existing && typeof existing.id === "number") {
        await env.chrome.tabs.update(existing.id, { active: true });
        if (signal?.aborted) return;
        if (typeof existing.windowId === "number") await env.chrome.windows.update(existing.windowId, { focused: true });
        if (wanted && !signal?.aborted) {
          try {
            const receipt = await env.chrome.runtime.sendMessage({
              type: route.message, tab_id: existing.id, conversation_id: wanted.conversationId, row_id: wanted.rowId, row_at: wanted.at,
              ...(isSearch ? { row_role: wanted.role } : {}),
            });
            if (receipt?.sourceTab === existing.id) return;
          } catch { /* a restored document may not have its listener yet */ }
          // A fragment reaches both a loading page and an open document. A
          // tab the user navigated elsewhere while we waited is left alone.
          if (signal?.aborted) return;
          const current = await env.chrome.tabs.get(existing.id);
          if (!signal?.aborted && current.active && current.url?.split("#")[0] === base) {
            await env.chrome.tabs.update(existing.id, { url: pageUrl(env, path) });
          }
        }
        return;
      }
    } catch { /* fall through */ }
    if (!signal?.aborted) await navigateHere(env, path);
  }

  // Each message type accepts only its own extension page as a sender.
  function watchTranscriptSource(env, messages) {
    const ask = (kind, conversationId, rowId, at, role) => {
      const target = { conversationId, rowId, at, ...(kind === "search" ? { kind, role } : {}) };
      if (kind === "search" ? validSearchTarget(target) : validSourceTarget(target)) messages.showTranscriptSource(target);
    };
    function consumeFragment() {
      const hash = String(env.win.location?.hash || "");
      for (const [kind, route] of Object.entries(SOURCE_ROUTES)) {
        const found = route.fragment.exec(hash);
        if (!found) continue;
        let conversationId = "";
        try { conversationId = decodeURIComponent(found.at(-1) || ""); } catch { conversationId = ""; }
        ask(kind, conversationId, Number(found[1]), Number(found[2]), found[3]);
        try { env.win.history.replaceState(null, "", String(env.win.location.href).split("#")[0]); } catch { /* only ids */ }
        break;
      }
    }
    consumeFragment();
    env.win.addEventListener?.("hashchange", consumeFragment);
    try {
      let ownTab;
      env.chrome.tabs.getCurrent().then(tab => { ownTab = tab?.id; }).catch(() => {});
      env.chrome.runtime?.onMessage?.addListener((message, sender, respond) => {
        const link = Object.entries(SOURCE_ROUTES).find(([, route]) => route.message === message?.type);
        if (!link || !sender || sender.id !== env.chrome.runtime.id || typeof sender.url !== "string" ||
            sender.url.split(/[?#]/)[0] !== env.chrome.runtime.getURL(link[1].sender)) return false;
        if (Number.isInteger(ownTab) && message.tab_id === ownTab) {
          ask(link[0], message.conversation_id, message.row_id, message.row_at, message.row_role);
          respond?.({sourceTab: ownTab});
        }
        return false;
      });
    } catch { /* no messages here */ }
  }

  function formatStart(ms) {
    if (ms === null) return "";
    try { return new Date(ms).toLocaleString("ko-KR"); } catch { return ""; }
  }

  // In an agent core (`ai.agent_settings`) the list is the conversations of the v1 runtime with the status of
  // their sessions (docs/CEF_CUTOVER.md 2.2): a row opens its conversation, and there is nothing to refresh
  // or to send again. Otherwise it is the runs of the old structure, as before.
  function tasks(env) {
    const { doc } = env;
    const ctrl = start(env);
    const bar = V.statusBar(doc);
    const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "tasks-message" } });
    message.hidden = true;
    const empty = h(doc, "p", { cls: "muted", text: "도구를 쓴 작업이 아직 없습니다.", attrs: { "data-role": "tasks-empty" } });
    const list = h(doc, "ul", { cls: "task-list", attrs: { "data-role": "tasks-list" } });
    let busy = false;
    let signature = null;
    let rowButtons = [];
    const show = (text) => { message.hidden = !text; message.textContent = text || ""; };
    // What the list of conversations shows (docs/CEF_R11_TASKS.md 3): the words looked for, the order, the status,
    // the view and how many rows. The view is remembered; the rest starts anew with the page.
    const TASK_PAGE = 30;
    const TASK_FILTERS = [
      { value: "all", label: "전체", has: () => true },
      { value: "running", label: "실행 중", has: (status) => status === "running" },
      { value: "failed", label: "실패", has: (status) => status === "errored" },
      { value: "review", label: "검토 필요", has: (status) => status === "suspended" },
      { value: "done", label: "완료", has: (status) => status === "idle" },
    ];
    const stored = (() => { try { return env.win && env.win.localStorage ? env.win.localStorage.getItem("naru.tasks.view") : null; } catch { return null; } })();
    // `routines`: the runs of routines instead of the conversations of the user; `projects`: the ids chosen (none = all).
    /** @type {{ query: string, newest: boolean, status: string, cards: boolean, shown: number, routines: boolean, projects: string[] }} */
    const looking = { query: "", newest: true, status: "all", cards: stored === "card", shown: TASK_PAGE, routines: false, projects: [] };
    let latest = null;
    const again = () => { if (latest) view.render(latest); };
    const later = (fn, ms) => (env.win && typeof env.win.setTimeout === "function" ? env.win.setTimeout(fn, ms) : setTimeout(fn, ms));
    let typing = 0;
    const search = h(doc, "input", { cls: "ui-input task-search", attrs: { type: "search", placeholder: "대화 검색", "aria-label": "대화 검색", "data-role": "tasks-search" } });
    search.addEventListener("input", () => {
      const mine = ++typing;
      later(() => { if (mine !== typing) return; looking.query = String(search.value || "").trim().toLowerCase(); looking.shown = TASK_PAGE; again(); }, 300);
    });
    const order = h(doc, "button", { cls: "small-button", attrs: { type: "button", "data-role": "tasks-order" }, on: { click: () => { looking.newest = !looking.newest; again(); } } });
    const filterButtons = TASK_FILTERS.map((item) => h(doc, "button", { cls: "ui-chip task-filter", text: item.label, attrs: { type: "button", role: "radio", "aria-checked": "false", "data-role": "tasks-filter", "data-status": item.value }, on: {
      click: () => { if (looking.status === item.value) return; looking.status = item.value; looking.shown = TASK_PAGE; again(); },
    } }));
    const filters = h(doc, "div", { cls: "task-filters", attrs: { role: "radiogroup", "aria-label": "상태", "data-role": "tasks-filters" } }, filterButtons);
    const shape = h(doc, "button", { cls: "small-button", attrs: { type: "button", "data-role": "tasks-view" }, on: { click: () => {
      looking.cards = !looking.cards;
      try { if (env.win && env.win.localStorage) env.win.localStorage.setItem("naru.tasks.view", looking.cards ? "card" : "list"); } catch { /* not remembered */ }
      again();
    } } });
    // The runs of routines are kept out of the list; this switch shows them instead (docs/CEF_R11_TASKS.md 3).
    const routineRuns = h(doc, "button", { cls: "ui-chip task-filter", text: "루틴 실행", attrs: { type: "button", "aria-pressed": "false", "data-role": "tasks-routines" }, on: {
      click: () => { looking.routines = !looking.routines; looking.shown = TASK_PAGE; again(); },
    } });
    routineRuns.hidden = true;
    // One switch for each project; none pressed shows every conversation.
    const projectChips = h(doc, "div", { cls: "task-filters", attrs: { role: "group", "aria-label": "프로젝트", "data-role": "tasks-projects" } });
    projectChips.hidden = true;
    let projectKey = null;
    function paintProjects(projects) {
      const known = projects.map((project) => project.id);
      looking.projects = looking.projects.filter((id) => known.includes(id));
      const key = JSON.stringify([projects.map((project) => [project.id, project.name]), looking.projects]);
      projectChips.hidden = projects.length === 0;
      if (key === projectKey) return;
      projectKey = key;
      while (projectChips.children.length) projectChips.removeChild(projectChips.children[0]);
      for (const project of projects) {
        const on = looking.projects.includes(project.id);
        projectChips.appendChild(h(doc, "button", { cls: "ui-chip task-filter", text: strOf(project.name) || "이름 없는 프로젝트", attrs: { type: "button", dir: "auto", "aria-pressed": String(on), "data-role": "tasks-project", "data-project": project.id }, on: {
          click: () => { looking.projects = on ? looking.projects.filter((id) => id !== project.id) : [...looking.projects, project.id]; looking.shown = TASK_PAGE; again(); },
        } }));
      }
    }
    // Optional search in the text of the conversations (task-transcript-search.js): closed until the user opens it, reads
    // nothing until they submit, and opens a result through the same callback as a row of the list.
    const transcriptMod = r.NaruTaskTranscriptSearch || (typeof require === "function" ? require("./task-transcript-search.js") : null);
    const transcript = transcriptMod ? transcriptMod.createSearch(doc, ctrl, {
      win: env.win,
      snapshot: () => latest || ctrl.snapshot(),
      projects: () => looking.projects,
      open: (id, source) => run({ type: "ai_select_conversation", id }, true, source ? { conversationId: id, kind: "search", ...source } : null),
    }) : null;
    const tools = h(doc, "div", { cls: "task-tools", attrs: { "data-role": "tasks-tools" } }, [search, filters, routineRuns, h(doc, "div", { cls: "row-actions" }, [order, shape, ...(transcript ? [transcript.toggle] : [])]), projectChips]);
    const more = h(doc, "button", { cls: "small-button task-more", text: "더 보기", attrs: { type: "button", "data-role": "tasks-more" }, on: { click: () => { looking.shown += TASK_PAGE; again(); } } });
    more.hidden = true;
    let history = null;
    const historyTitle = h(doc, "strong");
    const historyStatus = h(doc, "p", { cls: "muted", attrs: { role: "status", "data-role": "task-history-status" } });
    const historyList = h(doc, "ul", { cls: "task-list", attrs: { "data-role": "task-history-runs" } });
    const historyNext = h(doc, "button", { cls: "small-button", text: "더 보기", attrs: { type: "button", "data-role": "task-history-more" }, on: { click: () => loadHistory(history) } });
    const historyClose = h(doc, "button", { cls: "small-button", text: "닫기", attrs: { type: "button", "data-role": "task-history-close" }, on: { click: () => closeHistory(true) } });
    const historyPanel = h(doc, "section", { cls: "task-transcript", attrs: { id: "task-migrated-history", "aria-label": "이관된 브라우저 작업 기록", "data-role": "task-history" } }, [
      h(doc, "div", { cls: "task-transcript-head" }, [historyTitle, historyClose]), historyStatus, historyList, historyNext,
    ]);
    historyPanel.hidden = true;

    function closeHistory(focus) {
      const trigger = history?.trigger;
      history = null;
      historyPanel.hidden = true;
      while (historyList.children.length) historyList.removeChild(historyList.children[0]);
      trigger?.setAttribute("aria-expanded", "false");
      if (focus) trigger?.focus();
    }

    function historyRun(run) {
      const decisions = { allow_once: "한 번 허용", allow_run: "이번 실행 동안 허용", allow_site: "이 사이트에서 항상 허용", allow_rule: "사이트 규칙으로 허용", deny: "거절", deny_rule: "사이트 규칙으로 거절", expired: "승인 만료" };
      const results = { ok: "성공", error: "오류", denied: "실행 거절", cancelled: "취소" };
      const effects = { none: "변경 없음", applied: "변경 적용", unknown: "변경 여부 확인 불가" };
      const tools = { list_tabs: "탭 목록", inspect_tab: "탭 읽기", open_tab: "탭 열기", navigate: "페이지 이동", click: "클릭", fill: "입력", scroll: "스크롤" };
      const label = (map, key) => Object.hasOwn(map, key) ? map[key] : "알 수 없음";
      const calls = run.calls.map((call) => {
        const fields = [label(tools, call.tool)];
        if (call.decision) fields.push(label(decisions, call.decision));
        else if (call.approval_requested && !call.approval_expired) fields.push("승인 요청");
        if (call.approval_expired) fields.push("복구 시 승인 만료");
        if (call.result) {
          fields.push(label(results, call.result.status), label(effects, call.result.effect));
          if (call.result.error_code) fields.push(call.result.error_code);
        } else {
          fields.push(call.effect_uncertain ? "변경 여부 확인 불가" : "결과 기록 없음");
        }
        return h(doc, "li", { text: fields.join(" · "), attrs: { "data-role": "task-history-call" } });
      });
      return h(doc, "li", { cls: "routine-row task-row", attrs: { "data-role": "task-history-run", "data-run-id": run.run_id } }, [
        h(doc, "p", { text: `${formatStart(run.started_at_ms)} · ${label(V.TASK_STATUS, run.status)}` }),
        ...(calls.length ? [h(doc, "ul", { cls: "routine-history" }, calls)] : [h(doc, "p", { cls: "muted", text: "도구 호출 기록 없음" })]),
      ]);
    }

    async function loadHistory(detail) {
      if (!detail || detail.loading) return;
      detail.loading = true;
      historyNext.hidden = true;
      historyStatus.textContent = "기록을 읽는 중입니다.";
      const reply = await ctrl.query({ type: "ai_task_migrated_history", conversation_id: detail.id, after: detail.next });
      if (history !== detail) return;
      detail.loading = false;
      if (!reply.ok || !reply.history || !Array.isArray(reply.history.runs)) {
        historyStatus.textContent = reply.error || "이관된 브라우저 작업 기록을 읽지 못했습니다.";
        historyNext.textContent = "다시 읽기";
        historyNext.hidden = false;
        return;
      }
      for (const run of reply.history.runs) historyList.appendChild(historyRun(run));
      detail.next = reply.history.next;
      if (Number.isSafeInteger(reply.history.unreadable) && reply.history.unreadable > 0) detail.unreadable += reply.history.unreadable;
      historyNext.textContent = "더 보기";
      historyNext.hidden = !Number.isSafeInteger(detail.next);
      historyStatus.textContent = detail.unreadable ? `브라우저 실행 기록 ${detail.unreadable}개를 읽지 못했습니다.` : historyList.children.length ? "" : historyNext.hidden ? "이관된 브라우저 작업 기록이 없습니다." : "이 구간에 브라우저 작업 기록이 없습니다.";
    }

    function openHistory(item, trigger) {
      closeHistory(false);
      history = { id: item.conversation_id, trigger, next: null, loading: false, unreadable: 0 };
      historyTitle.textContent = `${item.title || "(제목 없음)"} · 이관된 브라우저 작업 기록`;
      historyPanel.hidden = false;
      trigger.setAttribute("aria-expanded", "true");
      historyClose.focus();
      return loadHistory(history);
    }

    async function run(command, open, source) {
      if (busy) return;
      busy = true;
      show("");
      paint();
      try {
        const reply = await ctrl.send(command);
        if (!reply.ok) { show(reply.error || "처리하지 못했습니다."); return; }
        if (open) await showConversationPage(env, source);
      } catch (error) {
        show(`처리하지 못했습니다: ${error.message}`);
      } finally {
        busy = false;
        paint();
      }
    }
    const refresh = h(doc, "button", { cls: "small-button", text: "새로 고침", attrs: { type: "button", "data-role": "tasks-refresh" }, on: { click: () => run({ type: "ai_tasks_refresh" }, false) } });
    function paint() {
      refresh.disabled = busy;
      for (const button of rowButtons) button.disabled = busy;
    }
    function row(item) {
      const open = h(doc, "button", { cls: "task-open", text: item.title || "(제목 없음)", attrs: { type: "button", dir: "auto", "data-role": "task-open" }, on: {
        click: () => run({ type: "ai_select_conversation", id: item.conversation_id }, true),
      } });
      rowButtons.push(open);
      if (item.session) {
        // The session of a v1 conversation: its status and when it last changed. No tool counts, no "다시 요청".
        const state = h(doc, "span", { cls: "ui-badge", text: V.SESSION_STATUS[item.status], attrs: { "data-role": "task-status", "data-status": item.status } });
        const changed = h(doc, "span", { cls: "muted", text: formatStart(item.updated_at_ms), attrs: { "data-role": "task-time" } });
        // A new run of a routine that is filed under a project says which (the run is in no project itself).
        const filed = item.routine && item.routine_project_id && latest ? latest.ai.workspace.projects.find((p) => p.id === item.routine_project_id) : null;
        const meta = [state, ...(item.routine ? [h(doc, "span", { cls: "ui-badge", text: "루틴", attrs: { "data-role": "task-routine" } })] : []),
          ...(filed ? [h(doc, "span", { cls: "ui-badge", text: strOf(filed.name) || "이름 없는 프로젝트", attrs: { dir: "auto", "data-role": "task-routine-project", "data-project": filed.id } })] : []), changed];
        // Not looked at since it last changed: a dot, and the words for a reader that does not see it.
        if (item.unread) open.insertBefore(h(doc, "span", { cls: "task-unread", attrs: { role: "img", "aria-label": "읽지 않음", "data-role": "task-unread" } }), open.firstChild || null);
        // The start of the last answer, when the core gives it.
        const preview = item.preview ? [h(doc, "p", { cls: "task-preview", text: item.preview, attrs: { dir: "auto", "data-role": "task-preview" } })] : [];
        const details = h(doc, "button", { cls: "small-button", text: "이관된 브라우저 기록", attrs: { type: "button", "aria-controls": "task-migrated-history", "aria-expanded": String(history?.id === item.conversation_id), "data-role": "task-history-open" }, on: { click: () => openHistory(item, details) } });
        if (history?.id === item.conversation_id) history.trigger = details;
        return h(doc, "li", { cls: "task-row", attrs: { "data-conversation-id": item.conversation_id } }, [open, ...preview, h(doc, "div", { cls: "task-meta" }, meta), ...(item.routine ? [] : [details])]);
      }
      const status = h(doc, "span", { cls: "ui-badge", text: V.TASK_STATUS[item.status], attrs: { "data-role": "task-status", "data-status": item.status } });
      const when = h(doc, "span", { cls: "muted", text: formatStart(item.started_at_ms), attrs: { "data-role": "task-time" } });
      const counts = h(doc, "span", { cls: "muted", text: `도구 ${item.tools}회 · 쓰기 ${item.writes}회`, attrs: { "data-role": "task-counts" } });
      const kids = [open, h(doc, "div", { cls: "task-meta" }, [status, when, counts])];
      if (item.can_retry) {
        const retry = h(doc, "button", { cls: "small-button", text: "다시 요청", attrs: { type: "button", "data-role": "task-retry" }, on: {
          click: () => run({ type: "ai_task_retry", run_id: item.run_id }, true),
        } });
        rowButtons.push(retry);
        kids.push(retry);
      }
      return h(doc, "li", { cls: "task-row", attrs: { "data-run-id": item.run_id } }, kids);
    }
    const view = {
      render(snap) {
        latest = snap;
        const all = snap.ai.tasks.items;
        const sessions = !!snap.ai.agent_settings;
        if (history && (!sessions || !all.some((item) => item.session && item.conversation_id === history.id))) closeHistory(false);
        refresh.hidden = sessions;
        // The tools are for the list of conversations; the runs of the old structure stay a plain list.
        tools.hidden = !sessions || all.length === 0;
        if (transcript) transcript.render(snap, sessions && all.length > 0);
        let items = all;
        if (sessions) {
          const filter = TASK_FILTERS.find((item) => item.value === looking.status) || TASK_FILTERS[0];
          // The switch is there only while a run of a routine is: without one the list is the conversations of the user.
          const anyRoutine = all.some((item) => item.session && item.routine);
          if (!anyRoutine) looking.routines = false;
          routineRuns.hidden = !anyRoutine;
          routineRuns.setAttribute("aria-pressed", String(looking.routines));
          paintProjects(snap.ai.workspace.projects);
          const found = (item) => !looking.query || String(item.title || "").toLowerCase().includes(looking.query) || String(item.preview || "").toLowerCase().includes(looking.query);
          const mine = (item) => item.routine === looking.routines && filter.has(item.status) && (looking.projects.length === 0 || looking.projects.includes(item.project_id || item.routine_project_id));
          items = all.filter((item) => (!item.session || mine(item)) && found(item));
          const stamp = (item) => (typeof item.updated_at_ms === "number" ? item.updated_at_ms : typeof item.started_at_ms === "number" ? item.started_at_ms : 0);
          items = items.slice().sort((a, b) => (looking.newest ? stamp(b) - stamp(a) : stamp(a) - stamp(b)));
        }
        const total = items.length;
        if (sessions) items = items.slice(0, looking.shown);
        more.hidden = !sessions || total <= items.length;
        empty.hidden = !snap.loaded || items.length > 0;
        // "Not yet" when the user has no conversation of their own (the runs of routines are behind their switch).
        const own = all.some((item) => !item.session || !item.routine);
        empty.textContent = !sessions ? "도구를 쓴 작업이 아직 없습니다." : !own && !looking.routines ? "대화가 아직 없습니다." : "조건에 맞는 대화가 없습니다.";
        order.textContent = looking.newest ? "새것 먼저" : "오래된 것 먼저";
        order.setAttribute("aria-label", looking.newest ? "정렬: 새것 먼저. 누르면 오래된 것 먼저" : "정렬: 오래된 것 먼저. 누르면 새것 먼저");
        shape.textContent = looking.cards ? "목록으로" : "카드로";
        filterButtons.forEach((button, index) => button.setAttribute("aria-checked", String(TASK_FILTERS[index].value === looking.status)));
        list.className = sessions && looking.cards ? "task-list task-list--cards" : "task-list";
        const next = JSON.stringify([items, sessions && looking.cards, items.some((item) => item.routine_project_id) ? snap.ai.workspace.projects.map((p) => [p.id, p.name]) : null]);
        if (next === signature) return;
        signature = next;
        while (list.children.length) list.removeChild(list.children[0]);
        rowButtons = [];
        for (const item of items) list.appendChild(row(item));
        paint();
      },
    };
    const heading = h(doc, "header", { cls: "page-head" }, [h(doc, "h1", { cls: "page-title", text: "작업" }), h(doc, "div", { cls: "row-actions" }, [refresh, h(doc, "a", { cls: "plain-button", text: "루틴", attrs: { href: "routines.html", "data-role": "open-routines" } })])]);
    tools.hidden = true;
    doc.getElementById("app").appendChild(h(doc, "main", { cls: "page-main tasks" }, [heading, bar.el, message, tools, ...(transcript ? [transcript.el] : []), historyPanel, empty, list, more]));
    V.bind(ctrl, [bar, view]);
    return { ctrl };
  }

  // ---- routines link / page (docs/CEF_C9_ROUTINES.md) -----------------------------------

  // "루틴" entry for the menus.
  function routinesLink(env, kind) {
    const { doc } = env;
    const label = h(doc, "span", { text: "루틴" });
    if (kind === "anchor") return { el: h(doc, "a", { cls: "ui-row", attrs: { href: "routines.html", "data-role": "open-routines" } }, [label]) };
    const go = kind === "here" ? () => navigateHere(env, "routines.html") : () => openInNewTab(env, "routines.html");
    return { el: h(doc, "button", { cls: kind === "here" ? "ui-button ui-button--sm start-link" : "small-button", attrs: { type: "button", "data-role": "open-routines" }, on: { click: go } }, [...(kind === "here" ? [toolsApi().icon(doc, "clock", 16)] : []), label]) };
  }

  const ROUTINE_TIME = /^(\d{1,2}):(\d{2})$/;
  const pad2 = (n) => String(n).padStart(2, "0");
  const strOf = (value) => (typeof value === "string" ? value : "");

  // <input type="datetime-local"> value ("2026-11-13T15:00", local time) <-> UTC milliseconds.
  function routines(env) {
    const { doc, win } = env;
    const app = doc.getElementById("app");
    const work = env.settingsWork || require("./settings-work.js");
    return mountDocument(win, () => {
      const main = h(doc, "main", { cls: "settings-content settings-content-wide" }, [
        h(doc, "header", { cls: "page-head" }, [
          h(doc, "h1", { cls: "settings-content-title", text: "루틴" }),
          h(doc, "a", { cls: "plain-button", text: "작업", attrs: { href: "tasks.html", "data-role": "open-tasks" } }),
        ]),
      ]);
      const mounted = work.mountRoutines(main, { ...env, openConversation: () => navigateHere(env, "conversation.html") });
      main.appendChild(h(doc, "p", { cls: "page-note", text: "손대지 않은 실행 대화는 루틴마다 최근 30개만 남습니다.",
        attrs: { "data-role": "routine-retention-note" } }));
      app.appendChild(main);
      return () => { mounted.dispose(); main.parentNode?.removeChild(main); };
    });
  }

  async function startAsk(ctrl, text, env) {
    const prompt = String(text).trim();
    if (!prompt) return { ok: false, error: "" };
    const snap = ctrl.snapshot();
    if (!snap.loaded) return { ok: false, error: "나루에 연결하는 중입니다. 잠시 후 다시 시도해 주세요." };
    const { ai } = snap;
    if (!V.isConnected(ai)) return { ok: false, needsAccount: true, error: `${V.providerName(ai.provider)} 계정이 연결되어 있지 않습니다. 설정에서 계정을 연결해 주세요.` };
    if (!ai.model) return { ok: false, error: "사용할 모델을 찾지 못했습니다. 설정에서 모델을 확인해 주세요." };
    if (Array.from(prompt).length > V.LIMITS.prompt) return { ok: false, error: "메시지는 8,000자까지 보낼 수 있습니다." };
    // Tool use on: the question only travels as a draft. The user starts the run on the
    // conversation page, where the mode, approvals and results are visible (0.6 contract).
    const draftOnly = ai.agent.available && ai.agent.enabled;
    const storage = draftOnly ? conversationDraftStorage(env) : null;
    const handoffError = () => ({ ok: false, error: "초안을 대화 화면으로 넘기지 못했습니다. 이 탭에서 다시 시도해 주세요." });
    if (draftOnly && !storage) return handoffError();
    const created = await ctrl.send({ ...V.newConversationCommand(ai, env.win, null), return_conversation_id: true });
    if (!created.ok) return created;
    const id = created.conversation_id;
    if (typeof id !== "string" || !id.trim()) {
      return draftOnly ? handoffError() : { ok: false, error: "새 대화 ID를 확인하지 못했습니다. 이 탭에서 다시 시도해 주세요." };
    }
    if (draftOnly) {
      if (!storage || !(await storage.stage(id, prompt))?.ok) return handoffError();
      await navigateHere(env, "conversation.html");
      return { ok: true, draft: true };
    }
    const sent = await ctrl.send({
      type: "ai_send", provider: ai.provider, model: ai.model, prompt, expected_active_id: id,
    });
    if (!sent.ok) return sent;
    await navigateHere(env, "conversation.html");
    return sent;
  }

  // The new tab: a faint wordmark and one box (the composer box of ui.css) with the search / ask switch and the
  // round send button in its tool row; the links of the page stand under it as quiet rows.
  function newtab(env) {
    const { doc } = env;
    discardLegacyAskDraft(env);
    const T = toolsApi();
    const ctrl = V.createController({ api: env.api });
    listenWhileShown(env, ctrl);
    let mode = "search";
    const brandMark = r.NaruIcons?.brandMark ? r.NaruIcons.brandMark(doc, { size: 32 }) : null;
    const brand = h(doc, "h1", { cls: "brand" }, [brandMark, h(doc, "span", { text: "나루" })].filter(Boolean));
    const modeButton = (role, iconName, text, pressed) => h(doc, "button", { cls: "start-mode-button", attrs: { type: "button", "aria-pressed": String(pressed), "data-role": role } }, [T.icon(doc, iconName, 16), h(doc, "span", { text })]);
    const searchTab = modeButton("mode-search", "search", "검색", true);
    const askTab = modeButton("mode-ask", "ask", "묻기", false);
    const modeBox = h(doc, "div", { cls: "start-mode", attrs: { role: "group", "aria-label": "입력 방식" } }, [searchTab, askTab]);
    const input = h(doc, "input", { cls: "ui-composer-input start-input", attrs: { id: "start-input", type: "text", autocomplete: "off", spellcheck: "false", placeholder: "검색어 또는 주소 입력", "aria-label": "검색어 또는 질문", "data-role": "start-input" } });
    // The send button shows an arrow; its wording stays for screen readers (and says which mode it sends in).
    const submitLabel = h(doc, "span", { cls: "ui-sr-only", text: "검색" });
    const submit = h(doc, "button", { cls: "ui-button ui-button--solid is-round", attrs: { type: "submit", title: "검색", "data-role": "start-submit" } }, [T.icon(doc, "arrow-up", 16), submitLabel]);
    const beside = h(doc, "button", { cls: "ui-button ui-button--sm start-beside-btn", text: "새 탭에서 열기", attrs: {
      type: "button", title: "새 탭에서 열기 (Alt+Enter)", "data-role": "start-open-beside",
    } });
    input.setAttribute("aria-keyshortcuts", "Alt+Enter");
    const tools = h(doc, "div", { cls: "ui-composer-tools" }, [modeBox, h(doc, "span", { cls: "ui-spacer" }), beside, submit]);
    const form = h(doc, "form", { cls: "ui-composer start-search", attrs: { role: "search", "data-role": "start-form" } }, [input, tools]);
    const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "start-message" } });
    message.hidden = true;
    const link = (iconName, text, role, onClick) => h(doc, "button", { cls: "ui-button ui-button--sm start-link", attrs: { type: "button", "data-role": role }, on: { click: onClick } }, [T.icon(doc, iconName, 16), h(doc, "span", { text })]);
    const settingsLink = link("gear", "설정에서 계정 연결", "open-settings", () => openInNewTab(env, "settings.html#accounts"));
    settingsLink.hidden = true;
    const panelButton = link("side-panel", "옆 패널 열기", "open-panel", async () => {
      try { await openSidePanel(env); } catch (error) { showMessage(`옆 패널을 열지 못했습니다: ${error.message}`); }
    });
    const privateWindow = link("shield", "비공개 창", "open-private-window", async () => {
      privateWindow.disabled = true;
      try {
        if (typeof env.chrome.windows?.create === "function") {
          try {
            await env.chrome.windows.create({ incognito: true });
            showMessage("");
            return;
          } catch (chromeErr) {
            if (typeof env.api === "function") {
              const reply = await env.api("POST", "/v1/frame", { action: "new_private_window" }).catch(() => null);
              if (reply && (reply.ok || (reply.json && reply.json.ok))) {
                showMessage("");
                return;
              }
            }
            throw chromeErr;
          }
        } else if (typeof env.api === "function") {
          const reply = await env.api("POST", "/v1/frame", { action: "new_private_window" });
          if (reply && (reply.ok || (reply.json && reply.json.ok))) {
            showMessage("");
            return;
          }
        }
        showMessage("비공개 창을 열지 못했습니다. 브라우저의 비공개 모드 허용 여부를 확인하세요.");
      } catch {
        showMessage("비공개 창을 열지 못했습니다. 브라우저의 비공개 모드 허용 여부를 확인하세요.");
      } finally { privateWindow.disabled = false; }
    });
    privateWindow.hidden = typeof env.chrome.windows?.create !== "function" && typeof env.api !== "function";
    const hint = h(doc, "p", { cls: "start-hint", attrs: { "data-role": "ask-hint" } });
    hint.hidden = true;
    const draftHint = h(doc, "p", { cls: "start-hint", text: "도구 사용이 켜져 있어 질문은 초안으로만 전달됩니다. 대화 화면에서 확인하고 직접 보내 주세요.", attrs: { "data-role": "ask-draft-hint" } });
    draftHint.hidden = true;
    const bar = V.statusBar(doc);
    const conversationsButton = link("text", "전체 대화", "open-conversations", () => navigateHere(env, "conversation.html"));
    const tasksEntry = tasksLink(env, "here");
    const routinesEntry = routinesLink(env, "here");
    const row = h(doc, "div", { cls: "start-links" }, [conversationsButton, tasksEntry.el, routinesEntry.el, panelButton, privateWindow, settingsLink]);
    const notice = importNotice(env);
    const moved = migrationNotice(env, ctrl);
    // The latest conversations and the routines, four at most, under two tabs (docs/CEF_R11_TASKS.md 4). Only with
    // the new agent runtime, and only when there is something to show.
    let recentCount = 4;
    let recentTab = "chats";
    let recentKey = null;
    let recentSnap = null;
    const recentButton = (value, text) => h(doc, "button", { cls: "start-recent-tab", text, attrs: {
      type: "button",
      id: "start-recent-tab-" + value,
      role: "tab",
      "aria-selected": String(value === recentTab),
      "aria-controls": "start-recent-panel",
      tabindex: value === recentTab ? "0" : "-1",
      "data-role": "recent-tab",
      "data-tab": value,
    }, on: {
      click: () => { if (recentTab === value) return; recentTab = value; recentKey = null; if (recentSnap) paintRecent(recentSnap); },
      keydown: (event) => {
        const order = ["chats", "routines"];
        const at = order.indexOf(value);
        let next = null;
        if (event.key === "ArrowRight" || event.key === "ArrowLeft") next = order[(at + 1) % order.length];
        else if (event.key === "Home") next = "chats";
        else if (event.key === "End") next = "routines";
        if (!next) return;
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (recentTab !== next) {
          recentTab = next;
          recentKey = null;
          if (recentSnap) paintRecent(recentSnap);
        }
        const targetBtn = recentTabs.find((b) => b.getAttribute("data-tab") === next);
        targetBtn?.focus?.();
      },
    } });
    const recentTabs = [recentButton("chats", "대화"), recentButton("routines", "루틴")];
    const recentList = h(doc, "ul", { cls: "start-recent-list", attrs: { "data-role": "recent-list" } });
    const recentEmpty = h(doc, "p", { cls: "start-hint", attrs: { "data-role": "recent-empty" } });
    const recentPanel = h(doc, "div", { attrs: {
      id: "start-recent-panel",
      role: "tabpanel",
      "aria-labelledby": "start-recent-tab-" + recentTab,
      "data-role": "recent-panel",
    } }, [recentList, recentEmpty]);
    const recent = h(doc, "section", { cls: "start-recent", attrs: { "aria-label": "최근 대화와 루틴", "data-role": "recent" } }, [
      h(doc, "div", { cls: "start-recent-tabs", attrs: { role: "tablist", "aria-label": "최근 항목 구분" } }, recentTabs),
      recentPanel,
    ]);
    recent.hidden = true;
    async function openRecent(id) {
      showMessage("");
      try {
        const reply = await ctrl.send({ type: "ai_select_conversation", id });
        if (!reply.ok) { showMessage(reply.error || "대화를 열지 못했습니다."); return false; }
        await navigateHere(env, "conversation.html");
        return true;
      } catch (error) {
        showMessage(`대화를 열지 못했습니다: ${error.message}`);
        return false;
      }
    }
    // The card of the conversation that waits for the user (docs/CEF_R11_TASKS.md 4): a confirmation is answered
    // here, with "확인", "취소" or an instruction; an approval or a question leads to its conversation.
    // "확인" is not taken for a moment after the card appeared, as on the card of the conversation page: a click
    // that was on its way elsewhere must not confirm an action.
    const RECENT_GUARD_MS = 600;
    const WAITING_TEXT = { approval: "승인을 기다립니다.", "action-confirmation": "확인을 기다립니다.", "ask-user-question": "답을 기다립니다." };
    const clock = () => (typeof env.now === "function" ? env.now() : Date.now());
    let recentWaiting = { id: "", at: 0, text: "", busy: false };
    function waitingCard(item, waiting) {
      if (recentWaiting.id !== waiting.suspension_id) recentWaiting = { id: waiting.suspension_id, at: clock(), text: "", busy: false };
      const mine = recentWaiting;
      const open = h(doc, "button", { cls: "start-recent-open", text: item.title || "(제목 없음)", attrs: { type: "button", dir: "auto", "data-role": "recent-open" }, on: { click: () => openRecent(item.conversation_id) } });
      const ask = h(doc, "p", { cls: "start-recent-ask", text: waiting.text || WAITING_TEXT[waiting.kind] || "확인이 필요합니다.", attrs: { dir: "auto", "data-role": "recent-ask" } });
      const kids = [open, ask];
      if (waiting.kind === "action-confirmation") {
        const input = h(doc, "input", { cls: "ui-input start-recent-instruction", attrs: { type: "text", placeholder: "다르게 하려면 지시를 쓰세요", "aria-label": "지시", "data-role": "recent-instruction" } });
        input.value = mine.text;
        const confirm = h(doc, "button", { cls: "small-button", attrs: { type: "button", "data-role": "recent-confirm" } });
        const label = () => { confirm.textContent = input.value.trim() ? "지시 보내기" : "확인"; };
        input.addEventListener("input", () => { mine.text = input.value; label(); });
        label();
        const answer = async (response) => {
          if (mine.busy) return;
          mine.busy = true;
          showMessage("");
          try {
            const reply = await ctrl.send({ type: "ai_session_resolve", conversation_id: item.conversation_id, suspension_id: waiting.suspension_id, response });
            if (!reply.ok) showMessage(reply.error || "응답하지 못했습니다.");
          } catch (error) {
            showMessage(`응답하지 못했습니다: ${error.message}`);
          } finally {
            mine.busy = false;
          }
        };
        confirm.addEventListener("click", () => {
          const text = input.value.trim();
          // An instruction cancels the action and says what to do instead: it is taken at once.
          if (text) return answer({ verdict: "cancel", instruction: text });
          return clock() - mine.at < RECENT_GUARD_MS ? undefined : answer({ verdict: "confirm" });
        });
        const cancel = h(doc, "button", { cls: "small-button", text: "취소", attrs: { type: "button", "data-role": "recent-cancel" }, on: { click: () => answer({ verdict: "cancel" }) } });
        kids.push(input, h(doc, "div", { cls: "row-actions" }, [cancel, confirm]));
      } else {
        kids.push(h(doc, "div", { cls: "row-actions" }, [h(doc, "button", { cls: "small-button", text: "대화 열기", attrs: { type: "button", "data-role": "recent-answer" }, on: { click: () => openRecent(item.conversation_id) } })]));
      }
      return h(doc, "div", { cls: "start-recent-card start-recent-card--waiting", attrs: { "data-role": "recent-card", "data-id": item.conversation_id, "data-waiting": waiting.kind } }, kids);
    }
    function paintRecent(snap) {
      recentSnap = snap;
      const sessions = !!snap.ai.agent_settings;
      const stamp = (item) => (typeof item.updated_at_ms === "number" ? item.updated_at_ms : 0);
      // The conversations of the user: the runs of routines are under the other tab, with their routine.
      const chats = sessions ? snap.ai.tasks.items.filter((item) => item.session && !item.routine).slice().sort((a, b) => stamp(b) - stamp(a)).slice(0, recentCount) : [];
      const routines = sessions ? snap.ai.routines.items.slice(0, recentCount) : [];
      recent.hidden = recentCount === 0 || !snap.loaded || !sessions || (chats.length === 0 && routines.length === 0);
      if (recentCount === 0) { while (recentList.children.length) recentList.removeChild(recentList.children[0]); recentKey = null; }
      if (recent.hidden) return;
      const shown = recentTab === "chats" ? chats : routines;
      const waiting = snap.ai.tasks.attention.waiting || null;
      const key = JSON.stringify([recentTab, shown, waiting]);
      if (key === recentKey) return;
      recentKey = key;
      recentTabs.forEach((button) => {
        const selected = button.getAttribute("data-tab") === recentTab;
        button.setAttribute("aria-selected", String(selected));
        button.setAttribute("tabindex", selected ? "0" : "-1");
      });
      recentPanel.setAttribute("aria-labelledby", "start-recent-tab-" + recentTab);
      while (recentList.children.length) recentList.removeChild(recentList.children[0]);
      recentEmpty.hidden = shown.length > 0;
      recentEmpty.textContent = recentTab === "chats" ? "대화가 아직 없습니다." : "루틴이 아직 없습니다.";
      for (const item of shown) {
        const chat = recentTab === "chats";
        if (chat && waiting && waiting.conversation_id === item.conversation_id && item.status === "suspended") {
          recentList.appendChild(h(doc, "li", { cls: "start-recent-wide" }, [waitingCard(item, waiting)]));
          continue;
        }
        const title = h(doc, "span", { cls: "start-recent-title", text: (chat ? item.title : item.name) || "(제목 없음)", attrs: { dir: "auto" } });
        if (chat && item.unread) title.insertBefore(h(doc, "span", { cls: "task-unread", attrs: { role: "img", "aria-label": "읽지 않음", "data-role": "recent-unread" } }), title.firstChild || null);
        const badge = chat
          ? h(doc, "span", { cls: "ui-badge", text: V.SESSION_STATUS[item.status] || V.SESSION_STATUS.unknown, attrs: { "data-role": "recent-status", "data-status": item.status } })
          : h(doc, "span", { cls: "ui-badge", text: item.completed ? "완료됨" : item.paused ? "일시 정지" : "켜짐", attrs: { "data-role": "recent-status" } });
        const when = chat ? item.updated_at_ms : item.next_run_at_ms;
        const time = h(doc, "span", { cls: "start-recent-time", text: !chat && item.completed ? "" : typeof when === "number" ? (chat ? "" : "다음 실행 ") + formatStart(when) : chat ? "" : "예정된 실행 없음", attrs: { "data-role": "recent-time" } });
        const card = h(doc, "button", { cls: "start-recent-card", attrs: { type: "button", "data-role": "recent-card", "data-id": chat ? item.conversation_id : item.id }, on: {
          click: () => (chat ? openRecent(item.conversation_id) : navigateHere(env, "routines.html")),
        } }, [title, h(doc, "span", { cls: "start-recent-meta" }, [badge, time])]);
        recentList.appendChild(h(doc, "li", {}, [card]));
      }
    }
    const welcome = r.NaruBetaWelcome?.start(env);
    const localSearch = r.NaruLocalSearch?.mount({
      ...env,
      listChats: () => ctrl.snapshot().ai.workspace.conversations,
      openChat: openRecent,
    });
    const navigateSearch = (text, openBeside = false, canNavigate = () => true) =>
      V.runSearch(env.chrome, text, undefined, openBeside, env.api, canNavigate);
    // Bookmark / history address suggestions under the input (newtab-suggestions.js): Search mode only, local only.
    const suggest = r.NaruNewtabSuggestions?.mount({ doc, win: env.win, chrome: env.chrome, input, form, getMode: () => mode, navigate: navigateSearch, notify: (text) => showMessage(text) }) || null;
    const shortcuts = r.NaruNewtabShortcuts?.mount({ ...env, h, navigate: navigateSearch });
    const topSites = r.NaruNewtabTopSites?.mount({ ...env, h, reconcile: V.reconcile });
    const formAnchor = h(doc, "div", { cls: "start-suggest-anchor" }, [form, ...(suggest ? [suggest.el] : [])]);
    const footer = h(doc, "div", { cls: "start-footer" }, [row, ...(localSearch ? [localSearch.el] : []), ...(suggest ? [suggest.toggle, suggest.status] : []), bar.el]);
    const inner = h(doc, "div", { cls: "start-inner" }, [notice.el, moved.el, ...(welcome ? [welcome.el] : []), brand, formAnchor, message, hint, draftHint, ...(shortcuts ? [shortcuts] : []), ...(topSites ? [topSites] : []), recent, footer]);
    env.doc.getElementById("app").appendChild(h(doc, "main", { cls: "start" }, [inner]));
    // Dedicated address (background.js, command "open-local-search"): the panel opens once when the page loads, and
    // the background may ask a reused tab again. The message is taken only from this extension's own background
    // (no sender tab) and only with exactly this type.
    if (localSearch) {
      if (env.win.location?.hash === "#local-search") {
        localSearch.open();
        env.chrome.runtime?.onMessage?.addListener((message, sender) => {
          if (message?.type !== "naru:local-search-open" || !Number.isInteger(message.tabId) ||
              !sender || sender.tab || sender.id !== env.chrome.runtime.id ||
              (sender.url && sender.url !== env.chrome.runtime.getURL("background.js"))) return false;
          env.chrome.tabs.getCurrent().then((tab) => {
            if (!tab?.incognito && tab?.id === message.tabId && env.win.location.hash === "#local-search") localSearch.open();
          }).catch(() => {});
          return false;
        });
      }
    }

    function showMessage(text) {
      message.hidden = !text;
      message.textContent = text || "";
    }
    function setMode(next) {
      mode = next;
      searchTab.setAttribute("aria-pressed", String(next === "search"));
      askTab.setAttribute("aria-pressed", String(next === "ask"));
      input.setAttribute("placeholder", next === "search" ? "검색어 또는 주소 입력" : "AI에게 물어볼 내용 입력");
      beside.hidden = next !== "search";
      if (next === "search") input.setAttribute("aria-keyshortcuts", "Alt+Enter");
      else input.removeAttribute("aria-keyshortcuts");
      const word = next === "search" ? "검색" : "묻기";
      submitLabel.textContent = word;
      submit.setAttribute("title", word);
      showMessage("");
      renderHint(ctrl.snapshot());
      if (suggest) suggest.setMode();
    }
    function renderHint(snap) {
      const ask = mode === "ask";
      const connected = V.isConnected(snap.ai);
      const draftMode = ask && snap.loaded && connected && snap.ai.agent.available && snap.ai.agent.enabled;
      hint.hidden = !(ask && snap.loaded && !connected);
      hint.textContent = `${V.providerName(snap.ai.provider)} 계정이 연결되어 있지 않습니다. 설정에서 계정을 연결하면 바로 물어볼 수 있습니다.`;
      settingsLink.hidden = !(ask && snap.loaded && !connected);
      draftHint.hidden = !draftMode;
      const submitWord = mode === "search" ? "검색" : draftMode ? "초안 열기" : "묻기";
      submitLabel.textContent = submitWord;
      submit.setAttribute("title", draftMode ? "대화 화면에 초안 열기" : submitWord);
    }
    // The configured default applies once to this new tab, unless the visitor already chose a mode; switching here
    // never writes the preference. A later change of the preference does not move an open tab.
    let modeTouched = false;
    let countChanged = false;
    searchTab.addEventListener("click", () => { modeTouched = true; setMode("search"); });
    askTab.addEventListener("click", () => { modeTouched = true; setMode("ask"); });
    readNewtabPrefs(env).then((prefs) => {
      if (!modeTouched && prefs.mode !== mode) setMode(prefs.mode);
      if (!countChanged && prefs.count !== recentCount) { recentCount = prefs.count; recentKey = null; if (recentSnap) paintRecent(recentSnap); }
    });
    // Other new tabs follow a changed card count; the input, the mode and the selection are not touched.
    watchNewtabPrefs(env, (changes) => {
      if (!(PREF_COUNT_KEY in changes)) return;
      countChanged = true;
      const next = normalizeCount(changes[PREF_COUNT_KEY] && changes[PREF_COUNT_KEY].newValue);
      if (next === recentCount) return;
      recentCount = next; recentKey = null;
      if (recentSnap) paintRecent(recentSnap);
    });
    async function submitInput(openBeside = false) {
      const text = input.value.trim();
      if (!text || submit.disabled || (openBeside && mode !== "search")) return;
      showMessage("");
      submit.disabled = true;
      try {
        if (mode === "search") {
          const target = await navigateSearch(text, openBeside);
          if (target && target.kind === "invalid") showMessage(target.message);
        } else {
          const result = await startAsk(ctrl, text, env);
          if (!result.ok && result.error) showMessage(result.error);
        }
      } catch (error) {
        showMessage(`처리하지 못했습니다: ${error.message}`);
      } finally {
        submit.disabled = false;
      }
    }
    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (composing || event.isComposing || event.keyCode === 229) return;
      return submitInput();
    });
    beside.addEventListener("click", () => { if (!composing) return submitInput(true); });
    let composing = false;
    input.addEventListener("compositionstart", () => { composing = true; });
    input.addEventListener("compositionend", () => { composing = false; });
    input.addEventListener("keydown", (event) => {
      if (event.defaultPrevented || composing || event.isComposing || event.keyCode === 229 || mode !== "search" ||
          event.key !== "Enter" || !event.altKey || event.shiftKey || event.ctrlKey || event.metaKey) return;
      event.preventDefault();
      return submitInput(true);
    });
    V.bind(ctrl, [bar, { render: renderHint }, { render: paintRecent }, tasksEntry, moved, ...(welcome ? [welcome] : [])]);
    return { ctrl, setMode, notice, moved };
  }

  // ---- conversation (full page) --------------------------------------------------------

  const CLI_SESSION_FRAGMENT = "#naru-session=";

  function cliSessionRequest(env) {
    const hash = String(env.win.location?.hash || "");
    if (!hash.startsWith(CLI_SESSION_FRAGMENT)) return null;
    const id = hash.slice(CLI_SESSION_FRAGMENT.length);
    try { env.win.history.replaceState(null, "", String(env.win.location.href).split("#")[0]); } catch { /* this page still handles the request once */ }
    const valid = /^[a-zA-Z0-9_-]{1,64}$/.test(id);
    const el = h(env.doc, "p", { cls: valid ? "notice" : "notice is-error",
      text: valid ? "대화를 여는 중입니다." : "대화 ID 형식이 올바르지 않습니다.",
      attrs: { role: "status", "data-role": "cli-session-status", "data-result": valid ? "opening" : "error" },
    });
    return { id: valid ? id : null, el };
  }

  function bindCliSession(ctrl, request, { revision, bar, views, marker, controls }) {
    const { id, el } = request;
    let result = id ? "opening" : "error";
    let sent = false;
    let replyRevision = null;
    let failedActiveId;
    if (id) for (const control of controls) control.inert = true;
    function finish(text, next) {
      result = next;
      el.textContent = text;
      el.className = next === "error" ? "notice is-error" : "notice";
      el.setAttribute("data-result", next);
      for (const control of controls) control.inert = false;
    }
    function render(snap) {
      bar.render(snap);
      if (result === "opening" && snap.loaded) {
        if (!sent) {
          if (!snap.ai.workspace.ready) {
            finish(snap.ai.workspace.error || "대화 목록을 불러오지 못했습니다.", "error");
          } else {
            // The core checks the unfiltered workspace and selects in the same command.
            sent = true;
            ctrl.query({ type: "ai_select_conversation", id, ordinary_only: true }).then((reply) => {
              if (reply.ok && Number.isSafeInteger(reply.revision)) replyRevision = reply.revision;
              else finish(reply.error || "대화를 열지 못했습니다.", "error");
              render(ctrl.snapshot());
            });
          }
        } else if (replyRevision !== null && revision() >= replyRevision) {
          if (snap.ai.workspace.active_id === id) finish("대화를 열었습니다.", "opened");
          else finish("다른 창에서 대화가 바뀌었습니다. 대화를 다시 열어 주세요.", "error");
        }
      }
      // A CLI tab must not start reading the previous transcript while it is opening its own.
      if (result === "opening") return;
      for (const view of views) view.render(snap);
      if (!snap.loaded) return;
      if (result === "error" && failedActiveId === undefined) failedActiveId = snap.ai.workspace.active_id;
      if (snap.ai.workspace.active_id !== failedActiveId) marker.render(snap);
    }
    V.bind(ctrl, [{ render }]);
  }

  // The frame (shell-frame.js) draws the sidebar, the header and the empty screen; this page fills its chat
  // column. The provider and model selects sit in the header for a conversation of the old runtime only.
  // Tells the core that the conversation of this page was seen (docs/CEF_R11_TASKS.md 3): while the page is the
  // one shown and the list says the conversation has something unread. Once for each change of the conversation, so
  // a command that is refused is not sent again and again.
  function readMarker(env, ctrl) {
    const { doc } = env;
    let told = "";
    let latest = null;
    const shown = () => !doc.visibilityState || doc.visibilityState === "visible";
    function look(snap) {
      latest = snap;
      const id = snap.ai.workspace.active_id;
      if (!id || !snap.ai.agent_settings || !shown()) return;
      const item = snap.ai.tasks.items.find((entry) => entry.session && entry.conversation_id === id);
      if (!item || !item.unread) return;
      const key = `${id}:${item.updated_at_ms}:${item.status}`;
      if (key === told) return;
      told = key;
      const command = { type: "ai_conversation_read", id };
      Promise.resolve(typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command)).catch(() => {});
    }
    if (typeof doc.addEventListener === "function") doc.addEventListener("visibilitychange", () => { if (latest) look(latest); });
    return { render: look };
  }

  function waitForWorkspace(env, ctrl, matches) {
    const ready = () => matches(ctrl.snapshot().ai.workspace);
    if (ready()) return Promise.resolve(true);
    return new Promise((resolve) => {
      const finish = (ok) => { stop(); env.win.clearTimeout(timer); resolve(ok); };
      const stop = ctrl.onChange(() => { if (ready()) finish(true); });
      const timer = env.win.setTimeout(() => finish(false), 5000);
    });
  }

  function conversation(env) {
    const { doc } = env;
    discardLegacyAskDraft(env);
    const cliSession = cliSessionRequest(env);
    let stateRevision = null;
    // The service worker already answers background history requests. Opening from the CLI only selects a conversation.
    const ctrl = start(env, !cliSession, cliSession ? (json) => { stateRevision = json?.revision; } : undefined);
    const ui = { projectId: null };
    const bar = V.statusBar(doc);
    const picker = V.modelPicker(doc, ctrl);
    const scroller = h(doc, "div", { cls: "scroller", attrs: { "data-role": "scroller" } });
    const messages = V.messageList(doc, ctrl, {
      scroller, win: env.win, now: env.now, emptyText: "", openSettings: (name) => openInNewTab(env, "settings.html#" + name),
      onArtifactEdit: (id, path, kind) => frame.header.refreshFilesAfterCardEdit(id, path, kind),
    });
    scroller.appendChild(messages.el);
    watchTranscriptSource(env, messages);
    const draftStorage = conversationDraftStorage(env);
    const composer = V.composer(doc, ctrl, { win: env.win, now: env.now, chrome: env.chrome, openSettings: composerSettings(env), guardActiveConversation: true, draftStorage });
    const restoredDrafts = draftStorage ? draftStorage.load().then(composer.restoreDrafts) : Promise.resolve();
    const activityTransfer = r.NaruActivityDraft || (typeof require === "function" ? require("./activity-draft.js") : null);
    const activityNonce = !cliSession && activityTransfer?.request(env.win);
    let activityPending = !!activityNonce;
    let failedActiveId;
    const activityStatus = activityNonce ? h(doc, "p", { cls: "notice", text: "활동 초안을 가져오는 중입니다.", attrs: { role: "status" } }) : null;
    const marker = readMarker(env, ctrl);
    if (activityPending) {
      composer.el.inert = true;
      let acceptDraft;
      const create = async () => {
        if (!draftStorage || !(await waitForWorkspace(env, ctrl, (workspace) => workspace.ready)) ||
            activityTransfer.request(env.win) !== activityNonce) return null;
        await restoredDrafts;
        const current = ctrl.snapshot().ai;
        const created = await ctrl.send({ ...V.newConversationCommand(current, env.win, null), return_conversation_id: true });
        const id = created?.conversation_id;
        if (!created?.ok || typeof id !== "string" || !id.trim() || id === current.workspace.active_id ||
            !(await waitForWorkspace(env, ctrl, (workspace) => workspace.ready && workspace.active_id === id))) return null;
        acceptDraft = composer.draftHandoff();
        return id;
      };
      void activityTransfer.receive(env.chrome, env.win, activityNonce, create, (owner, draft) => {
        return draft && acceptDraft(draft.text, owner, draft.version);
      }).then((accepted) => {
        activityPending = false;
        composer.el.inert = false;
        if (accepted) {
          activityStatus.hidden = true;
          composer.input.focus();
          marker.render(ctrl.snapshot());
        } else {
          failedActiveId = ctrl.snapshot().ai.workspace.active_id;
          activityStatus.textContent = "활동 초안을 가져오지 못했습니다. 활동 기록 탭에서 다시 시도해 주세요.";
        }
      });
    }
    const queue = V.queueView(doc, ctrl);
    const fromMini = MINI_DRAFT_FRAGMENT.test(String(env.win.location?.hash || ""));
    let miniClaimed = false;
    const miniDraft = { render({ ai }) {
      if (!fromMini || miniClaimed || !ai.workspace.ready) return;
      miniClaimed = true;
      claimMiniDraft(env, composer.draftHandoff()).catch(() => {});
    } };
    const tools = V.agentControls(doc, ctrl, { win: env.win });
    tools.watchComposer(composer.el);
    const activity = V.agentActivity(doc, ctrl, { win: env.win, now: env.now, scroller });
    scroller.appendChild(activity.el);
    const unmoved = V.unmovedNotice(doc, ctrl);
    const child = V.subagentNotice(doc, ctrl);
    const frame = frameApi().createFrame(doc, ctrl, {
      win: env.win, chrome: env.chrome, api: env.api, ui, scroller, picker: picker.el,
      above: [bar.el, ...(cliSession ? [cliSession.el] : []), ...(activityStatus ? [activityStatus] : []), unmoved.el, child.el], below: [tools.el, queue.el, composer.el],
      onSearchJump: (target) => messages.showTranscriptSource({ ...target, kind: "search" }),
      openTasks: () => openInNewTab(env, "tasks.html"),
      openRoutines: () => openInNewTab(env, "routines.html"),
      openSettings: () => openInNewTab(env, "settings.html"),
      // The side panel shows the active conversation, which is this one.
      openSidePanel: () => openSidePanel(env),
    });
    doc.getElementById("app").appendChild(frame.el);
    const views = [frame, picker, pickerGate(picker), messages, activity, tools, queue, composer, miniDraft, unmoved, child];
    if (cliSession) {
      const controls = [frame.sidebar.el, frame.header.el, scroller, tools.el, queue.el, composer.el];
      bindCliSession(ctrl, cliSession, { revision: () => stateRevision, bar, views, marker, controls });
    } else V.bind(ctrl, [bar, ...views, { render(snap) {
      if (!activityPending && snap.ai.workspace.active_id !== failedActiveId) marker.render(snap);
    } }]);
    return { ctrl, frame, unmoved };
  }

  // ---- side panel ----------------------------------------------------------------------

  // Tells the service worker every 2 s that this panel is on screen (it decides "looking" from it).
  function panelBeacon(env) {
    const visible = () => env.doc.visibilityState !== "hidden";
    const send = () => {
      if (!visible() || !env.chrome.runtime || typeof env.chrome.runtime.sendMessage !== "function") return;
      try {
        Promise.resolve(env.chrome.runtime.sendMessage({ type: "naru:panel-visible" })).catch(() => {});
      } catch { /* the service worker is not reachable right now */ }
    };
    const tick = () => { send(); env.win.setTimeout(tick, 2000); };
    if (typeof env.doc.addEventListener === "function") env.doc.addEventListener("visibilitychange", send);
    tick();
    return { send };
  }


  // The "new" choice of PANEL_TAB_KEY. Acts only on tabs.onActivated of the ordinary (not private, not popup) window
  // that holds this panel, once that window is known, while the panel is shown and not unloaded, with the choice read
  // as "new". The tab active when the panel starts is only recorded (nothing changes on start). Tab ids live in memory.
  function panelTabFollow(env, follower) {
    const chrome = env.chrome;
    const tabs = chrome && chrome.tabs;
    if (!follower || !tabs || !tabs.onActivated || typeof tabs.onActivated.addListener !== "function" || typeof chrome.windows?.getCurrent !== "function") return null;
    let mode = "keep";
    let modeChanged = false;
    let windowId = null;
    let activeTab = null;
    let seen = 0; // activations seen in this window: a slower start-up read does not overwrite them
    let stopped = false;
    const setMode = (next) => {
      if (next === mode) return;
      mode = next;
      follower.reset(activeTab); // the conversation shown now belongs to the active tab; no draft is touched
    };
    readPanelTabPref(env).then((value) => { if (!modeChanged) setMode(value); });
    watchPanelTabPref(env, (value) => { modeChanged = true; setMode(value); });
    const onActivated = (info) => {
      if (stopped || windowId === null || !info || info.windowId !== windowId || !Number.isInteger(info.tabId)) return;
      seen += 1;
      activeTab = info.tabId;
      if (mode !== "new" || env.doc.visibilityState === "hidden") return;
      follower.activate(info.tabId);
    };
    const onRemoved = (tabId) => { if (!stopped) follower.forget(tabId); };
    tabs.onActivated.addListener(onActivated);
    if (tabs.onRemoved && typeof tabs.onRemoved.addListener === "function") tabs.onRemoved.addListener(onRemoved);
    Promise.resolve().then(() => chrome.windows.getCurrent()).then(async (win) => {
      if (stopped || !win || !Number.isInteger(win.id) || win.incognito === true || (win.type && win.type !== "normal")) return;
      windowId = win.id;
      const before = seen;
      let active = [];
      try { active = (await tabs.query({ active: true, windowId: win.id })) || []; } catch { /* the first activation sets it */ }
      if (stopped || seen !== before || !active[0] || !Number.isInteger(active[0].id)) return;
      activeTab = active[0].id;
      follower.reset(activeTab);
    }).catch(() => {});
    if (typeof env.win.addEventListener === "function") env.win.addEventListener("pagehide", () => {
      stopped = true;
      try { tabs.onActivated.removeListener?.(onActivated); tabs.onRemoved?.removeListener?.(onRemoved); } catch { /* gone with the page */ }
    });
    return { mode: () => mode, windowId: () => windowId };
  }

  // The header is one row: the conversation as a switcher (its menu ends with "설정"), 새 대화, 전체 화면에서
  // 열기 and 닫기. Under it the transcript (with the faint wordmark while the conversation is empty), the
  // queue and the composer.
  // The mini chat (minichat.html, a small popup window opened by the service worker, docs/PARITY_MATRIX.md ai.panel)
  // is this same view with the same transcript and composer: no 탭 switch, and "전체 대화" opens the conversation page
  // in an ordinary window through the service worker, then closes the popup once the draft was taken over.
  //
  // The unsent text of the popup is handed over once, to one destination, and never written anywhere: the popup keeps
  // it in memory under a random nonce; the new conversation tab gets only that opaque nonce as its address fragment
  // (#naru-draft=<nonce>); that tab alone (its tab id comes back from the worker) asks the popup for the text by a
  // runtime message and answers with an explicit acknowledgement. The popup closes only on "accepted" while its
  // text and conversation are unchanged; in every other case (nobody claims, the page's field was not empty, the
  // user typed more or switched conversation, opening failed) the popup stays and its text is untouched.
  const MINI_CHAT_FULL_MESSAGE = "naru:mini-chat-open-full";
  const MINI_DRAFT_CLAIM = "naru:mini-draft-claim";
  const MINI_DRAFT_ACK = "naru:mini-draft-ack";
  const MINI_DRAFT_FRAGMENT = /^#naru-draft=([A-Za-z0-9_-]{22,64})$/;

  async function workerReply(env, message) {
    try { return (await env.chrome.runtime.sendMessage(message)) || null; } catch { return null; }
  }
  async function askWorker(env, type) {
    return (await workerReply(env, { type }))?.ok === true;
  }

  function newDraftNonce(env) {
    try {
      const bytes = new Uint8Array(16);
      env.win.crypto.getRandomValues(bytes);
      return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
    } catch { return ""; }
  }

  // The popup's side: one pending transfer at most; a claim counts only from the tab the worker opened for it.
  function miniDraftTransfer(env, input, activeId) {
    let pending = null; // { nonce, text, id, tabId, claimed, waiting }
    const unchanged = (p) => pending === p && input.value === p.text && activeId() === p.id;
    function answer(p, message, sender, respond) {
      if (pending !== p || sender.tab.id !== p.tabId) return respond({ ok: false });
      if (message.type === MINI_DRAFT_CLAIM) {
        if (p.claimed || !unchanged(p)) { pending = null; return respond({ ok: false }); }
        p.claimed = true;
        return respond({ ok: true, text: p.text, id: p.id });
      }
      const accept = p.claimed && message.accepted === true && unchanged(p);
      pending = null;
      respond({ ok: true });
      if (accept) env.win.close();
    }
    const runtime = env.chrome.runtime;
    if (runtime?.onMessage && typeof runtime.onMessage.addListener === "function") {
      runtime.onMessage.addListener((message, sender, respond) => {
        const p = pending;
        if (!p || !message || (message.type !== MINI_DRAFT_CLAIM && message.type !== MINI_DRAFT_ACK) || message.nonce !== p.nonce) return false;
        if (sender?.id !== runtime.id || !sender.tab || sender.tab.incognito === true) return false;
        if (typeof sender.url !== "string" || sender.url.split(/[?#]/)[0] !== runtime.getURL("conversation.html")) return false;
        if (p.tabId === undefined) { // the tab was faster than the worker's answer: answer when its id is known
          p.waiting = () => answer(p, message, sender, respond);
          return true;
        }
        answer(p, message, sender, respond);
        return false;
      });
    }
    return {
      begin(text, nonce) { pending = { nonce, text, id: activeId(), tabId: undefined, claimed: false, waiting: null }; return pending; },
      attach(p, tabId) { if (pending !== p) return; p.tabId = tabId; if (p.waiting) { const run = p.waiting; p.waiting = null; run(); } },
      cancel(p) { if (pending === p) { pending = null; if (p.waiting) { const run = p.waiting; p.waiting = null; run(); } } },
    };
  }

  // The conversation page's side: takes the text only into an empty field; the fragment goes away after the answer.
  async function claimMiniDraft(env, acceptDraft) {
    const found = MINI_DRAFT_FRAGMENT.exec(String(env.win.location?.hash || ""));
    if (!found) return;
    const nonce = found[1];
    try {
      const reply = await workerReply(env, { type: MINI_DRAFT_CLAIM, nonce });
      if (reply?.ok !== true) return;
      const accepted = typeof reply.text === "string" && reply.text.trim() !== "" && acceptDraft(reply.text, reply.id);
      await workerReply(env, { type: MINI_DRAFT_ACK, nonce, accepted });
    } finally {
      try { env.win.history.replaceState(null, "", env.win.location.pathname + (env.win.location.search || "")); } catch { /* no history here */ }
    }
  }

  function sidepanel(env, opts = {}) {
    const mini = opts.mini === true;
    const { doc } = env;
    const T = toolsApi();
    const base = start(env, true, undefined, mini);
    const sideChat = sideChatApi();
    const ctrl = sideChat.createPanelController(base);
    const bar = V.statusBar(doc);
    const switcher = V.conversationSwitcher(doc, ctrl, { win: env.win, openSettings: () => openInNewTab(env, "settings.html") });
    const picker = V.modelPicker(doc, ctrl);
    const scroller = h(doc, "div", { cls: "scroller", attrs: { "data-role": "scroller" } });
    const messages = V.messageList(doc, ctrl, { scroller, win: env.win, now: env.now, emptyText: "", openSettings: (name) => openInNewTab(env, "settings.html#" + name) });
    scroller.appendChild(messages.el);
    const panelDrafts = new Map();
    const SIDEPANEL_DRAFT_KEY = "naru.sidepanel.unsentDraft.v1";
    const sessionArea = !mini ? env.chrome?.storage?.session || null : null;
    let draftSaveTimer = null;
    const persistSidepanelDraft = () => {
      if (!sessionArea) return;
      const value = String(composer.input.value || "");
      if (value) void sessionArea.set({ [SIDEPANEL_DRAFT_KEY]: { text: value } }).catch?.(() => {});
      else void sessionArea.remove?.(SIDEPANEL_DRAFT_KEY)?.catch?.(() => {});
    };
    const clearSidepanelDraft = () => {
      if (draftSaveTimer !== null) { env.win.clearTimeout?.(draftSaveTimer); draftSaveTimer = null; }
      if (sessionArea) void sessionArea.remove?.(SIDEPANEL_DRAFT_KEY)?.catch?.(() => {});
    };
    const composer = V.composer(doc, ctrl, { rows: "2", win: env.win, now: env.now, chrome: env.chrome, allowRegion: true, openSettings: composerSettings(env), panelDrafts, onSent: () => { clearSidepanelDraft(); ctrl.sent(); } });
    const queue = V.queueView(doc, ctrl);
    const tools = V.agentControls(doc, ctrl, { win: env.win });
    tools.watchComposer(composer.el);
    const activity = V.agentActivity(doc, ctrl, { win: env.win, now: env.now, scroller });
    scroller.appendChild(activity.el);
    const wordmark = h(doc, "p", { cls: "panel-wordmark", text: "나루", attrs: { "aria-hidden": "true", "data-role": "wordmark" } });
    wordmark.hidden = true;
    const panelEmptyBrand = h(doc, "div", { cls: "panel-empty-brand", attrs: { "aria-hidden": "true" } }, [
      r.NaruIcons?.brandMark ? r.NaruIcons.brandMark(doc, { size: 36 }) : null,
      wordmark,
      h(doc, "span", { cls: "panel-empty-sub", text: "현재 페이지에 대해 무엇이든 물어보세요" }),
    ].filter(Boolean));
    panelEmptyBrand.hidden = true;
    const stage = h(doc, "div", { cls: "panel-stage" }, [scroller, panelEmptyBrand]);
    const iconButton = (name, label, role, onClick) => h(doc, "button", { cls: "ui-button ui-button--icon", attrs: { type: "button", "aria-label": label, title: label, "data-role": role }, on: { click: onClick } }, [T.icon(doc, name, 16)]);
    const newButton = iconButton("new-chat", "새 대화", "new-conversation", () => ctrl.send(V.newConversationCommand(ctrl.snapshot().ai, env.win, null)));
    const transfer = mini ? miniDraftTransfer(env, composer.input, () => ctrl.snapshot().ai.workspace.active_id) : null;
    const fullButton = mini
      ? iconButton("open-tab", "전체 대화로 열기", "open-full", async () => {
        const text = composer.input.value;
        if (!text.trim()) {
          const id = ctrl.snapshot().ai.workspace.active_id;
          fullButton.disabled = true;
          const opened = await askWorker(env, MINI_CHAT_FULL_MESSAGE);
          fullButton.disabled = false;
          if (opened && composer.input.value === text && ctrl.snapshot().ai.workspace.active_id === id) env.win.close();
          return;
        }
        const nonce = newDraftNonce(env);
        if (!nonce || !transfer) return; // no safe way to carry it: the popup and its text stay
        const p = transfer.begin(text, nonce);
        fullButton.disabled = true;
        const reply = await workerReply(env, { type: MINI_CHAT_FULL_MESSAGE, nonce });
        fullButton.disabled = false;
        if (reply?.ok === true && Number.isInteger(reply.tabId)) transfer.attach(p, reply.tabId);
        else transfer.cancel(p); // not opened: the text stays here, nothing is left behind
      })
      : iconButton("open-tab", "전체 화면에서 열기", "open-full", () => openInNewTab(env, "conversation.html"));
    const isFramedPanel = String(env.win?.location?.search || "").includes("framed=1");
    const closeButton = iconButton("close", "닫기", "close-panel", () => {
      if (isFramedPanel && typeof env.api === "function") {
        void env.api("POST", "/v1/frame", { action: "set_sidepanel_open", open: false }).then((reply) => {
          if (!(reply && (reply.ok || (reply.json && reply.json.ok)))) env.win.close();
        }).catch(() => env.win.close());
        return;
      }
      env.win.close();
    });
    const nav = sideChat.createNavigation(doc, ctrl, env.win, (id) => ctrl.open(id));
    const translateBridge =
      typeof env.api?.pageTranslate === "function"
        ? (payload) => env.api.pageTranslate(payload)
        : typeof env.win?.naruApi?.pageTranslate === "function"
          ? (payload) => env.win.naruApi.pageTranslate(payload)
          : null;
    const pageTranslateApi =
      !mini && translateBridge
        ? (env.win?.NaruPageTranslate || r.NaruPageTranslate || (typeof require === "function" ? require("./page_translate.js") : null))
        : null;
    const translateBar = pageTranslateApi
      ? h(doc, "div", { cls: "panel-translate", attrs: { id: "panel-page-translate", "data-role": "panel-page-translate" } })
      : null;
    if (translateBar) translateBar.hidden = true;
    const pageTranslate =
      translateBar && pageTranslateApi && translateBridge
        ? pageTranslateApi.createHostPageTranslateController({
            win: env.win,
            doc,
            container: translateBar,
            requestPageTranslate: translateBridge,
            api: env.api,
          })
        : null;
    const setTranslateBarOpen = (open) => {
      if (!translateBar || !translateToggleBtn) return;
      const nextOpen = Boolean(open);
      translateBar.hidden = !nextOpen;
      translateToggleBtn.setAttribute("aria-expanded", String(nextOpen));
    };
    const translateToggleBtn = translateBar
      ? iconButton("globe", "페이지 번역", "panel-translate-toggle", () => {
        setTranslateBarOpen(translateBar.hidden);
      })
      : null;
    if (translateToggleBtn) {
      translateToggleBtn.setAttribute("aria-expanded", "false");
      translateToggleBtn.setAttribute("aria-controls", "panel-page-translate");
    }
    const headBrand = r.NaruIcons?.brandMark ? r.NaruIcons.brandMark(doc, { size: 18 }) : null;
    const head = h(doc, "header", { cls: "panel-head", attrs: { "data-role": "panel-head" } }, [
      headBrand,
      switcher.el,
      nav.current,
      newButton,
      nav.menuHost,
      ...(translateToggleBtn ? [translateToggleBtn] : []),
      fullButton,
      closeButton,
    ].filter(Boolean));
    const child = V.subagentNotice(doc, ctrl);
    // Shown only when a tab change was passed over because the composer holds unsent content.
    const holdNote = h(doc, "p", { cls: "muted", text: "작성 중인 내용이 있어 현재 대화를 유지했습니다.", attrs: { role: "status", "data-role": "panel-tab-hold" } });
    holdNote.hidden = true;
    const chat = h(doc, "div", { cls: "panel-chat", attrs: { id: "panel-chat", "data-role": "panel-chat" } }, [picker.el, bar.el, child.el, stage, tools.el, queue.el, holdNote, composer.el]);
    doc.getElementById("app").appendChild(
      h(doc, "div", { cls: "panel-layout", attrs: mini ? { "data-role": "mini-chat" } : {} }, [
        head,
        ...(translateBar ? [translateBar] : []),
        chat,
      ])
    );
    const statusPromise = pageTranslate?.refreshStatus?.();
    if (statusPromise && typeof statusPromise.then === "function") {
      void statusPromise.then((res) => {
        if (res && res.state === "translated") {
          setTranslateBarOpen(true);
        }
      }).catch(() => {});
    }
    panelBeacon(env);

    // Non-OTR host web selection context menu -> SidePanel composer consumer.
    const selPromptApi =
      !mini && typeof env.api?.selectionPrompt === "function"
        ? (p) => env.api.selectionPrompt(p)
        : !mini && typeof env.win?.naruApi?.selectionPrompt === "function"
          ? (p) => env.win.naruApi.selectionPrompt(p)
          : null;
    if (selPromptApi) {
      let lastConsumedSeq = 0;
      let selPolling = false;
      let selQueued = false;
      let selStopped = false;
      const pollSelectionPrompt = async () => {
        if (selStopped || env.doc.visibilityState === "hidden") return;
        if (selPolling) {
          selQueued = true;
          return;
        }
        selPolling = true;
        try {
          do {
            selQueued = false;
            const reply = await selPromptApi({ action: "peek" });
            const pending = reply && reply.ok && reply.pending;
            if (!selStopped && pending && typeof pending.seq === "number" && pending.seq > lastConsumedSeq && typeof pending.prompt === "string") {
              const consumed = await selPromptApi({ action: "consume", seq: pending.seq }).catch(() => null);
              if (!consumed || consumed.ok !== true || consumed.consumed !== true) continue;
              lastConsumedSeq = pending.seq;
              const current = String(composer.input.value || "");
              const nextText = current.trim()
                ? `${current.replace(/\s+$/, "")}\n\n${pending.prompt}`
                : pending.prompt;
              composer.fill(nextText);
              composer.input.focus?.();
            }
          } while (!selStopped && selQueued && env.doc.visibilityState !== "hidden");
        } catch {
          // Ignore transient host errors on selection prompt polling.
        } finally {
          selPolling = false;
        }
      };
      let lastInnerWidth = typeof env.win.innerWidth === "number" ? env.win.innerWidth : 0;
      const onVis = () => { if (env.doc.visibilityState !== "hidden") void pollSelectionPrompt(); };
      const onResize = () => {
        const nextWidth = typeof env.win.innerWidth === "number" ? env.win.innerWidth : 0;
        const reopened = lastInnerWidth <= 0 && nextWidth > 0;
        lastInnerWidth = nextWidth;
        if (reopened) void pollSelectionPrompt();
      };
      if (typeof doc.addEventListener === "function") doc.addEventListener("visibilitychange", onVis);
      if (typeof env.win.addEventListener === "function") {
        env.win.addEventListener("naru:selection-prompt", pollSelectionPrompt);
        env.win.addEventListener("focus", pollSelectionPrompt);
        env.win.addEventListener("resize", onResize);
        env.win.addEventListener("pagehide", () => {
          selStopped = true;
          if (typeof doc.removeEventListener === "function") doc.removeEventListener("visibilitychange", onVis);
          env.win.removeEventListener?.("naru:selection-prompt", pollSelectionPrompt);
          env.win.removeEventListener?.("focus", pollSelectionPrompt);
          env.win.removeEventListener?.("resize", onResize);
        });
      }
      void pollSelectionPrompt();
    }
    const panelHeader = { render: (snap) => {
      const { ai } = snap;
      const side = ai.sidePanel?.sideChat === true;
      switcher.el.hidden = side;
      newButton.hidden = side;
      const status = ai.session?.status;
      newButton.disabled = !ai.workspace.ready || ai.running || ai.agent.running || status === "running" || status === "suspended" || ctrl.panel().submitting;
      fullButton.hidden = side || ai.workspace.active_id !== base.snapshot().ai.workspace.active_id;
    } };
    const emptyMark = { render: (snap) => {
      const hideMark = snap.loaded !== true || V.started(snap.ai);
      wordmark.hidden = hideMark;
      panelEmptyBrand.hidden = hideMark;
    } };
    V.bind(ctrl, [bar, switcher, picker, pickerGate(picker), messages, activity, tools, queue, composer, child, panelHeader, nav, emptyMark, readMarker(env, ctrl)]);
    // Never the mini chat: only the side panel of an ordinary window follows its tabs (PANEL_TAB_KEY).
    const tabFollow = mini || typeof sideChat.createTabFollower !== "function" ? null : panelTabFollow(env, sideChat.createTabFollower(ctrl, {
      isEmpty: () => composer.input.value === "" && (typeof composer.isEmpty !== "function" || composer.isEmpty()),
      pendingDraft: (key) => key !== ctrl.snapshot().ai.workspace.active_id && !!panelDrafts.get(key)?.text,
      hold: (on) => { holdNote.hidden = !on; },
    }));
    // The note goes once nothing unsent is left (the user sent or cleared it).
    composer.input.addEventListener?.("input", () => {
      if (composer.input.value === "") holdNote.hidden = true;
      if (sessionArea) {
        if (draftSaveTimer !== null) env.win.clearTimeout?.(draftSaveTimer);
        draftSaveTimer = env.win.setTimeout?.(() => { draftSaveTimer = null; persistSidepanelDraft(); }, 250) ?? null;
      }
    });
    if (sessionArea) {
      if (typeof doc.addEventListener === "function") {
        doc.addEventListener("visibilitychange", () => {
          if (doc.visibilityState === "hidden") persistSidepanelDraft();
        });
      }
      env.win.addEventListener?.("pagehide", persistSidepanelDraft);
      void Promise.resolve(sessionArea.get(SIDEPANEL_DRAFT_KEY)).then((got) => {
        const savedText = got && got[SIDEPANEL_DRAFT_KEY] && typeof got[SIDEPANEL_DRAFT_KEY].text === "string"
          ? got[SIDEPANEL_DRAFT_KEY].text
          : "";
        if (savedText && composer.input.value === "") composer.fill(savedText);
      }).catch(() => {});
    }
    if (!mini) listenWhileShown(env, base);
    return pageTranslate ? { ctrl, tabsSwitch: null, tabFollow, pageTranslate } : { ctrl, tabsSwitch: null, tabFollow };
  }

  // ---- settings ------------------------------------------------------------------------

  const settingsCatalog = () => r.NaruSettingsCatalog || require("./settings-catalog.js");
  const settingsUI = () => r.NaruSettingsUI || require("./settings-ui.js");
  const settingsSearch = () => r.NaruSettingsSearch || require("./settings-search.js");
  const settingsOrigin = "chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok";

  function mountDocument(win, render) {
    let disposeView = render();
    function hide() {
      disposeView?.();
      disposeView = null;
    }
    function show(event) {
      if (event.persisted && !disposeView) disposeView = render();
    }
    win.addEventListener("pagehide", hide);
    win.addEventListener("pageshow", show);
    return { dispose() {
      win.removeEventListener?.("pagehide", hide);
      win.removeEventListener?.("pageshow", show);
      hide();
    } };
  }

  function ownedSettingsDocument(env) {
    const { win, chrome } = env;
    return win.top === win && win.location.origin === settingsOrigin &&
      win.location.pathname === "/settings.html" && chrome.extension?.inIncognitoContext !== true;
  }

  function routeController(env, context) {
    const ctrl = start(env);
    context.own(() => ctrl.stop());
    return ctrl;
  }

  const PENDING_DURABLE_KEY = "naru_pending_durable_url";
  const DURABLE_HANDOFF_FRAGMENT = "#general&download-handoff=";
  const DURABLE_HANDOFF_UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

  function mountDownloadHandoff(env, { main, signal, own }, explicit) {
    const { doc, win, chrome, handoffReads } = env;
    const input = h(doc, "input", { cls: "ui-input", attrs: {
      id: "dq-url", type: "url", "aria-label": "백그라운드 다운로드 주소", "data-role": "durable-download-url",
      autocomplete: "off", spellcheck: "false",
    } });
    const status = h(doc, "p", { cls: "settings-note", attrs: { id: "dq-prepare-status", role: "status", "data-role": "durable-download-status" } });
    const open = h(doc, "button", { text: "다운로드 관리 열기", cls: "ui-button", attrs: {
      id: "dq-prepare-background", type: "button", "data-role": "open-durable-downloads",
    } });
    const handoff = h(doc, "div", { cls: "settings-content-section", attrs: { "data-role": "durable-download-handoff" } },
      [h(doc, "h2", { cls: "settings-content-heading", text: "중단된 다운로드 다시 받기" }), input, open, status]);
    function show() {
      if (handoff.parentNode) return;
      main.appendChild(handoff);
      const transfer = r.NaruDownloadHandoff || require("./download-handoff.js");
      const { runtime, tabs } = chrome;
      if (!runtime?.onMessage) return;
      transfer.mountSource({ doc, tabs, runtime: {
        id: runtime.id, getURL: (path) => runtime.getURL(path), onMessage: { addListener(listener) {
          runtime.onMessage.addListener(listener);
          own(() => runtime.onMessage.removeListener(listener));
        } },
      }, win: {
        crypto: win.crypto, setTimeout: win.setTimeout.bind(win), clearTimeout: win.clearTimeout.bind(win),
        addEventListener(_type, cleanup) { own(cleanup); },
      } });
    }
    if (explicit) show();

    const storage = chrome.storage?.session;
    let lastHash;
    function activeKey() {
      if (signal.aborted || !ownedSettingsDocument(env)) return null;
      const hash = win.location.hash;
      if (hash === (explicit ? "#downloads" : "#general")) return PENDING_DURABLE_KEY;
      if (explicit || !hash.startsWith(DURABLE_HANDOFF_FRAGMENT)) return null;
      const token = hash.slice(DURABLE_HANDOFF_FRAGMENT.length);
      return DURABLE_HANDOFF_UUID.test(token) ? `${PENDING_DURABLE_KEY}:${token}` : null;
    }

    async function consume(key) {
      if (!storage || activeKey() !== key) return;
      const pending = handoffReads.get(key);
      if (pending) {
        // A write can notify us while an earlier read still holds an empty snapshot.
        pending.retry = () => { void consume(key); };
        return;
      }
      const read = { retry: /** @type {(() => void) | null} */ (null) };
      handoffReads.set(key, read);
      try {
        const draft = (await storage.get(key))?.[key];
        if (activeKey() !== key) return;
        const legacy = key === PENDING_DURABLE_KEY;
        // The navigation marker identifies the recipient. These are host IDs.
        if (!legacy && (!draft || typeof draft !== "object" || Array.isArray(draft) ||
            !Number.isSafeInteger(draft.targetTabId) || draft.targetTabId <= 0 ||
            !Number.isSafeInteger(draft.windowId) || draft.windowId <= 0)) return;
        const raw = legacy ? draft : draft.url;
        if (typeof raw !== "string") return;
        const text = raw.trim();
        if (!text || text.length > 2048 || /[\u0000-\u001F\u007F-\u009F\u200B-\u200F\u202A-\u202E\u2060-\u206F\uFEFF]/.test(text)) return;
        const url = new URL(text);
        if (!["http:", "https:"].includes(url.protocol) || !url.hostname) return;
        url.username = "";
        url.password = "";
        if (url.href.length > 2048) return;
        await storage.remove(key);
        read.retry = null;
        if (activeKey() !== key) return;
        input.value = url.href;
        status.textContent = "중단된 다운로드 주소를 불러왔습니다. 확인 후 다운로드 관리에서 시작하세요.";
        show();
        if (!legacy) {
          win.history.replaceState(win.history.state, "", "#general");
          lastHash = win.location.hash;
        }
      } catch { /* Unavailable session storage or a malformed handoff. */ }
      finally {
        handoffReads.delete(key);
        read.retry?.();
      }
    }

    function syncLocation() {
      const hash = win.location.hash;
      if (lastHash === hash) return;
      lastHash = hash;
      const key = activeKey();
      if (!key) return;
      if (key !== PENDING_DURABLE_KEY && input.value) {
        input.value = "";
        status.textContent = "";
      }
      void consume(key);
    }

    const changes = chrome.storage?.onChanged;
    function onChange(values, area) {
      if (area !== "session") return;
      const key = activeKey();
      if (key && values?.[key]?.newValue !== undefined) void consume(key);
    }
    changes?.addListener(onChange);
    own(() => changes?.removeListener?.(onChange));
    // General-to-General hash changes reuse the current settings page scope.
    win.addEventListener?.("hashchange", syncLocation);
    win.addEventListener?.("popstate", syncLocation);
    own(() => {
      win.removeEventListener?.("hashchange", syncLocation);
      win.removeEventListener?.("popstate", syncLocation);
    });
    syncLocation();
    if (explicit) input.focus({ preventScroll: true });
  }

  function settingsLink({ doc, navigate, signal }, href, text, cls) {
    return h(doc, "a", { cls, text, attrs: { href }, on: { click(event) {
      if (signal.aborted || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.button > 0) return;
      event.preventDefault();
      return navigate(href);
    } } });
  }

  function mountAdvancedHeading(route, context, title) {
    const { doc, main } = context;
    const parent = settingsCatalog().GROUPS.flatMap(({ pages }) => pages).find(({ id }) => id === route.legacySection);
    main.appendChild(h(doc, "h1", { cls: "settings-content-title", attrs: { id: route.id + "-title" } }, [
      settingsLink(context, "#" + parent.id, parent.label),
      h(doc, "span", { text: " › ", attrs: { "aria-hidden": "true" } }),
      h(doc, "span", { text: title }),
    ]));
  }

  async function mountMemoryTools(route, context, env) {
    const { doc, main, own, signal } = context;
    const { memoryToolsView } = await import("./ai/memory.js");
    if (signal.aborted) return;
    const ctrl = routeController(env, context);
    const view = memoryToolsView(doc, ctrl, {
      win: env.win, signal,
      onOpenConversation: (_id, target) => { if (!signal.aborted) return showConversationPage(env, target, signal); },
    });
    main.appendChild(h(doc, "section", { cls: "settings-section", attrs: { id: route.id, "aria-labelledby": "memory-tools-title" } }, [view.el]));
    own(V.bind(ctrl, [view]));
  }

  function mountLegacySettings(route, context, env) {
    const { doc, main, own, signal } = context;
    switch (route.id) {
      case "agent-controls":
        mountAdvancedHeading(route, context, "고급 에이전트 설정");
        return (r.NaruSettingsAgents || require("./settings-agents.js")).mountAgentControls(context, { ctrl: routeController(env, context), aiView: V });
      case "memory-tools":
        mountAdvancedHeading(route, context, "고급 메모리 관리");
        return mountMemoryTools(route, context, env);
      case "conversations": {
        const ctrl = routeController(env, context);
        const timers = new Set();
        const win = {
          setTimeout(fn, delay) {
            if (signal.aborted) return;
            const id = env.win.setTimeout(() => { timers.delete(id); if (!signal.aborted) fn(); }, delay);
            timers.add(id);
            return id;
          },
          clearTimeout(id) { timers.delete(id); env.win.clearTimeout(id); },
        };
        own(() => { for (const timer of timers) win.clearTimeout(timer); });
        const list = V.conversationList(doc, ctrl, { ui: { projectId: null }, win,
          onOpen: () => { if (!signal.aborted) return navigateHere(env, "conversation.html"); } });
        main.appendChild(section(doc, "대화 목록", [list.el], "conversations"));
        own(V.bind(ctrl, [list]));
        break;
      }
      case "extensions": {
        const extensionSettings = r.NaruExtensionsSettings || require("./extensions-settings.js");
        const panel = extensionSettings.create(doc, env, { showTitle: false });
        main.appendChild(section(doc, "확장 프로그램", [panel.el], "extensions"));
        if (route.legacyTarget) {
          panel.el.setAttribute("tabindex", "-1");
          panel.el.focus({ preventScroll: true });
          panel.el.scrollIntoView?.({ block: "nearest" });
        }
        void panel.load();
        break;
      }
      case "devices":
      case "devices-extensions": {
        const extensionSettings = r.NaruExtensionsSettings || require("./extensions-settings.js");
        const panel = extensionSettings.create(doc, env);
        const tools = [
          ["device-management.html", "내 기기 관리"], ["cloud-sync.html", "기기 간 동기화"],
          ["vault.html", "나루 금고"], ["usage-report.html", "AI 토큰 사용량"],
          ["conversation-share.html", "대화 공유 링크 관리"], ["context-activity.html", "활동 기록"],
          ["remote-tasks.html", "원격 작업"], ["terminal.html", "프로젝트 터미널"],
        ].map(([href, text]) => h(doc, "a", { cls: "ui-row", text, attrs: { href } }));
        if (route.id === "devices") {
          const personal = r.NaruSettingsPersonal || require("./settings-personal.js");
          tools.push(...personal.createDevicesExtras(context, env), settingsLink(context, "#migration", "대화 옮기기", "ui-row"));
        }
        main.appendChild(section(doc, "기기 관리", [h(doc, "div", { cls: "ui-settings-card" }, tools), panel.el], "devices"));
        if (route.legacyTarget) {
          panel.el.setAttribute("tabindex", "-1");
          panel.el.focus({ preventScroll: true });
          panel.el.scrollIntoView?.({ block: "nearest" });
        }
        void panel.load();
        break;
      }
      case "downloads":
        mountDownloadHandoff(env, context, true);
        break;
      case "profiles":
        main.appendChild(section(doc, "프로필", [
          h(doc, "a", { cls: "ui-row", text: "프로필 관리 열기", attrs: { href: "profiles.html", "data-role": "open-profiles" } }),
          h(doc, "a", { cls: "ui-row", text: "나루 CLI 사용법", attrs: { href: "profile-cli.html" } }),
        ], "profiles"));
        break;
      case "import":
        main.appendChild(importSection(env, context).el);
        break;
      case "migration": {
        const ctrl = routeController(env, context);
        const recovery = migrationSection(env, ctrl, signal);
        main.appendChild(recovery.el);
        own(V.bind(ctrl, [recovery]));
        break;
      }
    }
  }

  function mountBetaAccountGuide({ doc, main, own, signal }, { api, win }) {
    let disposeGuide;
    const navigation = win.navigation;
    function sync() {
      if (signal.aborted) return;
      if (win.location.hash !== "#models/providers" || win.history.state?.betaWelcome !== true) {
        disposeGuide?.();
        disposeGuide = null;
      } else if (!disposeGuide) {
        const welcome = r.NaruBetaWelcome || require("./beta-welcome.js");
        const guideWin = { localStorage: win.localStorage, location: { search: "?beta-welcome=1" } };
        const guide = welcome.accounts({ doc, win: guideWin });
        guide.render({ loaded: false, ai: V.normalizeAi(null) });
        const unsubscribe = api.subscribe((state) => {
          if (!signal.aborted) guide.render({ loaded: true, ai: V.normalizeAi(state.ai) });
        });
        main.insertBefore(guide.el, main.children[1] || null);
        disposeGuide = () => { unsubscribe(); main.removeChild(guide.el); };
      }
    }
    win.addEventListener("popstate", sync);
    win.addEventListener("hashchange", sync);
    navigation?.addEventListener("currententrychange", sync);
    own(() => {
      win.removeEventListener("popstate", sync);
      win.removeEventListener("hashchange", sync);
      navigation?.removeEventListener("currententrychange", sync);
      disposeGuide?.();
    });
    sync();
  }

  function mountSettingsPage(route, context, env) {
    const { main, own, signal } = context;
    const { pageId } = route;
    switch (pageId) {
      case "general":
      case "appearance":
      case "privacy":
      case "site-permissions": {
        const personal = r.NaruSettingsPersonal || require("./settings-personal.js");
        const mounted = personal.mountPage(route, context, env);
        if (pageId === "general") mountDownloadHandoff(env, context, false);
        return mounted;
      }
      case "agents":
      case "models": {
        const agents = r.NaruSettingsAgents || require("./settings-agents.js");
        const mounted = agents.mountPage(route, context, { ...env, aiView: V });
        if (pageId === "models") mountBetaAccountGuide(context, env);
        return mounted;
      }
      case "projects":
      case "routines":
      case "archived-chats":
        return (env.settingsWork || require("./settings-work.js")).mountPage(route, context, env);
      case "plugins":
      case "memory":
      case "memory-history":
      case "memory-configure": {
        const knowledge = r.NaruSettingsKnowledge || require("./settings-knowledge.js");
        const ctrl = routeController(env, context);
        return knowledge.mountPage(route, context, { ...env, ctrl,
          onOpenConversation: (_id, target) => { if (!signal.aborted) return showConversationPage(env, target, signal); } });
      }
      case "channels":
        return (r.NaruSettingsChannels || require("./settings-channels.js")).mountPage(route, context, {
          ...env, async openPage(page) {
            if (signal.aborted) return;
            const result = await env.api?.("POST", "/v1/frame", { action: "open_naru_page", page }, signal);
            if (result?.json?.ok !== true) throw new Error("연결된 대화를 열지 못했습니다.");
          },
        });
      case "developers":
      case "mini-popup":
        return (r.NaruSettingsDevelopers || require("./settings-developers.js")).mountPage(route, context, env);
    }
  }

  function settings(env) {
    const { doc, win } = env;
    const { PROTECTED_PATHS, createAvailability, resolveRoute } = settingsCatalog();
    const app = doc.getElementById("app");
    /** @type {Map<string, { retry: (() => void) | null }>} */
    const handoffReads = new Map();
    let storage = null;
    if (ownedSettingsDocument(env)) {
      try {
        storage = win.localStorage || null;
      } catch {
        storage = null;
      }
    }
    const availability = createAvailability({
      canSetDefaultBrowser: ownedSettingsDocument(env),
      separateEpisodicConsent: true,
    }, storage);
    const isAvailable = (condition) => availability.isAvailable(condition);
    const availabilityVersion = (condition) => availability.version(condition);
    return mountDocument(win, () => {
      if (win.top !== win) return null;
      let view;
      let removeComposition;
      let disposed = false;
      const setAvailable = (condition, value, options) => {
        const changed = availability.set(condition, value, options);
        if (!disposed && changed) view?.search.refresh();
      };
      const onStorage = (event) => {
        if (!disposed && availability.syncStorage(event)) view?.search.refresh();
      };
      function disposeView() {
        disposed = true;
        removeComposition?.();
        view?.dispose();
        win.removeEventListener?.("popstate", normalizeLocation);
        win.removeEventListener?.("hashchange", normalizeLocation);
        win.removeEventListener?.("storage", onStorage);
      }
      function normalizeLocation() {
        const hash = win.location.hash;
        const route = resolveRoute(hash === "#settings-passwords" ? "#passwords" : hash);
        if (Object.hasOwn(PROTECTED_PATHS, route.pageId)) {
          disposeView();
          win.location.replace(PROTECTED_PATHS[route.pageId]);
          return true;
        }
        if (route.replace) {
          const { pageId, tabId, sectionId, rowId } = route;
          const state = { ...win.history.state, naruSettings: { pageId, tabId, sectionId, rowId } };
          if (win.location.search === "?beta-welcome=1" && hash === "#accounts") {
            state.betaWelcome = true;
            win.history.replaceState(state, "", route.href);
          } else {
            win.history.replaceState(state, "", "#" + route.href.split("#")[1]);
          }
        }
        return false;
      }
      if (normalizeLocation()) return null;
      win.addEventListener("popstate", normalizeLocation);
      win.addEventListener("hashchange", normalizeLocation);
      win.addEventListener?.("storage", onStorage);
      const withRoute = (context) => ({ ...env, isAvailable, setAvailable, availabilityVersion, handoffReads, signal: context.signal,
        /** @param {import("./types/naru-api.d.ts").SettingsPageTarget} target */
        async openPage(target) {
          if (context.signal.aborted) return;
          const controls = env.api?.settingsControls;
          return typeof controls?.openPage === "function"
            ? controls.openPage(target)
            : controls?.({ op: "open_page", target });
        },
      });
      view = settingsUI().mount(app, { doc, win, isAvailable,
        mountPage: (route, context) => mountSettingsPage(route, context, withRoute(context)),
        mountLegacy: (route, context) => mountLegacySettings(route, context, withRoute(context)),
        onError: () => app.querySelector?.("main")?.appendChild(h(doc, "p", { cls: "notice is-error",
          text: "설정을 불러오지 못했습니다.", attrs: { role: "alert" } })),
      });
      removeComposition = settingsSearch().bindComposition(view.search.input);
      if (ownedSettingsDocument(env) && typeof env.api?.settingsControls === "function") {
        const readVersions = availability.version();
        void Promise.resolve(env.api.settingsControls({ op: "get_all" })).then((reply) => {
          if (!disposed && reply?.ok === true && availability.applyControls(reply, { versions: readVersions })) view?.search.refresh();
        }).catch(() => {});
      }
      return disposeView;
    });
  }

  const PAGES = { newtab, conversation, sidepanel, minichat: (env) => sidepanel(env, { mini: true }), settings, tasks, routines };

  /** @param {{ settingsWork?: typeof import("./settings-work.js"), [dependency: string]: unknown }} [dependencies] */
  function boot(name, dependencies = {}) {
    const env = { doc: r.document, win: r, chrome: r.chrome, api: r.naruApi, ...dependencies };
    if (name === "routines" && !env.settingsWork) {
      return import("./settings-work.js").then((settingsWork) => routines({ ...env, settingsWork }));
    }
    return PAGES[name](env);
  }

  const api = { boot, PAGES, panelBeacon, startAsk, navigateHere, DRAFT_KEY, readImportSummary, importNoticeText, migrationNoticeText, MIGRATION_DISMISS_KEY, IMPORT_DISMISS_KEY, PREF_MODE_KEY, PREF_COUNT_KEY, PREF_COUNTS, PANEL_TAB_KEY };
  r.NaruPages = api;
  if (typeof module === "object" && module.exports) {
    const { buildRoutineCommand, toLocalDateTime } = require("./ai/routines-state.js");
    module.exports = { ...api, buildRoutineCommand, toLocalDateTime };
  }
})(typeof globalThis !== "undefined" ? globalThis : this);
