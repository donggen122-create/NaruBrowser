import { button, h, option, reconcile, setText } from "./dom.js";
import { EPISODE_RETENTION, MEMORY, memorySourceTarget, normalizeRecall } from "./memory-state.js";
import { LIMITS, arr, chars, formatCount, nonNegInt, str } from "./shared.js";

// ---- memory text editor (settings add / edit, message "기억하기") ----------------------

// One text box with a character counter, save (and optional cancel) and an in-place error line.
// `onSave(text)` returns the command reply; `onDone` runs after a successful save.
function memoryEditor(doc, prefix, opts = {}) {
  const input = h(doc, "textarea", {
    cls: "memory-input",
    attrs: { rows: opts.rows || "3", maxlength: String(MEMORY.text * 2), "aria-label": opts.label || "기억 내용", "data-role": `${prefix}-text`, ...(opts.placeholder ? { placeholder: opts.placeholder } : {}) },
  });
  const counter = h(doc, "span", { cls: "muted memory-count", attrs: { "data-role": `${prefix}-count` } });
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": `${prefix}-error` } });
  error.hidden = true;
  let sending = false;
  const save = button(doc, opts.saveLabel || "저장", () => submit(), "small-button", `${prefix}-save`);
  const cancel = button(doc, "취소", () => { showError(""); if (opts.onCancel) opts.onCancel(); }, "small-button", `${prefix}-cancel`);
  cancel.hidden = opts.cancelable === false;
  const el = h(doc, "div", { cls: "memory-editor" }, [input, h(doc, "div", { cls: "memory-editor-bar" }, [counter, h(doc, "div", { cls: "row-actions" }, [cancel, save])]), error]);

  function showError(text) { setText(error, text || ""); error.hidden = !text; }
  function sync() {
    const n = chars(input.value);
    setText(counter, `${n} / ${MEMORY.text}`);
    save.disabled = sending || input.value.trim() === "";
  }
  async function submit() {
    const text = input.value.trim();
    if (!text || sending) return;
    if (chars(text) > MEMORY.text) { showError(`기억은 ${MEMORY.text}자까지 저장할 수 있습니다.`); return; }
    sending = true;
    sync();
    let reply;
    try { reply = await opts.onSave(text); } finally { sending = false; }
    if (reply && reply.ok) { showError(""); if (opts.onDone) opts.onDone(); } else showError(str(reply && reply.error, "처리하지 못했습니다."));
    sync();
  }
  input.addEventListener("input", () => { sync(); });
  sync();
  return {
    el, input, save, cancel, showError, sync,
    setValue(text) { input.value = String(text); showError(""); sync(); },
  };
}

// ---- memory (settings "기억" section) -------------------------------------------------

const EXPORT_NAME = "naru-memory.md";
const fmtTime = (ms) => {
  if (ms === null || ms === undefined) return "";
  try { return new Date(ms).toLocaleString("ko-KR"); } catch { return ""; }
};
// One list line per memory: line breaks inside a text become spaces so the file imports back 1:1.
const memoryLine = (text) => `- ${String(text).replace(/\s*[\r\n]+\s*/g, " ").trim()}`;

// ShellCore accepts at most two MiB for an encoded command, including JSON escaping.
const MEMORY_IMPORT_BYTES = 2 * 1024 * 1024;
const importExceedsLimit = (command) => new TextEncoder().encode(JSON.stringify(command)).length > MEMORY_IMPORT_BYTES;
const EPISODE_CONSENT = "이 옵션을 켜면 일반 대화의 응답이 끝난 뒤 질문과 답변 텍스트를 같은 모델에 한 번 더 보냅니다. 모델이 뽑은 사실은 일화 기억에 저장합니다.";

function showFeedback(node, text) {
  setText(node, text || "");
  node.hidden = !text;
}

/** @typedef {ReturnType<typeof memorySourceTarget>} MemorySourceTarget */
/** @typedef {import("./controller.js").HostCommand} HostCommand */
/** @typedef {ReturnType<typeof import("./controller.js").createController>} Controller */

/**
 * @param {Pick<Controller, "send">} ctrl
 * @param {{ signal?: AbortSignal, onOpenConversation?: (id: string, target: MemorySourceTarget) => void | Promise<void> }} options
 */
async function openMemorySource(ctrl, { signal, onOpenConversation }, conversationId, target, error) {
  if (signal?.aborted) return;
  const reply = await ctrl.send({ type: "ai_select_conversation", id: conversationId });
  if (signal?.aborted) return;
  showFeedback(error, reply.ok ? "" : str(reply.error, "대화를 열지 못했습니다."));
  if (!reply.ok) return;
  try {
    await onOpenConversation?.(conversationId, target);
  } catch {
    if (!signal?.aborted) showFeedback(error, "대화를 열지 못했습니다.");
  }
}

