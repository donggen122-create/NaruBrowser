// Toolbar badge and Windows notifications for pending approvals and finished runs (C6 tasks).
//
// A conversation of the v1 agent runtime that waits for an approval, a final confirmation or an
// answer to its questions raises the same badge and one notice: `ai.tasks.attention` says which
// conversation waits, with what (`kind`) and for what in one line (`text`); a run of that runtime
// that ended names its conversation in `ai.tasks.last_finished` (docs/CEF_CUTOVER.md 2.2).
// Driven by the host state (`ai.tasks.attention`, `ai.tasks.last_finished`, `ai.agent.approval`):
// a long poll while the service worker is awake plus a `chrome.alarms` wake-up every 5 min that
// fetches the state once. "Looking" = the last focused normal window shows the conversation
// page, or the side panel reported itself visible during the last 5 s.
// Works as a classic script (importScripts) and as a CommonJS module (tests).
(function (root) {
  "use strict";

  const ALARM = "naru-attention";
  const ALARM_PERIOD_MINUTES = 5;
  const PANEL_FRESH_MS = 5000;
  const STORE_KEY = "naru.attention";
  const KEEP = 50;
  const BADGE_COLOR = "#f57c00";
  const ICON = "notification-icon.png";
  const CONVERSATION_PAGE = "conversation.html";

  const TOOL_NAMES = {
    open_tab: "새 백그라운드 탭 열기", navigate: "기존 탭 이동", click: "클릭", fill: "입력", scroll: "스크롤",
  };
  // Statuses that end in an error notification; cancelled/refused are the user's own doing.
  const ERROR_STATUSES = new Set(["failed", "limit_reached", "interrupted", "unknown"]);

  // Not announced: the user's own cancel, a refusal, a skipped run.
  const SILENT_STATUSES = new Set(["cancelled", "refused", "skipped"]);
  const ACTIVE_TASK_STATUSES = new Set(["running", "queued", "waiting_approval", "waiting_confirmation", "waiting_input"]);

  const isString = (value) => typeof value === "string" && value.length > 0;
  const obj = (value) => (value && typeof value === "object" ? value : {});

  function hostOf(url) {
    try { return new URL(url).host; } catch { return ""; }
  }

  function approvalBody(approval) {
    const tool = TOOL_NAMES[approval.tool] || "도구";
    const target = isString(approval.origin) ? hostOf(approval.origin) || approval.origin
      : isString(approval.destination_url) ? hostOf(approval.destination_url)
        : isString(approval.current_url) ? hostOf(approval.current_url) : "";
    return target ? `${tool} · ${target}` : tool;
  }

  // A conversation of the v1 agent runtime that waits for the user (docs/CEF_R4_PERMISSIONS.md 3,
  // docs/CEF_CUTOVER.md 2.2): `ai.tasks.attention` = { approval, conversation_id, kind, text,
  // session: { conversation_id, suspension_id, kind } }. The title is the one of its kind, the
  // message is `text`: the line of the approval card, the title of the confirmation, the first
  // question. A state without `text` gets the fixed line of its kind.
  const WAITING_NOTICES = {
    approval: { title: "나루가 이 동작을 하도록 허용할까요?", message: "대화에서 허용하거나 거절해 주세요." },
    "action-confirmation": { title: "확인이 필요합니다", message: "대화에서 행동을 확인하거나 취소해 주세요." },
    "ask-user-question": { title: "나루가 답을 기다립니다", message: "대화에서 질문에 답해 주세요." },
  };
  // { suspension_id, conversation_id, kind, title, message } of the session that waits, or null.
  function waitingSession(attention) {
    const session = obj(attention.session);
    const kind = isString(attention.kind) ? attention.kind : session.kind;
    const conversationId = isString(attention.conversation_id) ? attention.conversation_id : session.conversation_id;
    const notice = WAITING_NOTICES[kind];
    if (!isString(session.suspension_id) || !isString(conversationId) || !notice) return null;
    const text = isString(attention.text) ? attention.text.trim() : "";
    return { suspension_id: session.suspension_id, conversation_id: conversationId, kind, title: notice.title, message: text || notice.message };
  }

  // `tap(json)` also gets every state, before the decisions (the history bridge, history-bridge.js, answers the searches
  // a run waits for from it); a failure of it never reaches them.
  function createAttention({ chrome, api, now = () => Date.now(), log = (...args) => console.warn(...args), tap = null }) {
    let panelSeenAt = -Infinity;
    let lastBadge = null;
    let stop = null;
    /** @type {Promise<any>} */
    let queue = Promise.resolve();
    let memoryStore = null;

    // ---- remembered ids (survive a service worker restart) -----------------------------

    async function load() {
      const empty = { approvals: [], finished: [], answered: [], notices: {}, approvalNotice: "" };
      let stored = null;
      try {
        if (chrome.storage && chrome.storage.session) stored = (await chrome.storage.session.get(STORE_KEY))[STORE_KEY];
        else stored = memoryStore;
      } catch { stored = memoryStore; }
      const s = obj(stored);
      return {
        approvals: Array.isArray(s.approvals) ? s.approvals.filter(isString) : empty.approvals,
        finished: Array.isArray(s.finished) ? s.finished.filter(isString) : empty.finished,
        answered: Array.isArray(s.answered) ? s.answered.filter(isString) : empty.answered,
        notices: obj(s.notices),
        approvalNotice: isString(s.approvalNotice) ? s.approvalNotice : "",
      };
    }

    async function save(store) {
      store.approvals = store.approvals.slice(-KEEP);
      store.finished = store.finished.slice(-KEEP);
      store.answered = store.answered.slice(-KEEP);
      const keys = Object.keys(store.notices);
      for (const key of keys.slice(0, Math.max(0, keys.length - KEEP))) delete store.notices[key];
      memoryStore = store;
      try {
        if (chrome.storage && chrome.storage.session) await chrome.storage.session.set({ [STORE_KEY]: store });
      } catch (error) { log("naru attention store failed", error); }
    }

    // ---- looking ---------------------------------------------------------------------

    // Not looking when Naru is not the foreground application: that is when a
    // pending approval is most easily missed. A visible side panel or
    // conversation tab only counts while its window has the focus.
    async function isLooking() {
      try {
        const win = await chrome.windows.getLastFocused({ populate: true, windowTypes: ["normal"] });
        if (!win || win.focused !== true) return false;
        if (now() - panelSeenAt <= PANEL_FRESH_MS) return true;
        const active = (win.tabs || []).find((tab) => tab.active);
        const url = active && typeof active.url === "string" ? active.url : "";
        return url.startsWith(chrome.runtime.getURL(CONVERSATION_PAGE));
      } catch {
        return false;
      }
    }

    // ---- decisions -------------------------------------------------------------------

    function conversationFor(ai, runId) {
      const items = Array.isArray(obj(ai.tasks).items) ? ai.tasks.items : [];
      const item = items.find((entry) => entry && entry.run_id === runId);
      if (item && isString(item.conversation_id)) return item.conversation_id;
      return isString(obj(ai.workspace).active_id) ? ai.workspace.active_id : "";
    }

    // The conversation of the run that ended: a run of the v1 agent runtime names it itself.
    function finishedConversation(ai, last) {
      return isString(last.conversation_id) ? last.conversation_id : conversationFor(ai, last.run_id);
    }

    // True when the finished task is a routine's run: same conversation as the routine that
    // is running, or that finished within two minutes of the task.
    function isRoutineRun(ai, last) {
      const items = Array.isArray(obj(ai.tasks).items) ? ai.tasks.items : [];
      const conversation = isString(last.conversation_id) ? last.conversation_id
        : obj(items.find((entry) => entry && entry.run_id === last.run_id)).conversation_id;
      if (!isString(conversation)) return false;
      const routines = obj(ai.routines);
      if (obj(routines.running).conversation_id === conversation) return true;
      const finished = obj(routines.last_finished);
      const taskEnd = typeof last.finished_at_ms === "number" ? last.finished_at_ms : now();
      return finished.conversation_id === conversation && typeof finished.finished_at_ms === "number"
        && Math.abs(finished.finished_at_ms - taskEnd) <= 120000;
    }

    // The conversation a routine run wrote to: the finished run itself, the newest history
    // entry, else the routine's own.
    function routineConversation(ai, routineId) {
      const finished = obj(obj(ai.routines).last_finished);
      if (finished.routine_id === routineId && isString(finished.conversation_id)) return finished.conversation_id;
      const items = Array.isArray(obj(ai.routines).items) ? ai.routines.items : [];
      const item = obj(items.find((entry) => entry && entry.id === routineId));
      const history = Array.isArray(item.history) ? item.history : [];
      const fromHistory = history.map((entry) => obj(entry).conversation_id).find(isString);
      if (fromHistory) return fromHistory;
      const own = obj(item.conversation).conversation_id;
      return isString(own) ? own : isString(obj(ai.workspace).active_id) ? ai.workspace.active_id : "";
    }

    // The start of the last answer of a conversation, when the core gives it with the list of conversations
    // (docs/CEF_R11_TASKS.md 2 and 3); empty otherwise.
    function previewOf(ai, conversationId) {
      if (!isString(conversationId)) return "";
      const items = Array.isArray(obj(ai.tasks).items) ? ai.tasks.items : [];
      const item = obj(items.find((entry) => entry && !isString(entry.run_id) && entry.conversation_id === conversationId));
      return isString(item.preview) ? item.preview : "";
    }

    async function setBadge(on) {
      if (lastBadge === on) return;
      lastBadge = on;
      if (on) {
        await chrome.action.setBadgeBackgroundColor({ color: BADGE_COLOR });
        await chrome.action.setBadgeText({ text: "1" });
      } else {
        await chrome.action.setBadgeText({ text: "" });
      }
    }

    async function notify(id, store, conversationId, options) {
      await chrome.notifications.create(id, { type: "basic", iconUrl: chrome.runtime.getURL(ICON), ...options });
      if (conversationId) store.notices[id] = conversationId;
    }

    // The notification settings of the account (docs/CEF_R11_TASKS.md 2): which notices are made, and whether one
    // of a finished run makes a sound. Everything is on until the core says it was turned off (a core that knows
    // nothing of these settings says nothing).
    function noticeSettings(ai) {
      const settings = obj(ai.agent_settings);
      return {
        needsAttention: settings.notify_needs_attention !== false,
        taskCompletions: settings.notify_task_completions !== false,
        routineCompletions: settings.notify_routine_completions !== false,
        completionSound: settings.completion_sound !== false,
        customCompletionSound: isString(settings.completion_sound_file),
      };
    }

    async function completionSoundOptions(wanted) {
      if (!wanted.completionSound) return { silent: true };
      if (wanted.customCompletionSound) {
        try {
          const reply = await api.command({ type: "ai_completion_sound_play" });
          if (reply && reply.ok && (reply.played === true || reply.enabled === false)) return { silent: true };
        } catch (error) { log("naru completion sound failed", error); }
      }
      return {};
    }

    // Returns what was done, for tests and the console.
    async function evaluate(json) {
      const ai = obj(obj(json).ai);
      const tasks = obj(ai.tasks);
      const attention = obj(tasks.attention);
      const approvalPending = attention.approval === true;
      const wanted = noticeSettings(ai);
      const done = { badge: approvalPending, approval: false, finished: false };
      await setBadge(approvalPending);
      const store = await load();
      let dirty = false;

      if (approvalPending) {
        const approval = obj(obj(ai.agent).approval);
        const waiting = waitingSession(attention);
        const key = waiting ? `session:${waiting.suspension_id}`
          : isString(approval.approval_id) ? approval.approval_id : `run:${attention.run_id || ""}`;
        // The badge shows that something waits whatever the settings say; the notice is what can be turned off.
        if (wanted.needsAttention && !store.approvals.includes(key) && !(await isLooking())) {
          const id = `naru-approval-${key}`;
          // A session asks one thing after another: the notice of the question before is withdrawn.
          if (waiting && store.approvalNotice && store.approvalNotice !== id) await chrome.notifications.clear(store.approvalNotice);
          const notice = waiting ? { title: waiting.title, message: waiting.message } : { title: "나루: 승인이 필요합니다", message: approvalBody(approval) };
          await notify(id, store, waiting ? waiting.conversation_id : conversationFor(ai, attention.run_id), {
            ...notice, requireInteraction: true, priority: 2,
            ...(await completionSoundOptions(wanted)),
          });
          store.approvals.push(key);
          store.approvalNotice = id;
          done.approval = true;
          dirty = true;
        }
      } else if (store.approvalNotice) {
        await chrome.notifications.clear(store.approvalNotice);
        store.approvalNotice = "";
        dirty = true;
      }

      const last = obj(tasks.last_finished);
      if (isString(last.run_id) && !store.finished.includes(last.run_id)) {
        // The user watched it end: nothing to tell. Otherwise one notice per run.
        const looking = await isLooking();
        // A routine's read run also ends as a task; the routine notice below covers it.
        if (wanted.taskCompletions && !looking && !isRoutineRun(ai, last) && last.status !== "cancelled" && last.status !== "refused") {
          const failed = ERROR_STATUSES.has(last.status);
          const conversation = finishedConversation(ai, last);
          // A run that ended well says what it answered: the title of the conversation over the start of the answer.
          // Without an answer to show, and for a run that failed, the notice names the conversation.
          const answer = failed ? "" : previewOf(ai, conversation);
          const named = isString(last.title) ? last.title : "작업";
          await notify(`naru-finished-${last.run_id}`, store, conversation, {
            title: failed ? "나루: 오류로 끝났습니다" : answer ? named : "나루: 작업이 끝났습니다",
            message: answer || named,
            ...(await completionSoundOptions(wanted)),
          });
          done.finished = true;
        }
        store.finished.push(last.run_id);
        dirty = true;
      }
      // A routine that finished: one notice per (routine, finish time), same looking rule.
      const routine = obj(obj(ai.routines).last_finished);
      if (isString(routine.routine_id) && typeof routine.finished_at_ms === "number") {
        const key = `routine|${routine.routine_id}|${routine.finished_at_ms}`;
        if (!store.finished.includes(key)) {
          // A routine is announced when the account wants routine notices and the routine itself does (both are on
          // until turned off).
          // A routine with a home conversation is not announced here: what its run found goes to that conversation,
          // and the end of the turn there is the announcement (docs/CEF_R10_ROUTINES.md 6.2). A run that had nothing
          // to pass on is quiet.
          const toHome = isString(routine.home_conversation_id);
          if (!toHome && wanted.routineCompletions && routine.notifications !== false && !(await isLooking()) && !SILENT_STATUSES.has(routine.status)) {
            const name = isString(routine.name) ? routine.name : "이름 없음";
            const ran = routineConversation(ai, routine.routine_id);
            await notify(`naru-routine-${routine.routine_id}-${routine.finished_at_ms}`, store, ran, {
              title: ERROR_STATUSES.has(routine.status) ? `나루: 루틴 '${name}'이 실패했습니다` : `나루: 루틴 '${name}'이 끝났습니다`,
              // The start of what the run answered, when the core gives it.
              message: ERROR_STATUSES.has(routine.status) ? "대화에서 자세한 내용을 확인하세요." : previewOf(ai, ran) || "결과를 대화에서 확인하세요.",
              ...(await completionSoundOptions(wanted)),
            });
            done.routine = true;
          }
          store.finished.push(key);
          dirty = true;
        }
      }
      // A notice an agent asked for with its `notification` tool (docs/CEF_R11_TASKS.md 5): `ai.notice_request` =
      // { id, conversation_id, title, message, require_interaction, silent }. It is shown unless the user looks at
      // that very conversation, and the core is told which with `ai_notice_result`, once for each request.
      const request = obj(ai.notice_request);
      if (isString(request.id) && !store.answered.includes(request.id)) {
        const conversation = isString(request.conversation_id) ? request.conversation_id : "";
        let answer;
        if ((await isLooking()) && (!conversation || conversation === obj(ai.workspace).active_id)) {
          answer = { shown: false, reason: "the user is looking at this conversation" };
        } else if (!isString(request.title) || !isString(request.message)) {
          answer = { shown: false, reason: "the notice has no title or no message" };
        } else {
          try {
            await notify(`naru-agent-${request.id}`, store, conversation, {
              title: request.title, message: request.message,
              ...(request.require_interaction === true ? { requireInteraction: true } : {}),
              ...(request.silent === true ? { silent: true } : {}),
            });
            answer = { shown: true };
          } catch (error) {
            answer = { shown: false, reason: "the notification could not be made" };
          }
        }
        store.answered.push(request.id);
        dirty = true;
        done.notice = answer.shown;
        try {
          await api.command({ type: "ai_notice_result", id: request.id, ...answer });
        } catch (error) { log("naru notice answer failed", error); }
      }
      if (dirty) await save(store);
      return done;
    }

    function hasActiveWork(json) {
      const ai = obj(obj(json).ai);
      const tasks = obj(ai.tasks);
      const attention = obj(tasks.attention);
      if (attention.approval === true || waitingSession(attention)) return true;
      const agent = obj(ai.agent);
      if (agent.running === true || agent.approval) return true;
      if (isString(obj(ai.notice_request).id) || isString(obj(ai.history_request).id)) return true;
      const items = Array.isArray(tasks.items) ? tasks.items : [];
      return items.some((item) => item && ACTIVE_TASK_STATUSES.has(item.status));
    }

    function syncStream(json) {
      if (hasActiveWork(json)) {
        if (!stop && typeof api.subscribe === "function") {
          stop = api.subscribe((next) => { onState(next); }, () => {});
        }
      } else if (stop) {
        try { stop(); } catch {}
        stop = null;
      }
    }

    // States are handled one at a time, so the long poll and the alarm never race.
    function onState(json) {
      syncStream(json);
      const tapFn = /** @type {any} */ (tap);
      if (typeof tapFn === "function") {
        try { Promise.resolve(tapFn(json)).catch((error) => log("naru state tap failed", error)); } catch (error) { log("naru state tap failed", error); }
      }
      queue = queue.then(() => evaluate(json)).catch((error) => { log("naru attention failed", error); });
      return queue;
    }

    async function fetchOnce() {
      let reply;
      try {
        reply = await api("GET", "/v1/state?since=0");
      } catch (error) {
        log("naru attention fetch failed", error);
        return null;
      }
      const json = reply && reply.json;
      if (reply && reply.status === 200 && json && json.ok === true) return onState(json);
      return null;
    }

    // ---- notification click ----------------------------------------------------------

    async function onClicked(id) {
      const store = await load();
      const conversationId = store.notices[id];
      if (isString(conversationId)) await api.command({ type: "ai_select_conversation", id: conversationId });
      const url = chrome.runtime.getURL(CONVERSATION_PAGE);
      let existing = null;
      try {
        const queried = await chrome.tabs.query({ url });
        existing = Array.isArray(queried) ? queried[0] : null;
      } catch {
        existing = null;
      }
      let windowId;
      let opened = false;
      try {
        if (existing) {
          await chrome.tabs.update(existing.id, { active: true });
          windowId = existing.windowId;
        } else {
          try {
            const lastFocused = chrome.windows?.getLastFocused
              ? await chrome.windows.getLastFocused({ populate: false })
              : null;
            if (lastFocused && lastFocused.type === "normal" && !lastFocused.incognito && typeof lastFocused.id === "number") {
              windowId = lastFocused.id;
            } else if (chrome.windows?.getAll) {
              const all = await chrome.windows.getAll({ populate: false });
              const normal = (Array.isArray(all) ? all : []).find((w) => w && w.type === "normal" && !w.incognito && typeof w.id === "number");
              if (normal) windowId = normal.id;
            }
          } catch {}
          if (typeof windowId === "number") {
            const created = await chrome.tabs.create({ windowId, url, active: true });
            windowId = created && created.windowId;
          } else if (chrome.windows?.create) {
            const win = await chrome.windows.create({ url, type: "normal", focused: true, incognito: false });
            windowId = win && win.id;
          } else {
            const created = await chrome.tabs.create({ url });
            windowId = created && created.windowId;
          }
        }
        if (typeof windowId === "number" && chrome.windows?.update) {
          try { await chrome.windows.update(windowId, { focused: true }); } catch {}
        }
        opened = true;
      } catch (chromeErr) {
        if (typeof api === "function") {
          const reply = await api("POST", "/v1/frame", {
            action: "open_naru_page",
            page: CONVERSATION_PAGE,
          }).catch(() => null);
          if (reply && (reply.status === 200 || reply.ok === true || reply.json?.ok === true)) {
            opened = true;
          }
        }
        if (!opened) throw chromeErr;
      }
      await chrome.notifications.clear(id);
      if (id in store.notices) { delete store.notices[id]; await save(store); }
      return { conversationId: conversationId || null, reused: !!existing };
    }

    // ---- wiring ----------------------------------------------------------------------

    // Listeners are registered synchronously so a wake-up by the event still finds them.
    function install() {
      chrome.notifications.onClicked.addListener((id) => {
        onClicked(id).catch((error) => log("naru notification click failed", error));
      });
      chrome.alarms.onAlarm.addListener((alarm) => {
        if (alarm && alarm.name === ALARM) fetchOnce();
      });
      chrome.runtime.onMessage.addListener((message) => {
        if (message && message.type === "naru:panel-visible") panelSeenAt = now();
        return false;
      });
    }

    // Starts with an initial fetch and the 5 min alarm; keeps a live stream only while AI/task work is active.
    function start() {
      Promise.resolve(chrome.alarms.create(ALARM, { periodInMinutes: ALARM_PERIOD_MINUTES })).catch((error) => log("naru alarm failed", error));
      return fetchOnce();
    }

    return { install, start, onState, fetchOnce, onClicked, evaluate, isLooking, panelVisible: () => { panelSeenAt = now(); } };
  }

  const NaruAttention = { createAttention, ALARM, PANEL_FRESH_MS };
  (/** @type {any} */ (root)).NaruAttention = NaruAttention;
  if (typeof module === "object" && module.exports) module.exports = NaruAttention;
})(typeof globalThis !== "undefined" ? globalThis : this);