function episodicMemoryView(doc, { run, show, openSource, overview = false }) {
  const toggle = h(doc, "input", { attrs: { type: "checkbox", "aria-describedby": "episode-disclosure episode-availability", "data-role": "episode-enable" } });
  const toggleLine = h(doc, "label", { cls: "memory-enable-line" }, [toggle, h(doc, "span", { text: "대화에서 일화 기억 추출" })]);
  const disclosure = h(doc, "p", { cls: "muted", text: EPISODE_CONSENT + " 이후 질문에 사용하려면 항목에서 ‘기억에 추가’를 누르거나 ‘질문에 관련 기억 자동 반영’을 켜세요.", attrs: { id: "episode-disclosure" } });
  const availability = h(doc, "p", { cls: "muted", attrs: { id: "episode-availability", "data-role": "episode-availability" } });
  const retention = h(doc, "select", { attrs: { "data-role": "episode-retention" } }, EPISODE_RETENTION.map((days) => option(doc, String(days), days ? `${days}일` : "기간 제한 없음")));
  const retentionLine = h(doc, "label", { cls: "memory-enable-line" }, [h(doc, "span", { text: "일화 기억 보관 기간" }), retention]);
  const stateError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "episode-error" } });
  const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "episode-message" } });
  const status = h(doc, "p", { cls: "notice", attrs: { role: "status", "data-role": "episode-status" } });
  message.hidden = true;
  status.hidden = true;
  const empty = h(doc, "p", { cls: "muted", attrs: { "data-role": "episode-empty" } });
  const list = h(doc, "ul", { cls: "memory-list", attrs: { "data-role": "episode-list" } });
  const el = h(doc, "section", { cls: "memory-import", attrs: { "aria-labelledby": "episode-heading" } }, [
    h(doc, "h3", { cls: overview ? "settings-content-heading" : "", text: "일화 기억", attrs: { id: "episode-heading" } }),
    ...(overview ? [] : [toggleLine, disclosure, availability, retentionLine]), stateError, message, status, empty, list,
  ]);

  async function act(command, success = "") {
    show(status, "");
    const reply = await run(command, message);
    if (reply.ok) show(status, success);
  }
  toggle.addEventListener("change", () => {
    if (!toggle.disabled) return act({ type: "ai_episode_enable", enabled: toggle.checked });
  });
  retention.addEventListener("change", () => {
    const days = EPISODE_RETENTION.find((value) => String(value) === retention.value);
    if (days !== undefined) return act({ type: "ai_episode_retention", days });
  });

  const entries = new Map();
  function makeEntry(item) {
    const entry = { item };
    entry.text = h(doc, "div", { cls: "memory-text", attrs: { "data-role": "episode-text", dir: "auto" } });
    entry.time = h(doc, "span", { attrs: { "data-role": "episode-time" } });
    entry.source = button(doc, "출처 메시지 열기", () => {
      const { conversation_id: conversationId, row_id: rowId, row_at: at } = entry.item;
      if (conversationId && rowId !== null && at !== null) return openSource(conversationId, { conversationId, rowId, at }, message);
    }, "text-button", "episode-source-link");
    const remember = button(doc, "기억에 추가", () => act({ type: "ai_episode_remember", id: item.id }, "이후 질문에 사용할 기억에 추가했습니다."), "small-button", "episode-remember");
    const remove = button(doc, "영구 삭제", () => act({ type: "ai_episode_delete", id: item.id }), "small-button is-danger", "episode-delete");
    const meta = h(doc, "div", { cls: "memory-meta" }, [entry.time, entry.source]);
    entry.row = h(doc, "li", { cls: "memory-row", attrs: { "data-id": item.id } }, [
      entry.text, meta, h(doc, "div", { cls: "row-actions" }, [remember, remove]),
    ]);
    return entry;
  }

  function render(ai, matches) {
    const { episodes } = ai;
    toggle.checked = episodes.enabled;
    toggle.disabled = !ai.memory.enabled || !ai.agent_settings;
    show(availability, !ai.memory.enabled ? "기억 사용을 켜야 대화에서 일화 기억을 추출할 수 있습니다." : !ai.agent_settings ? "일화 기억 추출은 v1 대화에서 지원합니다." : "");
    retention.value = String(episodes.retention_days);
    show(stateError, episodes.error);

    const ids = new Set(episodes.items.map((item) => item.id));
    for (const id of entries.keys()) if (!ids.has(id)) entries.delete(id);
    const rows = episodes.items.filter((item) => matches(item.text)).map((item) => {
      let entry = entries.get(item.id);
      if (!entry) { entry = makeEntry(item); entries.set(item.id, entry); }
      entry.item = item;
      setText(entry.text, item.text);
      setText(entry.time, fmtTime(item.at_ms));
      entry.time.hidden = item.at_ms === null;
      entry.source.hidden = !item.conversation_id || item.row_id === null || item.row_at === null;
      return entry.row;
    });
    reconcile(list, rows);
    show(empty, rows.length || (overview && episodes.error) ? "" : episodes.items.length ? "검색에 일치하는 일화 기억이 없습니다." : "저장된 일화 기억이 없습니다.");
    if (overview) el.hidden = !episodes.items.length && !episodes.error;
  }
  return { el, render };
}

function dreamDisclosure(doc) {
  return h(doc, "p", { cls: "muted", attrs: { id: "dream-disclosure", "data-role": "dream-disclosure" },
    text: "최근 14일의 일화 중 최신 80개까지 현재 선택한 모델에 보내 주제별로 정리합니다. 모델의 입력 한도가 더 작으면 최근 일화부터 사용합니다." });
}

function dreamAutoControl(doc, onChange) {
  const toggle = h(doc, "input", { attrs: { type: "checkbox", "aria-describedby": "dream-disclosure dream-schedule", "data-role": "dream-auto" } });
  const line = h(doc, "label", { cls: "memory-enable-line" }, [toggle, h(doc, "span", { text: "일화 자동 정리" })]);
  const schedule = h(doc, "p", { cls: "muted", attrs: { id: "dream-schedule" },
    text: "자동 정리를 켜면 일화가 생긴 새 대화가 5개 쌓이거나 새 일화가 있는 상태로 하루가 지나면 실행합니다. 기억 사용이 켜져 있고 선택한 모델을 사용할 수 있으며 최근 일화 사실이 2개 이상이어야 합니다." });
  toggle.addEventListener("change", () => { if (!toggle.disabled) return onChange(toggle.checked); });
  return { toggle, line, schedule };
}

function dreamView(doc, { run, show, openSource, surface = "legacy" }) {
  const legacy = surface === "legacy";
  const overview = surface === "overview";
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "dream-error" } });
  const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "dream-message" } });
  const status = h(doc, "p", { cls: "muted", attrs: { id: "dream-status", role: "status", "data-role": "dream-status" } });
  message.hidden = true;
  let pending = false;
  let snapshot;
  async function act(command) {
    if (pending) return;
    pending = true;
    render(snapshot);
    try { await run(command, message); }
    finally { pending = false; render(snapshot); }
  }
  const start = button(doc, "지금 정리", () => {
    if (!start.disabled) return act({ type: "ai_dream_run" });
  }, "small-button", "dream-run");
  if (!legacy) {
    start.setAttribute("id", "settings-row-run-memory-cleanup");
    start.setAttribute("data-testid", "settings-run-memory-cleanup");
  }
  start.setAttribute("aria-describedby", "dream-disclosure dream-status");
  const auto = legacy ? dreamAutoControl(doc, (enabled) => run({ type: "ai_dream_auto", enabled }, message)) : null;
  const emptyTopics = h(doc, "p", { cls: "muted", text: "정리된 주제가 없습니다." });
  const emptyHistory = h(doc, "p", { cls: "muted", text: "정리 기록이 없습니다." });
  const topics = h(doc, "ul", { cls: "memory-list", attrs: { "data-role": "dream-topics" } });
  const history = h(doc, "ul", { cls: "memory-list", attrs: { "data-role": "dream-history", ...(legacy ? { "aria-labelledby": "dream-history-heading" } : { "aria-label": "기록" }) } });
  const el = auto
    ? h(doc, "section", { cls: "memory-import", attrs: { "aria-labelledby": "dream-heading" } }, [
      h(doc, "h3", { text: "일화 정리", attrs: { id: "dream-heading" } }), dreamDisclosure(doc),
      h(doc, "div", { cls: "row-actions" }, [start, auto.line]), auto.schedule, status, error, message, emptyTopics, topics,
      h(doc, "h4", { text: "최근 정리 기록", attrs: { id: "dream-history-heading" } }), emptyHistory, history,
    ])
    : overview
      ? h(doc, "section", { cls: "memory-import", attrs: { "aria-labelledby": "dream-heading" } }, [
        h(doc, "h3", { cls: "settings-content-heading", text: "정리된 주제", attrs: { id: "dream-heading" } }), error, message, topics,
      ])
      : h(doc, "div", { cls: "memory-section" }, [dreamDisclosure(doc), h(doc, "div", { cls: "row-actions" }, [start]), status, error, message, emptyHistory, history]);

  function makeSource(id) {
    /** @type {{ target: any, link?: any, unavailable?: any, row?: any }} */
    const entry = { target: null };
    entry.link = button(doc, "", () => {
      if (entry.target) return openSource(entry.target.conversationId, entry.target, message);
    }, "text-button", "dream-source-link");
    entry.link.setAttribute("data-id", id);
    entry.unavailable = h(doc, "span", { cls: "muted", attrs: { "data-role": "dream-source-unavailable", "data-id": id, dir: "auto" } });
    entry.row = h(doc, "li", { cls: "memory-meta" }, [entry.link, entry.unavailable]);
    return entry;
  }

  function makeTopic(topic) {
    const title = h(doc, "strong", { cls: "memory-text", text: topic, attrs: { "data-role": "dream-topic-title", dir: "auto" } });
    const text = h(doc, "div", { cls: "memory-text", attrs: { "data-role": "dream-topic-text", dir: "auto" } });
    const list = h(doc, "ul", { cls: "memory-list" });
    const sources = h(doc, "details", { attrs: { "data-role": "dream-sources" } }, [h(doc, "summary", { text: "출처" }), list]);
    const row = h(doc, "li", { cls: "memory-row", attrs: { "data-role": "dream-topic", "data-id": topic } }, [title, text, sources]);
    return { row, text, list, sources, entries: new Map() };
  }

  function makeHistory(id) {
    const meta = h(doc, "div", { cls: "memory-meta", attrs: { "data-role": "dream-history-meta" } });
    const revert = button(doc, "되돌리기", () => {
      if (!revert.disabled && !revert.hidden) return act({ type: "ai_dream_revert", id });
    }, "small-button", "dream-revert");
    const row = h(doc, "li", { cls: "memory-row", attrs: { "data-role": "dream-history-row", "data-id": id } }, [meta, h(doc, "div", { cls: "row-actions" }, [revert])]);
    return { row, meta, revert };
  }

  const topicEntries = new Map();
  const historyEntries = new Map();
  function render(ai) {
    if (!ai) return;
    snapshot = ai;
    const { dream, episodes } = ai;
    if (auto) auto.toggle.checked = dream.automatic;
    start.disabled = pending || dream.running || !dream.available;
    let statusText = "";
    if (dream.running) statusText = "일화를 정리하고 있습니다.";
    else if (!dream.error && dream.notice) statusText = dream.notice;
    else if (!ai.memory.enabled) statusText = "일화를 정리하려면 기억 사용을 켜세요.";
    else if (!ai.agent_settings) statusText = "일화 정리는 v1 대화에서 지원합니다.";
    else if (!dream.available) statusText = "지금 정리할 수 없습니다. 사용할 모델과 최근 일화 사실을 확인하세요.";
    show(status, statusText);
    show(error, dream.error);

    const facts = new Map(episodes.items.map((item) => [item.id, item]));
    const topicKeys = new Set(dream.topics.map((item) => item.topic));
    for (const topic of topicEntries.keys()) if (!topicKeys.has(topic)) topicEntries.delete(topic);
    if (legacy || overview) reconcile(topics, dream.topics.map((item) => {
      let entry = topicEntries.get(item.topic);
      if (!entry) { entry = makeTopic(item.topic); topicEntries.set(item.topic, entry); }
      setText(entry.text, item.text);
      entry.sources.hidden = item.source_ids.length === 0;
      const sourceIds = new Set(item.source_ids);
      for (const id of entry.entries.keys()) if (!sourceIds.has(id)) entry.entries.delete(id);
      reconcile(entry.list, item.source_ids.map((id) => {
        let source = entry.entries.get(id);
        if (!source) { source = makeSource(id); entry.entries.set(id, source); }
        const fact = facts.get(id);
        source.target = fact?.conversation_id && fact.row_id !== null && fact.row_at !== null
          ? { conversationId: fact.conversation_id, rowId: fact.row_id, at: fact.row_at } : null;
        show(source.link, source.target ? fact.text : "");
        show(source.unavailable, source.target ? "" : fact ? `${fact.text} (원문을 열 수 없음)` : "만료되었거나 삭제된 일화입니다.");
        return source.row;
      }));
      return entry.row;
    }));
    emptyTopics.hidden = dream.topics.length > 0;
    if (overview) {
      el.hidden = !dream.topics.length;
      return;
    }

    const runIds = new Set(dream.history.map((item) => item.id));
    for (const id of historyEntries.keys()) if (!runIds.has(id)) historyEntries.delete(id);
    reconcile(history, dream.history.map((item) => {
      let entry = historyEntries.get(item.id);
      if (!entry) { entry = makeHistory(item.id); historyEntries.set(item.id, entry); }
      setText(entry.meta, [!legacy && item.id, fmtTime(item.at_ms), legacy && (item.automatic ? "자동" : "수동"),
        legacy && item.model, item.changed === null ? "" : `변경 ${formatCount(item.changed)}개`, item.reverted ? "되돌림" : ""].filter(Boolean).join(" · "));
      entry.revert.hidden = item.reverted || !item.can_revert;
      entry.revert.disabled = pending || dream.running;
      return entry.row;
    }));
    emptyHistory.hidden = dream.history.length > 0 || Boolean(dream.error);
  }
  return { el, render };
}

/**
 * @param {Document} doc
 * @param {object} options
 * @param {(command: HostCommand, target: HTMLElement) => Promise<unknown>} options.run
 * @param {typeof showFeedback} options.show
 * @param {(id: string, target: MemorySourceTarget, error: HTMLElement) => Promise<void>} options.openSource
 * @param {Controller["query"]} options.query
 * @param {AbortSignal} [options.signal]
 */
function recallView(doc, { run, show, openSource, query, signal }) {
  const kinds = new Map([["memory", "저장한 기억"], ["episode", "일화 기억"], ["topic", "주제 요약"]]);
  const input = h(doc, "input", { cls: "search-input", attrs: { type: "search", "aria-label": "의미로 기억 찾기", placeholder: "어떤 기억을 찾으세요?", "data-role": "recall-search", maxlength: String(LIMITS.search) } });
  const submit = h(doc, "button", { cls: "small-button", text: "의미로 검색", attrs: { type: "submit", "data-role": "recall-submit" } });
  const form = h(doc, "form", { cls: "row-actions", attrs: { role: "search", "aria-labelledby": "recall-heading" } }, [input, submit]);
  const auto = h(doc, "input", { attrs: { type: "checkbox", "aria-describedby": "recall-auto-disclosure", "data-role": "recall-enable" } });
  const autoLine = h(doc, "label", { cls: "memory-enable-line" }, [auto, h(doc, "span", { text: "질문에 관련 기억 자동 반영" })]);
  const disclosure = h(doc, "p", { cls: "muted", text: "이 옵션을 켜면 새 질문과 관련된 일화 기억이나 주제 요약을 최대 4개까지 일반 대화 모델에 보냅니다. 전체 기억 사용이나 이 대화의 기억 사용이 꺼져 있으면 자동으로 보내지 않습니다.", attrs: { id: "recall-auto-disclosure" } });
  const status = h(doc, "p", { cls: "muted", attrs: { role: "status", "data-role": "recall-status" } });
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "recall-error" } });
  const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "recall-message" } });
  const list = h(doc, "ul", { cls: "memory-list", attrs: { "data-role": "recall-results" } });
  message.hidden = true;
  list.hidden = true;
  const el = h(doc, "section", { cls: "memory-import", attrs: { "aria-labelledby": "recall-heading" } }, [
    h(doc, "h3", { text: "의미로 기억 찾기", attrs: { id: "recall-heading" } }),
    h(doc, "p", { cls: "muted", text: "사용이 켜진 저장 기억, 일화 기억, 주제 요약에서 검색어와 의미가 비슷한 항목을 이 기기에서 찾습니다." }),
    form, status, error, list, autoLine, disclosure, message,
  ]);

  let recall = normalizeRecall(null);
  let request = 0;
  let searching = false;
  let resultStatus = "";
  let searchError = "";

  function paintStatus() {
    const loading = recall.loading || (searching && !recall.ready && !recall.error);
    show(status, loading ? "의미 검색 모델을 준비하는 중입니다." : searching ? "관련 기억을 찾는 중입니다." : resultStatus);
    show(error, searchError || recall.error);
  }

  function resetResults() {
    request += 1;
    searching = false;
    resultStatus = "";
    searchError = "";
    reconcile(list, []);
    list.hidden = true;
  }

  function resultRow(hit) {
    const kind = kinds.get(hit?.kind);
    if (!kind || !str(hit.id).trim() || !str(hit.text).trim()) return null;
    const title = str(hit.title);
    const label = h(doc, "span", { cls: "muted", text: kind });
    const meta = h(doc, "div", { cls: "memory-meta" }, [label]);
    const { conversation_id: conversationId, row_id: rowId, row_at: at } = hit.source || {};
    if (str(conversationId).trim() && nonNegInt(rowId) && nonNegInt(at)) {
      meta.appendChild(button(doc, "출처 메시지 열기", () => openSource(conversationId, { conversationId, rowId, at }, message), "text-button", "recall-source"));
    }
    const content = [];
    if (title && title !== hit.text) content.push(h(doc, "strong", { cls: "memory-text", text: title, attrs: { dir: "auto" } }));
    content.push(h(doc, "div", { cls: "memory-text", text: hit.text, attrs: { dir: "auto" } }), meta);
    return h(doc, "li", { cls: "memory-row", attrs: { "data-role": "recall-result" } }, content);
  }

  input.addEventListener("input", () => {
    if (input.value.trim()) return;
    resetResults();
    paintStatus();
  });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (signal?.aborted || submit.disabled) return;
    const text = input.value.trim();
    resetResults();
    if (!text) { paintStatus(); return; }

    const id = request;
    searching = true;
    paintStatus();
    const reply = await query({ type: "ai_recall_search", query: text });
    if (id !== request || signal?.aborted) return;
    searching = false;
    if (reply.ok) {
      const rows = arr(reply.hits).map(resultRow).filter(Boolean);
      reconcile(list, rows);
      list.hidden = rows.length === 0;
      resultStatus = rows.length ? `관련 기억 ${formatCount(rows.length)}개를 찾았습니다.` : "관련 기억을 찾지 못했습니다.";
    } else {
      searchError = str(reply.error) || "의미로 기억을 검색하지 못했습니다.";
    }
    paintStatus();
  });
  auto.addEventListener("change", () => { if (!auto.disabled) return run({ type: "ai_recall_enable", enabled: auto.checked }, message); });

  function render(ai, ready = true) {
    if (recall.revision !== ai.recall.revision) resetResults();
    recall = ai.recall;
    auto.checked = recall.enabled;
    auto.disabled = input.disabled = submit.disabled = !ready;
    paintStatus();
  }
  return { el, render };
}

function memoryView(doc, ctrl, opts = {}) {
  const settings = opts.settings === true;
  const available = (snap) => !settings || (snap.loaded && snap.connection !== "offline" && !snap.ai.memory.error);
  const anchor = (node, id) => {
    node.setAttribute("id", `settings-row-${id}`);
    node.setAttribute("data-testid", `settings-${id}`);
  };
  let query = "";
  let trashOpen = false;
  let importOpen = false;
  let confirmingPurge = false;
  let adding = false;

  const enable = h(doc, "input", { attrs: { type: "checkbox", "aria-label": "기억 사용", "data-role": "memory-enable" } });
  const enableLine = h(doc, "label", { cls: "memory-enable-line" }, [enable, h(doc, "span", { text: "기억 사용" })]);
  const offHint = h(doc, "p", { cls: "muted", text: "기억 사용이 꺼져 있어 새로 보내는 질문에 기억을 전달하지 않습니다.", attrs: { "data-role": "memory-off-hint" } });
  const stateError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "memory-error" } });
  const usage = h(doc, "p", { cls: "muted", attrs: { "data-role": "memory-usage" } });
  const omitted = h(doc, "p", { cls: "notice", attrs: { "data-role": "memory-omitted" } });
  const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "memory-message" } });
  const info = h(doc, "p", { cls: "notice", attrs: { role: "status", "data-role": "memory-info" } });
  for (const el of [stateError, omitted, message, info]) el.hidden = true;

  const show = showFeedback;
  // Runs a command; a failure (secret refusal, duplicate, missing id ...) is shown where the user acted.
  async function run(command, target = message) {
    if (opts.signal?.aborted) return { ok: false };
    if (!available(ctrl.snapshot())) {
      const error = "기억을 불러오지 못했습니다.";
      show(target, error);
      return { ok: false, error };
    }
    const reply = await ctrl.send(command);
    if (opts.signal?.aborted) return { ok: false };
    show(target, reply.ok ? "" : str(reply.error, "처리하지 못했습니다."));
    if (reply.ok) show(message, "");
    render(ctrl.snapshot());
    return reply;
  }
  const openSource = (id, target, error = message) => openMemorySource(ctrl, opts, id, target, error);
  const episodic = episodicMemoryView(doc, { run, show, openSource, overview: settings });
  const dream = dreamView(doc, { run, show, openSource, surface: settings ? "overview" : "legacy" });
  const recall = settings ? null : recallView(doc, { run, show, openSource, query: ctrl.query });

  enable.addEventListener("change", () => { show(info, ""); run({ type: "ai_memory_enable", enabled: enable.checked }); });

  const search = h(doc, "input", { cls: "search-input", attrs: { type: "search", "aria-label": "기억 검색", placeholder: "기억 검색", "data-role": "memory-search", maxlength: String(LIMITS.search) } });
  // Local-only match: NFC (Korean), lower case, runs of whitespace folded to one space.
  const fold = (text) => String(text).normalize("NFC").toLowerCase().replace(/\s+/g, " ").trim();
  const matches = (text) => !query || fold(text).includes(query);
  search.addEventListener("input", () => { query = fold(search.value); render(ctrl.snapshot()); });

  async function addMemory(text) {
    if (opts.signal?.aborted || !available(ctrl.snapshot())) return { ok: false, error: "기억을 불러오지 못했습니다." };
    show(info, "");
    adding = true;
    if (settings) add.disabled = true;
    try { return await ctrl.send({ type: "ai_memory_add", text }); }
    finally { adding = false; render(ctrl.snapshot()); }
  }
  let addEditor;
  let addDialog;
  const add = settings
    ? button(doc, "기억 추가", () => {
      addEditor.setValue("");
      addDialog.open(add);
    }, "small-button", "memory-add-open")
    : (addEditor = memoryEditor(doc, "memory-add", {
      saveLabel: "추가", cancelable: false, label: "새 기억", placeholder: "AI가 알아 두면 좋은 사실을 적어 주세요",
      onSave: addMemory, onDone: () => addEditor.setValue(""),
    })).el;

  const empty = h(doc, "p", { cls: "muted", attrs: { "data-role": "memory-empty" } });
  const list = h(doc, "ul", { cls: "memory-list", attrs: { "data-role": "memory-list" } });

  // ---- item rows ----
  const entries = new Map();
  function makeEntry(item) {
    const entry = { item, editing: false };
    entry.text = h(doc, "div", { cls: "memory-text", attrs: { "data-role": "memory-item-text", dir: "auto" } });
    entry.sourceLabel = h(doc, "span", { cls: "muted", attrs: { "data-role": "memory-source" } });
    entry.sourceLink = button(doc, "", () => {
      const { source } = entry.item;
      return openSource(source.conversation_id, memorySourceTarget(source));
    }, "text-button", "memory-source-link");
    entry.time = h(doc, "span", { cls: "muted", attrs: { "data-role": "memory-time" } });
    entry.toggle = h(doc, "input", { attrs: { type: "checkbox", "aria-label": "이 기억 사용", "data-role": "memory-item-enable" } });
    entry.toggle.addEventListener("change", () => run({ type: "ai_memory_update", id: entry.item.id, enabled: entry.toggle.checked }));
    entry.editButton = button(doc, settings ? "편집" : "고치기", () => { entry.editing = true; entry.editor.setValue(entry.item.text); render(ctrl.snapshot()); entry.editor.input.focus(); }, "small-button", "memory-edit");
    entry.deleteButton = button(doc, settings ? "삭제" : "지우기", () => run({ type: "ai_memory_delete", id: entry.item.id }), "small-button is-danger", "memory-delete");
    entry.editor = memoryEditor(doc, "memory-edit", {
      label: "기억 고치기",
      onSave: (text) => available(ctrl.snapshot())
        ? ctrl.send({ type: "ai_memory_update", id: entry.item.id, text })
        : { ok: false, error: "기억을 불러오지 못했습니다." },
      onDone: () => { entry.editing = false; render(ctrl.snapshot()); },
      onCancel: () => { entry.editing = false; render(ctrl.snapshot()); },
    });
    entry.actions = h(doc, "div", { cls: "row-actions" }, [h(doc, "label", { cls: "memory-enable-line" }, [entry.toggle, h(doc, "span", { text: "사용" })]), entry.editButton, entry.deleteButton]);
    entry.meta = h(doc, "div", { cls: "memory-meta" }, [entry.sourceLabel, entry.sourceLink, entry.time]);
    entry.row = h(doc, "li", { cls: "memory-row", attrs: { "data-id": item.id } }, [entry.text, entry.meta, entry.actions, entry.editor.el]);
    return entry;
  }
  function paintEntry(entry, item) {
    entry.item = item;
    setText(entry.text, item.text);
    const { source } = item;
    const title = source.title || "삭제된 대화";
    const linked = source.kind === "message" && source.conversation_id !== "";
    setText(entry.sourceLabel, source.kind === "import" ? "가져옴" : source.kind === "message" ? `대화: ${title}` : "직접 입력");
    entry.sourceLabel.hidden = linked;
    setText(entry.sourceLink, `대화: ${title}`);
    entry.sourceLink.hidden = !linked;
    setText(entry.time, fmtTime(item.updated_at_ms));
    entry.toggle.checked = item.enabled;
    entry.toggle.disabled = entry.editButton.disabled = entry.deleteButton.disabled = !available(ctrl.snapshot());
    entry.row.setAttribute("data-enabled", String(item.enabled));
    entry.editor.el.hidden = !entry.editing;
    entry.actions.hidden = entry.editing;
    entry.text.hidden = entry.editing;
  }

  // ---- trash ----
  const trashToggle = button(doc, "", () => { trashOpen = !trashOpen; render(ctrl.snapshot()); }, "small-button", "memory-trash-toggle");
  const trashEmpty = h(doc, "p", { cls: "muted", text: "휴지통이 비어 있습니다.", attrs: { "data-role": "memory-trash-empty" } });
  const trashList = h(doc, "ul", { cls: "memory-list", attrs: { "data-role": "memory-trash-list" } });
  let purgeDialog;
  const purge = button(doc, settings ? "영구 삭제" : "휴지통 비우기", () => {
    if (settings) purgeDialog.open(purge);
    else { confirmingPurge = true; render(ctrl.snapshot()); }
  }, "small-button is-danger", "memory-purge");
  const purgeText = h(doc, "p");
  const purgeNo = button(doc, "취소", () => { confirmingPurge = false; render(ctrl.snapshot()); }, "small-button", "memory-purge-cancel");
  const purgeYes = button(doc, "영구 삭제", async () => { confirmingPurge = false; await run({ type: "ai_memory_purge" }); }, "small-button is-danger", "memory-purge-confirm");
  const purgeBox = h(doc, "div", { cls: "confirm", attrs: { "data-role": "memory-purge-box" } }, [purgeText, h(doc, "div", { cls: "row-actions" }, [purgeNo, purgeYes])]);
  const trashBox = h(doc, "div", { cls: "memory-trash", attrs: { "data-role": "memory-trash" } }, [trashEmpty, trashList, h(doc, "div", { cls: "row-actions" }, [purge]), ...(settings ? [] : [purgeBox])]);
  trashBox.hidden = true;
  function trashRow(item) {
    const restore = button(doc, settings ? "복원" : "되돌리기", () => run({ type: "ai_memory_restore", id: item.id }), "small-button", "memory-restore");
    restore.disabled = !available(ctrl.snapshot());
    return h(doc, "li", { cls: "memory-row", attrs: { "data-id": item.id } }, [
      h(doc, "div", { cls: "memory-text", text: item.text, attrs: { "data-role": "memory-trash-text", dir: "auto" } }),
      h(doc, "div", { cls: "memory-meta" }, [h(doc, "span", { cls: "muted", text: item.deleted_at_ms === null ? "" : `지운 시각 ${fmtTime(item.deleted_at_ms)}`, attrs: { "data-role": "memory-trash-time" } })]),
      h(doc, "div", { cls: "row-actions" }, [restore]),
    ]);
  }

  // ---- import / export ----
  const importButton = button(doc, "가져오기", () => { fileRead += 1; show(fileStatus, ""); importOpen = !importOpen; render(ctrl.snapshot()); }, "small-button", "memory-import-open");
  const importInput = h(doc, "textarea", { cls: "memory-input", attrs: { rows: "6", "aria-label": "가져올 Markdown", ...(settings ? {} : { placeholder: "- 기억 하나\n- 또 다른 기억" }), "data-role": "memory-import-text" } });
  const importError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "memory-import-error" } });
  importError.hidden = true;
  // A file read only fills the box above; saving still needs the "가져오기 실행" click. `fileRead` numbers
  // the reads: typing, cancel, send or a newer pick bumps it, so a read that finishes late is dropped.
  let fileRead = 0;
  let savingImport = false;
  const fileInput = h(doc, "input", { attrs: { type: "file", accept: ".md,.markdown,.txt,text/markdown,text/plain", "aria-label": "가져올 Markdown 파일", "data-role": "memory-import-file", tabindex: "-1" } });
  fileInput.hidden = true;
  const filePick = button(doc, "파일 고르기", () => fileInput.click(), "small-button", "memory-import-pick");
  const fileStatus = h(doc, "p", { cls: "muted", attrs: { role: "status", "data-role": "memory-import-file-status" } });
  fileStatus.hidden = true;
  const importSend = button(doc, "가져오기 실행", async () => {
    const markdown = importInput.value;
    if (opts.signal?.aborted || savingImport || !available(ctrl.snapshot()) || markdown.trim() === "") return;
    const command = { type: "ai_memory_import", markdown };
    if (importExceedsLimit(command)) {
      show(importError, "가져올 내용이 명령 크기 한도(2 MiB)를 넘습니다.");
      return;
    }
    const revision = ++fileRead;
    savingImport = true;
    importSend.disabled = true;
    show(fileStatus, "");
    show(info, "");
    try {
      const reply = await run(command, importError);
      if (reply.ok) {
        if (revision === fileRead) { importInput.value = ""; importOpen = false; }
        show(info, "가져오기를 마쳤습니다.");
      }
    } finally {
      savingImport = false;
      importSend.disabled = importInput.value.trim() === "";
      render(ctrl.snapshot());
    }
  }, "small-button", "memory-import-send");
  const importCancel = button(doc, "취소", () => { fileRead += 1; importOpen = false; show(importError, ""); show(fileStatus, ""); render(ctrl.snapshot()); }, "small-button", "memory-import-cancel");
  const importBox = h(doc, "div", { cls: "memory-import", attrs: { "data-role": "memory-import" } }, [
    h(doc, "p", { cls: "muted", text: settings
      ? "Markdown 목록을 붙여 넣거나 파일을 고르세요. - 또는 *로 시작하는 줄 하나가 기억 하나가 됩니다."
      : "Markdown 목록을 붙여 넣거나 파일(.md, .markdown, .txt)을 고르세요. - 또는 *로 시작하는 줄 하나가 기억 하나가 됩니다. 파일은 입력란에 불러오기만 하며, 가져오기 실행을 눌러야 저장됩니다." }),
    h(doc, "div", { cls: "row-actions" }, [filePick, fileInput]), fileStatus,
    importInput, importError, h(doc, "div", { cls: "row-actions" }, [importCancel, importSend]),
  ]);
  importBox.hidden = true;
  importInput.addEventListener("input", () => { fileRead += 1; show(fileStatus, ""); importSend.disabled = savingImport || !available(ctrl.snapshot()) || importInput.value.trim() === ""; });
  importSend.disabled = true;
  fileInput.addEventListener("cancel", () => { fileRead += 1; show(fileStatus, ""); });
  fileInput.addEventListener("change", async () => {
    const file = Array.from(fileInput.files || [])[0];
    try { fileInput.value = ""; } catch { /* some engines refuse to reset it */ }
    if (!file || opts.signal?.aborted) return;
    const mine = ++fileRead;
    show(fileStatus, "");
    const fail = (text) => { show(importError, text); };
    if (!/\.(md|markdown|txt)$/i.test(str(file.name))) { fail("Markdown(.md, .markdown) 또는 텍스트(.txt) 파일만 가져올 수 있습니다. 입력란은 그대로입니다."); return; }
    if (typeof file.size === "number" && file.size > MEMORY_IMPORT_BYTES) { fail("2 MiB 이하의 파일을 골라 주세요. 입력란은 그대로입니다."); return; }
    show(importError, "");
    show(fileStatus, `${str(file.name)} 파일을 읽는 중입니다.`);
    let text;
    try {
      const bytes = await file.arrayBuffer();
      if (mine !== fileRead || opts.signal?.aborted) return;
      text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    } catch (error) {
      if (mine !== fileRead || opts.signal?.aborted) return;
      show(fileStatus, "");
      fail(error instanceof TypeError ? "UTF-8 글이 아니어서 읽지 못했습니다. UTF-8로 저장한 파일을 고르세요. 입력란은 그대로입니다." : "파일을 읽지 못했습니다. 입력란은 그대로입니다.");
      return;
    }
    show(fileStatus, "");
    if (text.trim() === "") { fail("파일에 가져올 글이 없습니다. 입력란은 그대로입니다."); return; }
    const before = importInput.value;
    const joined = before && !before.endsWith("\n") ? before + "\n" + text : before + text;
    if (importExceedsLimit({ type: "ai_memory_import", markdown: joined })) { fail("가져올 내용이 명령 크기 한도(2 MiB)를 넘습니다. 입력란은 그대로입니다."); return; }
    importInput.value = joined;
    importSend.disabled = savingImport || !available(ctrl.snapshot());
    show(fileStatus, before.trim() === "" ? "파일을 불러왔습니다. 확인하거나 고친 뒤 가져오기 실행을 누르세요." : "이미 적은 글 뒤에 파일을 붙였습니다. 확인한 뒤 가져오기 실행을 누르세요.");
  });

  const tools = h(doc, "div", { cls: "row-actions" }, [
    settings ? add : memoryExportButton(doc, ctrl, opts, message, info), importButton, trashToggle,
  ]);
  const el = h(doc, "div", { cls: "memory-section" }, settings
    ? [tools, stateError, message, usage, omitted, search, info, importBox, trashBox, empty, list, episodic.el, dream.el]
    : [enableLine, offHint, stateError, recall?.el, usage, omitted, message, search, add, empty, list, tools, info, importBox, trashBox, episodic.el, dream.el]);
  if (settings) {
    anchor(add, "add-memory");
    anchor(importButton, "memory-import");
    anchor(trashToggle, "memory-trash");
    addEditor = memoryEditor(doc, "memory-add", {
      label: "기억 내용", saveLabel: "추가", cancelable: false, onSave: addMemory,
      onDone: () => { addEditor.setValue(""); addDialog.close(); },
    });
    addDialog = opts.ui.createModal(doc, { title: "기억 추가", body: addEditor.el, initialFocus: addEditor.input });
    const purgeError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert" } });
    purgeError.hidden = true;
    purgeDialog = opts.ui.createModal(doc, {
      title: "영구 삭제", body: h(doc, "div", {}, [purgeText, purgeError]), danger: true, confirmLabel: "영구 삭제",
      async onConfirm(signal) {
        if (!available(ctrl.snapshot()) || !ctrl.snapshot().ai.memory.trash.length) return false;
        const reply = await ctrl.send({ type: "ai_memory_purge" });
        if (signal.aborted) return false;
        show(purgeError, reply.ok ? "" : str(reply.error, "처리하지 못했습니다."));
        render(ctrl.snapshot());
        return reply.ok;
      },
    });
    purge.addEventListener("click", () => show(purgeError, ""));
    purgeDialog.confirm.setAttribute("data-role", "memory-purge-confirm");
    el.appendChild(addDialog.el);
    el.appendChild(purgeDialog.el);
    opts.own(addDialog.dispose);
    opts.own(purgeDialog.dispose);
  }

  function render(snap) {
    if (opts.signal?.aborted) return;
    const memory = snap.ai.memory;
    const ready = available(snap);
    if (settings) {
      add.disabled = !ready || adding;
      importButton.disabled = purge.disabled = !ready;
      importSend.disabled = !ready || savingImport || importInput.value.trim() === "";
    }
    enable.checked = memory.enabled;
    offHint.hidden = memory.enabled;
    show(stateError, memory.error);
    setText(usage, `${formatCount(memory.used_chars)} / ${formatCount(memory.limit_chars)}자`);
    usage.hidden = settings && Boolean(memory.error);
    show(omitted, memory.omitted > 0 ? `일부 기억 ${memory.omitted}개가 빠졌습니다. 글자 수 상한을 넘어 AI에게 전달되지 않습니다.` : "");

    const ids = new Set(memory.items.map((item) => item.id));
    for (const id of [...entries.keys()]) if (!ids.has(id)) entries.delete(id);
    const shown = memory.items.filter((item) => matches(item.text));
    const rows = shown.map((item) => {
      let entry = entries.get(item.id);
      if (!entry) { entry = makeEntry(item); entries.set(item.id, entry); }
      paintEntry(entry, item);
      return entry.row;
    });
    reconcile(list, rows);
    const hasOtherMemories = settings && (snap.ai.episodes.items.length > 0 || snap.ai.dream.topics.length > 0);
    empty.hidden = rows.length > 0 || Boolean(memory.error) || (hasOtherMemories && !query);
    setText(empty, memory.items.length === 0 ? "저장된 기억이 없습니다." : "검색에 일치하는 기억이 없습니다. 다른 단어로 찾거나 검색어를 지워 보세요.");

    setText(trashToggle, `휴지통(${memory.trash.length})`);
    trashToggle.setAttribute("aria-expanded", String(trashOpen));
    if (!memory.trash.length) confirmingPurge = false;
    trashBox.hidden = !trashOpen;
    trashEmpty.hidden = memory.trash.length > 0 || Boolean(memory.error);
    reconcile(trashList, memory.trash.map(trashRow));
    purge.hidden = memory.trash.length === 0 || confirmingPurge;
    purgeBox.hidden = !confirmingPurge;
    setText(purgeText, `휴지통의 기억 ${memory.trash.length}개를 영구 삭제합니다. 되돌릴 수 없습니다.`);
    importBox.hidden = !importOpen;
    episodic.render(snap.ai, matches);
    dream.render(snap.ai);
    recall?.render(snap.ai);
  }
  return { el, render };
}

function memoryHistoryView(doc, ctrl, { signal }) {
  const show = (node, text) => { setText(node, text); node.hidden = !text; };
  const view = dreamView(doc, {
    surface: "history", show, openSource: null,
    async run(command, error) {
      if (signal.aborted || ctrl.snapshot().connection === "offline") return;
      const reply = await ctrl.send(command);
      if (!signal.aborted) show(error, reply.ok ? "" : str(reply.error, "정리 명령을 처리하지 못했습니다."));
    },
  });
  return { el: view.el, render: (snap) => { if (!signal.aborted) view.render(snap.ai); } };
}

/**
 * @param {Document} doc
 * @param {Pick<Controller, "snapshot">} ctrl
 * @param {{ win?: Partial<Pick<typeof globalThis, "Blob" | "URL" | "setTimeout">>, signal?: AbortSignal }} options
 */
function memoryExportButton(doc, ctrl, { win = globalThis, signal }, message, info) {
  const control = button(doc, "내보내기", () => {
    if (signal?.aborted || control.disabled) return;
    const items = ctrl.snapshot().ai.memory.items;
    const on = items.filter((item) => item.enabled);
    const off = items.length - on.length;
    showFeedback(message, "");
    showFeedback(info, "");
    if (!on.length) {
      showFeedback(info, off ? `내보낼 기억이 없습니다. 꺼진 기억 ${off}개는 빠집니다.` : "내보낼 기억이 없습니다.");
      return;
    }
    const BlobCtor = win.Blob || globalThis.Blob;
    const urlApi = win.URL || globalThis.URL;
    try {
      const blob = new BlobCtor([on.map((item) => memoryLine(item.text)).join("\n") + "\n"], { type: "text/markdown;charset=utf-8" });
      const url = urlApi.createObjectURL(blob);
      try {
        h(doc, "a", { attrs: { href: url, download: EXPORT_NAME, rel: "noopener" } }).click();
      } finally {
        const release = () => { try { urlApi.revokeObjectURL(url); } catch { /* already gone */ } };
        if (typeof win.setTimeout === "function") win.setTimeout(release, 1000); else release();
      }
    } catch (error) {
      showFeedback(message, `내보내지 못했습니다: ${str(error && error.message)}`);
      return;
    }
    showFeedback(info, `기억 ${on.length}개를 ${EXPORT_NAME} 파일로 내보냈습니다.${off ? ` 꺼진 기억 ${off}개는 빠졌습니다.` : ""}`);
  }, "small-button", "memory-export");
  return control;
}

/** The settings route owns the controller subscription and supplies its AbortSignal. */
function memoryToolsView(doc, ctrl, opts = {}) {
  const { signal } = opts;
  const available = (snap) => snap.loaded && snap.connection !== "offline" && !signal?.aborted;
  async function run(command, target) {
    if (!available(ctrl.snapshot())) return;
    const reply = await ctrl.send(command);
    if (signal?.aborted) return;
    showFeedback(target, reply.ok ? "" : str(reply.error, "메모리 설정을 저장하지 못했습니다."));
    render(ctrl.snapshot());
  }
  const recall = recallView(doc, {
    run, show: showFeedback, signal, query: ctrl.query,
    openSource: (id, target, error) => openMemorySource(ctrl, opts, id, target, error),
  });
  const dreamMessage = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "dream-message" } });
  const auto = dreamAutoControl(doc, (enabled) => run({ type: "ai_dream_auto", enabled }, dreamMessage));
  const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "memory-message" } });
  const info = h(doc, "p", { cls: "notice", attrs: { role: "status", "data-role": "memory-info" } });
  for (const node of [dreamMessage, message, info]) node.hidden = true;
  const exportButton = memoryExportButton(doc, ctrl, opts, message, info);
  const el = h(doc, "div", { cls: "memory-section" }, [
    recall.el,
    h(doc, "section", { cls: "memory-import" }, [auto.line, dreamDisclosure(doc), auto.schedule, dreamMessage]),
    h(doc, "div", { cls: "row-actions" }, [exportButton]), message, info,
  ]);
  function render(snap) {
    if (signal?.aborted) return;
    const ready = available(snap);
    recall.render(snap.ai, ready);
    auto.toggle.checked = snap.ai.dream.automatic;
    auto.toggle.disabled = !ready;
    exportButton.disabled = !snap.loaded || Boolean(snap.ai.memory.error);
  }
  render(ctrl.snapshot());
  return { el, render };
}

function memoryPolicyView(doc, ctrl, { ui, rows, own, signal, separateEpisodicConsent = true }) {
  const el = h(doc, "div", { cls: "ui-settings-card" });
  const memoryRow = rows["memory-enabled"];
  const episodeRow = rows["episodic-memory-enabled"];
  const retentionRow = rows["episodic-retention"];
  const ready = (snap) => snap.loaded && snap.connection !== "offline" && !signal.aborted;
  const canSetMemory = (snap) => ready(snap) && !snap.ai.memory.error;
  const canSetRetention = (snap) => ready(snap) && !snap.ai.episodes.error;
  const canSetEpisode = (snap) => canSetRetention(snap) &&
    (snap.ai.episodes.enabled || Boolean(snap.ai.agent_settings && snap.ai.memory.enabled && !snap.ai.memory.error));
  async function save(command) {
    const reply = await ctrl.send(command);
    if (!reply.ok) throw new Error(str(reply.error, "메모리 설정을 저장하지 못했습니다."));
  }
  const memory = ui.createSwitch(doc, {
    label: memoryRow.label, disabled: true,
    async onChange(enabled) {
      await save({ type: "ai_memory_enable", enabled });
      return ctrl.snapshot().ai.memory.enabled;
    },
    onError: (error) => memoryControl.setError(error || ""),
  });
  const memoryControl = ui.createRow(doc, memoryRow, { control: memory.el });
  el.appendChild(memoryControl.el);
  own(memory.dispose);
  let episode;
  let episodeControl;
  let consent;
  if (separateEpisodicConsent) {
    const consentError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert" } });
    const showConsentError = (text) => { setText(consentError, text); consentError.hidden = !text; };
    episode = ui.createSwitch(doc, {
      label: episodeRow.label, disabled: true,
      async onChange(enabled) {
        if (enabled) {
          showConsentError("");
          consent.open(episode.el);
          return false;
        }
        await save({ type: "ai_episode_enable", enabled: false });
        return ctrl.snapshot().ai.episodes.enabled;
      },
      onError: (error) => episodeControl.setError(error || ""),
    });
    episodeControl = ui.createRow(doc, episodeRow, { control: episode.el });
    el.appendChild(episodeControl.el);
    consent = ui.createModal(doc, {
      title: episodeRow.label, confirmLabel: "사용",
      body: h(doc, "div", {}, [h(doc, "p", { text: EPISODE_CONSENT }), consentError]),
      async onConfirm(operation) {
        if (!canSetEpisode(ctrl.snapshot())) {
          showConsentError("일화 기억 설정을 사용할 수 없습니다.");
          return false;
        }
        try {
          await save({ type: "ai_episode_enable", enabled: true });
          if (!operation.aborted) episode.setValue(ctrl.snapshot().ai.episodes.enabled);
          return true;
        } catch (error) {
          if (!operation.aborted) showConsentError(error.message);
          return false;
        }
      },
    });
    own(episode.dispose);
    own(consent.dispose);
  }

  let changingRetention = false;
  const retention = ui.createSelect(doc, {
    label: retentionRow.label, disabled: true, value: "",
    choices: [0, 30, 90].map((days) => ({ id: String(days), label: days ? `${days}일` : "기간 제한 없음" })),
    async onChange(value) {
      const days = EPISODE_RETENTION.find((entry) => String(entry) === value);
      if (days === undefined || changingRetention || !canSetRetention(ctrl.snapshot())) return;
      changingRetention = retention.trigger.disabled = true;
      retentionControl.setError("");
      try {
        await save({ type: "ai_episode_retention", days });
        if (!signal.aborted) retention.setValue(String(ctrl.snapshot().ai.episodes.retention_days));
      } catch (error) {
        if (!signal.aborted) retentionControl.setError(error);
      } finally {
        changingRetention = false;
        retention.trigger.disabled = !canSetRetention(ctrl.snapshot());
      }
    },
  });
  const retentionControl = ui.createRow(doc, retentionRow, { control: retention.el });
  el.appendChild(retentionControl.el);
  own(retention.dispose);
  el.appendChild(h(doc, "div", { cls: "row-actions" }, [
    h(doc, "a", { cls: "text-button", text: "고급 메모리 관리", attrs: { href: "#memory-tools" } }),
  ]));

  let previousMemory;
  let previousEpisodes;
  function render(snap) {
    const { memory: memoryState, episodes } = snap.ai;
    memory.setDisabled(!canSetMemory(snap));
    episode?.setDisabled(!canSetEpisode(snap));
    retention.trigger.disabled = changingRetention || !canSetRetention(snap);
    if (!snap.loaded) return;
    if (previousMemory !== memoryState.enabled) memory.setValue(previousMemory = memoryState.enabled);
    if (previousEpisodes?.enabled !== episodes.enabled) episode?.setValue(episodes.enabled);
    if (previousEpisodes?.retention_days !== episodes.retention_days) retention.setValue(String(episodes.retention_days));
    previousEpisodes = episodes;
  }
  return { el, extra: consent?.el, render };
}

export { memoryEditor, memoryHistoryView, memoryPolicyView, memoryToolsView, memoryView };
