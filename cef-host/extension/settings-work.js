import * as catalogModule from "./settings-catalog.js";
import * as uiModule from "./settings-ui.js";
import { createController } from "./ai/controller.js";
import { archivedConversationPage, WORKSPACE_CONVERSATIONS_CHANGED } from "./ai/conversations.js";
import { button, h, option, reconcile, setText } from "./ai/dom.js";
import { offeredProjects, paintProjectMark, projectLabel, projects } from "./ai/projects.js";
import { buildRoutineCommand, describeSchedule, ROUTINE, ROUTINE_PERMISSIONS, ROUTINE_STATUS,
  routinePermission, toLocalDateTime, WEEKDAY_NAMES } from "./ai/routines-state.js";
import { canEdit } from "./ai/state.js";

/**
 * @typedef {object} ProjectEditorOptions
 * @property {(id: string, children: HTMLElement[]) => HTMLElement} field
 * @property {(message: string) => void} onError
 * @property {(trigger: HTMLElement, project: import("./types/naru-api.d.ts").ProjectItem,
 *   commit: () => Promise<import("./types/naru-api.d.ts").CommandReply | false>) => void} confirmDelete
 */
/** @typedef {(doc: Document, ctrl: ReturnType<typeof createController>, settings: ProjectEditorOptions) => ReturnType<typeof projects>} SettingsProjectEditor */

const globals = /** @type {any} */ (globalThis);
const catalog = () => globals.NaruSettingsCatalog || /** @type {any} */ (catalogModule).default;
const ui = () => globals.NaruSettingsUI || /** @type {any} */ (uiModule).default;
const text = (doc, tag, value, cls = "") => h(doc, tag, { text: value, cls });
const action = (doc, label, click, role, cls = "ui-button ui-button--sm") => button(doc, label, click, cls, role);
const itemTitle = (item) => item.title?.trim() || "제목 없는 대화";
const errorBox = (doc) => h(doc, "p", { cls: "settings-row-error", attrs: { role: "alert" }, props: { hidden: true } });
function showError(node, message = "") {
  node.hidden = !message;
  setText(node, message);
}
function anchor(id) {
  const row = catalog().ROW_BY_ID[id];
  return { id: row.mountTarget, "data-testid": row.testId, "data-settings-row": id, tabindex: "-1" };
}
function field(doc, id, children) {
  const row = catalog().ROW_BY_ID[id];
  return h(doc, "div", { cls: "settings-content-section", attrs: anchor(id) }, [
    text(doc, "h3", row.label, "settings-content-heading"),
    ...(row.description ? [text(doc, "p", row.description, "ui-settings-row-desc")] : []),
    ...children,
  ]);
}

function scopeFor(root, env) {
  const doc = env.doc || root.ownerDocument;
  const win = env.win || doc.defaultView || globalThis;
  const ctrl = env.ctrl || createController({ api: env.api });
  const retry = env.refreshState || (env.ctrl ? null : () => { ctrl.stop(); ctrl.start(); });
  const el = h(doc, "div", { cls: "settings-content-section" });
  root.appendChild(el);
  const cleanup = [];
  let active = true;
  function dispose() {
    if (!active) return;
    active = false;
    env.signal?.removeEventListener("abort", dispose);
    for (const release of cleanup.reverse()) release();
    el.parentNode?.removeChild(el);
  }
  function section(id, heading = "") {
    // SettingsUI owns named sections and their jump links. The standalone page supplies its own.
    if (env.section) {
      const node = env.section(id);
      cleanup.push(() => node.parentNode?.removeChild(node));
      return node;
    }
    const node = h(doc, "section", { cls: "settings-content-section", attrs: { id: `settings-section-${id}` } },
      heading ? [text(doc, "h2", heading, "settings-content-heading")] : []);
    el.appendChild(node);
    return node;
  }
  function bind(render) {
    if (!env.ctrl) {
      cleanup.push(() => ctrl.stop());
      ctrl.start();
    }
    const off = ctrl.onChange((snap) => { if (active) render(snap); });
    cleanup.push(off);
    if (env.signal?.aborted) dispose();
    else {
      env.signal?.addEventListener("abort", dispose, { once: true });
      render(ctrl.snapshot());
    }
    return { dispose, ctrl };
  }
  let dialog;
  cleanup.push(() => dialog?.dispose());
  function confirm(trigger, { title, body, label = "삭제", commit }) {
    if (!active) return;
    dialog?.dispose();
    const issue = errorBox(doc);
    dialog = ui().createModal(doc, {
      title, trigger, body: h(doc, "div", {}, [text(doc, "p", body), issue]),
      danger: true, confirmLabel: label,
      async onConfirm() {
        showError(issue);
        const reply = await commit();
        if (reply?.ok) return true;
        showError(issue, reply?.error || "처리하지 못했습니다.");
        return false;
      },
      onError: (error) => showError(issue, error.message || "처리하지 못했습니다."),
    });
    el.appendChild(dialog.el);
    dialog.open(trigger);
  }
  let openingConversation = false;
  async function openConversation(id) {
    if (!active || openingConversation || !canEdit(ctrl.snapshot())) return;
    openingConversation = true;
    try {
      const reply = await ctrl.send({ type: "ai_select_conversation", id });
      if (!active) return;
      if (reply?.ok !== true || (reply.active_id !== undefined && reply.active_id !== id)) {
        return { ok: false, error: reply?.error || "대화를 선택하지 못했습니다." };
      }
      if (env.openConversation) await env.openConversation(id);
      else {
        const opened = await env.openPage?.("conversation");
        if (opened?.ok !== true) return { ok: false, error: "대화를 열지 못했습니다." };
      }
      return reply;
    } finally {
      openingConversation = false;
    }
  }
  return { doc, win, ctrl, confirm, openConversation, section, bind, cleanup, retry, get active() { return active; } };
}

function mountProjects(scope) {
  const { doc, ctrl, section, confirm, openConversation } = scope;
  const root = section("project-list");
  const details = section("project-details");
  const issue = errorBox(doc);
  const create = action(doc, "만들기", () => { if (!create.disabled) choose(null); }, "create-project", "ui-button ui-button--solid");
  for (const [key, value] of Object.entries(anchor("create-project"))) create.setAttribute(key, value);
  create.tabIndex = 0;
  const activeList = h(doc, "ul", { cls: "conversation-list", attrs: { "aria-label": "프로젝트" } });
  const archivedList = h(doc, "ul", { cls: "conversation-list" });
  const archived = h(doc, "details", { attrs: anchor("archived-projects") }, [text(doc, "summary", "보관됨"), archivedList]);
  reconcile(root, [create, issue, activeList, archived]);
  // The shared editor's null default infers a null-only settings parameter.
  const edit = /** @type {typeof projects & SettingsProjectEditor} */ (projects)(doc, ctrl, {
    field: (id, children) => field(doc, id, children),
    onError: (message) => showError(issue, message),
    confirmDelete: (trigger, project, commit) => confirm(trigger, {
      title: `‘${projectLabel(project)}’ 삭제`,
      body: "대화는 남지만 프로젝트 연결과 지침은 복구할 수 없습니다.",
      commit: async () => {
        const result = await commit();
        if (/** @type {{ok?: boolean}} */ (result)?.ok && scope.active) render(ctrl.snapshot());
        return result;
      },
    }),
  });
  scope.cleanup.push(edit.dispose);
  const chats = h(doc, "ul", { cls: "conversation-list" });
  const routines = h(doc, "ul", { cls: "routine-list" });
  const chatField = field(doc, "project-chats", [chats]);
  const routineField = field(doc, "project-routines", [routines]);
  reconcile(details, [edit.el, chatField, routineField]);
  let projectKey = "";
  let relatedKey = "";
  function choose(id) {
    showError(issue);
    edit.choose(id);
    render(ctrl.snapshot());
    edit.focusName();
  }
  function row(project) {
    const mark = h(doc, "span", { cls: "project-mark" });
    paintProjectMark(doc, mark, project);
    const open = action(doc, project.name || "이름 없는 프로젝트", () => choose(project.id), "settings-project-open");
    return h(doc, "li", { attrs: { "data-project-id": project.id } }, [mark, open]);
  }
  function render(snap) {
    const workspace = snap.ai.workspace;
    create.disabled = !canEdit(snap);
    edit.render(snap);
    const key = JSON.stringify(workspace.projects.map((project) => [
      project.id, project.name, project.archived, project.icon, project.color,
    ]));
    if (key !== projectKey) {
      projectKey = key;
      reconcile(activeList, offeredProjects(workspace).map(row));
      reconcile(archivedList, workspace.projects.filter((project) => project.archived === true).map(row));
    }
    chatField.hidden = routineField.hidden = !edit.selected;
    const conversations = edit.selected ? workspace.conversations.filter((item) => item.project_id === edit.selected) : [];
    const items = edit.selected ? snap.ai.routines.items.filter((item) => item.project_id === edit.selected) : [];
    const related = JSON.stringify([edit.selected, canEdit(snap), conversations.map((item) => [item.id, item.title]), items.map((item) => [item.id, item.name])]);
    if (related === relatedKey) return;
    relatedKey = related;
    reconcile(chats, conversations.map((item) => {
      const open = action(doc, itemTitle(item), async () => {
        if (edit.selected !== item.project_id) return;
        showError(issue);
        try {
          const reply = await openConversation(item.id);
          if (scope.active && edit.selected === item.project_id && reply && !reply.ok) showError(issue, reply.error);
        } catch { if (scope.active && edit.selected === item.project_id) showError(issue, "대화를 열지 못했습니다."); }
      }, "project-chat-open");
      open.disabled = !canEdit(snap);
      return h(doc, "li", {}, [open]);
    }));
    reconcile(routines, items.map((item) => text(doc, "li", item.name)));
  }
  return scope.bind(render);
}

function mountArchive(scope) {
  const { doc, win, ctrl, section, confirm, openConversation } = scope;
  const id = "archived-chat-list";
  const root = section(id);
  const list = h(doc, "ul", { cls: "conversation-list", attrs: { "data-role": id } });
  const status = h(doc, "p", { attrs: { role: "status" } });
  const issue = errorBox(doc);
  const previous = action(doc, "이전", () => move(-1), "archive-previous");
  const next = action(doc, "다음", () => move(1), "archive-next");
  const retry = action(doc, "다시 시도", () => scope.retry?.(), "archive-retry");
  const pager = h(doc, "div", { cls: "row-actions" }, [previous, next]);
  const body = h(doc, "div", { cls: "settings-content-section", attrs: anchor(id) }, [
    text(doc, "p", catalog().ROW_BY_ID[id].description), status, retry, list, pager, issue,
  ]);
  root.appendChild(body);
  const inFlight = new Set();
  const removed = new Set();
  const entries = new Map();
  let offset = 0;
  function move(delta) {
    if ((delta < 0 ? previous : next).disabled) return;
    offset += delta;
    showError(issue);
    render(ctrl.snapshot());
  }
  async function change(itemId, restoring) {
    const snap = ctrl.snapshot();
    const workspace = snap.ai.workspace;
    const item = workspace.archived_conversations?.find((entry) => entry.id === itemId);
    if (!scope.active || snap.connection === "offline" || !canEdit(snap) ||
        !item || inFlight.has(itemId) || removed.has(itemId)) return;
    inFlight.add(itemId);
    showError(issue);
    render(snap);
    try {
      const reply = await ctrl.send(restoring
        ? { type: "ai_archive_conversation", id: itemId, archived: false }
        : { type: "ai_delete_conversation", id: itemId });
      if (reply?.ok) {
        removed.add(itemId);
        const Event = win.CustomEvent || globalThis.CustomEvent;
        win.dispatchEvent?.(new Event(WORKSPACE_CONVERSATIONS_CHANGED, { detail: { id: itemId, projectId: item.project_id ?? null,
          action: restoring ? "restore" : "delete", revision: reply.revision ?? null } }));
      } else if (scope.active && restoring) showError(issue, reply?.error || "보관을 해제하지 못했습니다.");
      return reply;
    } finally {
      inFlight.delete(itemId);
      if (scope.active) render(ctrl.snapshot());
    }
  }
  function row(item) {
    const itemId = item.id;
    const title = itemTitle(item);
    const open = action(doc, title, async () => {
      if (inFlight.has(itemId) || removed.has(itemId)) return;
      showError(issue);
      try {
        const reply = await openConversation(itemId);
        if (scope.active && reply && !reply.ok) showError(issue, reply.error);
      } catch { if (scope.active) showError(issue, "대화를 열지 못했습니다."); }
    }, "archive-open");
    const restore = action(doc, "보관 해제", () => change(itemId, true), "archive-restore");
    const remove = action(doc, "삭제", () => {
      const current = ctrl.snapshot().ai.workspace.archived_conversations?.find((entry) => entry.id === itemId);
      if (!current || remove.disabled) return;
      confirm(remove, {
        title: `‘${itemTitle(current)}’ 삭제`,
        body: current.routine_home ? "이 대화의 메시지와 루틴도 함께 삭제됩니다." : "이 대화와 모든 메시지가 삭제됩니다.",
        commit: () => change(itemId, false),
      });
    }, "archive-delete", "ui-button ui-button--sm ui-button--danger");
    open.setAttribute("aria-label", `열기: ${title}`);
    restore.setAttribute("aria-label", `보관 해제: ${title}`);
    remove.setAttribute("aria-label", `삭제: ${title}`);
    return { title, controls: [open, restore, remove], el: h(doc, "li", { cls: "conversation-row", attrs: { "data-id": itemId } }, [
      open, h(doc, "div", { cls: "row-actions" }, [restore, remove]),
    ]) };
  }
  function render(snap) {
    const workspace = snap.ai.workspace;
    const archive = workspace.archived_conversations;
    const ready = workspace.ready && snap.connection !== "offline" && archive !== undefined;
    const failed = snap.connection === "offline" || (snap.loaded && !ready);
    if (ready && removed.size) {
      const archivedIds = new Set(archive.map((item) => item.id));
      for (const key of removed) if (!archivedIds.has(key)) removed.delete(key);
    }
    const page = ready ? archivedConversationPage(archive, offset, removed) : { items: [], index: offset, more: false, total: 0 };
    offset = page.index;
    previous.disabled = !ready || offset === 0;
    next.disabled = !ready || !page.more;
    pager.hidden = !ready || (previous.disabled && next.disabled);
    retry.hidden = !failed;
    setText(status, failed ? "보관된 대화를 불러오지 못했습니다." : ready && !page.total ? "보관된 대화가 없습니다." : "");
    const visible = new Set(page.items.map((item) => item.id));
    for (const key of entries.keys()) if (!visible.has(key)) entries.delete(key);
    reconcile(list, page.items.map((item) => {
      let entry = entries.get(item.id);
      if (entry?.title !== itemTitle(item)) {
        entry = row(item);
        entries.set(item.id, entry);
      }
      for (const control of entry.controls) control.disabled = !canEdit(snap) || inFlight.has(item.id);
      return entry.el;
    }));
  }
  return scope.bind(render);
}

const timestamp = (ms) => ms === null ? "" : new Date(ms).toLocaleString("ko-KR");
const scheduleKinds = [
  ["once", "한 번"], ["interval", "간격"], ["daily", "매일"], ["weekly", "매주"],
  ["monthly", "매월"], ["custom", "사용자 지정"],
];

// Both Settings and routines.html can supply the same controller and conversation opener.
export function mountRoutines(root, env) {
  const scope = scopeFor(root, env);
  const { doc, ctrl, section, confirm, openConversation } = scope;
  const now = env.now || Date.now;
  const listing = section("my-routines", "내 루틴");
  const details = section("routine-details");
  const issue = errorBox(doc);
  const hostIssue = errorBox(doc);
  const list = h(doc, "ul", { cls: "task-list routine-list", attrs: { "data-role": "routines-list" } });
  const empty = text(doc, "p", "만든 루틴이 아직 없습니다.", "muted");
  const create = action(doc, "만들기", () => { if (!create.disabled) edit(null); }, "routine-new", "ui-button ui-button--solid");
  for (const [key, value] of Object.entries(anchor("create-routine"))) create.setAttribute(key, value);
  create.tabIndex = 0;

  const zoneText = h(doc, "span", { attrs: { "data-role": "routines-timezone" } });
  const zone = h(doc, "select", { attrs: { "aria-label": "시간대", "data-role": "routines-timezone-select" } });
  const zoneChange = action(doc, "시간대 바꾸기", loadZones, "routines-timezone-change");
  const zoneCancel = action(doc, "시간대 선택 취소", () => {
    if (zoneSaving) return;
    zoneVersion++;
    closeZones();
    showError(zoneIssue);
    render(ctrl.snapshot());
    zoneChange.focus();
  }, "routines-timezone-cancel");
  const zoneMissing = h(doc, "p", { cls: "muted", attrs: { "data-role": "routines-timezone-missing" } });
  const zoneIssue = errorBox(doc);
  const timezoneField = field(doc, "routine-timezone", [h(doc, "div", { cls: "row-actions" }, [zoneText, zoneChange, zone, zoneCancel]), zoneMissing, zoneIssue]);
  closeZones();
  let zoneLoading = false;
  let zoneSaving = false;
  let zoneVersion = 0;
  function closeZones() {
    zone.hidden = zoneCancel.hidden = true;
  }
  async function loadZones() {
    if (!scope.active || zoneChange.hidden || zoneLoading || zoneSaving || !editable(ctrl.snapshot())) return;
    const version = zoneVersion;
    zoneLoading = true;
    zoneChange.disabled = true;
    showError(zoneIssue);
    try {
      const reply = await ctrl.query({ type: "ai_routine_timezones" });
      if (!scope.active || version !== zoneVersion) return;
      if (!reply?.ok || !Array.isArray(reply.zones)) {
        showError(zoneIssue, reply?.error || "시간대 목록을 불러오지 못했습니다.");
        return;
      }
      const choices = reply.zones.filter((entry) => typeof entry?.key === "string" && entry.key);
      const selected = typeof reply.selected === "string" ? reply.selected : ctrl.snapshot().ai.routines.timezone_missing;
      const options = [option(doc, "", reply.system?.name ? `Windows의 시간대를 따름 (${reply.system.name})` : "Windows의 시간대를 따름"),
        ...choices.map((entry) => option(doc, entry.key, entry.name || entry.key))];
      if (selected && !choices.some((entry) => entry.key === selected)) {
        const missing = option(doc, selected, `${selected} (Windows에 없음)`);
        missing.disabled = true;
        options.push(missing);
      }
      reconcile(zone, options);
      zone.value = selected;
      zone.hidden = zoneCancel.hidden = false;
      zone.focus();
    } finally {
      zoneLoading = false;
      if (scope.active) render(ctrl.snapshot());
    }
  }
  zone.addEventListener("change", async () => {
    if (!scope.active || zone.hidden || zoneSaving || !editable(ctrl.snapshot())) return;
    const selected = Array.from(zone.children).find((choice) => choice.value === zone.value);
    if (!selected || selected.disabled) return;
    zoneSaving = true;
    render(ctrl.snapshot());
    showError(zoneIssue);
    const version = ++zoneVersion;
    const reply = await ctrl.send({ type: "ai_permission_settings_set", routine_timezone: zone.value || null });
    zoneSaving = false;
    if (!scope.active) return;
    if (version !== zoneVersion) { render(ctrl.snapshot()); return; }
    if (reply?.ok) {
      closeZones();
    } else {
      const state = ctrl.snapshot().ai.routines;
      zone.value = state.timezone_missing || state.timezone_key || "";
      showError(zoneIssue, reply?.error || "시간대를 저장하지 못했습니다.");
    }
    render(ctrl.snapshot());
    if (reply?.ok) zoneChange.focus();
  });
  for (const node of [create, timezoneField, issue, hostIssue, empty, list]) listing.appendChild(node);

  const input = (tag, label, role, attrs = {}) => h(doc, tag, { attrs: { "aria-label": label, "data-role": role, ...attrs } });
  const select = (label, role, choices = []) => h(doc, "select", { attrs: { "aria-label": label, "data-role": role } },
    choices.map(([value, caption]) => option(doc, value, caption)));
  const label = (caption, control) => h(doc, "label", { cls: "routine-field" }, [text(doc, "span", caption), control]);
  const name = input("input", "이름", "routine-name", { type: "text", maxlength: String(ROUTINE.name), autocomplete: "off" });
  const prompt = input("textarea", "프롬프트", "routine-prompt", { rows: "4", maxlength: String(ROUTINE.prompt) });
  const kind = select("일정", "routine-kind", scheduleKinds);
  const time = input("input", "시각", "routine-time", { type: "time" });
  const at = input("input", "날짜와 시각", "routine-at", { type: "datetime-local" });
  const minutes = input("input", "간격(분)", "routine-minutes", { type: "number", min: "1", max: "1440", step: "1" });
  const weekday = select("요일", "routine-weekday", WEEKDAY_NAMES.map((day, i) => [String(i + 1), day + "요일"]));
  const weekdays = WEEKDAY_NAMES.map((day, i) => input("input", day + "요일", `routine-weekday-${i + 1}`, { type: "checkbox" }));
  const day = select("날짜", "routine-day", [[String(ROUTINE.monthEnd), "마지막 날"], ...Array.from({ length: 31 }, (_, i) => [String(i + 1), `${i + 1}일`])]);
  const rule = input("textarea", "반복 규칙", "routine-rule", { maxlength: String(ROUTINE.rule), spellcheck: "false", dir: "ltr", rows: "3" });
  /** @type {Array<[string[], HTMLElement]>} */
  const scheduleFields = [
    [["daily", "weekly", "monthly"], label("시각", time)],
    [["daily"], h(doc, "div", { cls: "row-actions", attrs: { role: "group", "aria-label": "요일" } },
      weekdays.map((box, i) => h(doc, "label", { cls: "routine-check" }, [box, text(doc, "span", WEEKDAY_NAMES[i])])))],
    [["weekly"], label("요일", weekday)], [["monthly"], label("날짜", day)],
    [["once"], label("날짜와 시각", at)], [["interval"], label("간격(분)", minutes)], [["custom"], label("반복 규칙", rule)],
  ];
  kind.addEventListener("change", () => paintSchedule());
  function paintSchedule() {
    for (const [kinds, node] of scheduleFields) node.hidden = !kinds.includes(kind.value);
  }
  function scheduleValues() {
    const values = { kind: kind.value };
    if (kind.value === "once") return { ...values, at: at.value };
    if (kind.value === "interval") return { ...values, minutes: minutes.value };
    if (kind.value === "custom") return { ...values, rule: rule.value };
    if (kind.value === "weekly") return { ...values, time: time.value, weekday: weekday.value };
    if (kind.value === "monthly") return { ...values, time: time.value, day: day.value };
    return { ...values, time: time.value, weekdays: weekdays.flatMap((box, i) => box.checked ? [i + 1] : []) };
  }

  const project = select("프로젝트", "routine-project");
  const access = select("접근 권한", "routine-tool-mode", ROUTINE_PERMISSIONS.map((item) => [item.value, item.label]));
  const conversation = select("대화", "routine-conversation");
  const notifications = input("input", "실행이 끝나면 알림", "routine-notifications", { type: "checkbox" });
  const formIssue = errorBox(doc);
  const history = h(doc, "ul", { cls: "routine-history", attrs: { "data-role": "routine-history" } });
  const historyField = field(doc, "routine-run-history", [history]);
  let editorVersion = 0;
  const submit = h(doc, "button", { cls: "ui-button ui-button--solid", attrs: { type: "submit", "data-role": "routine-save" } });
  const cancel = action(doc, "취소", () => { if (!saving) closeEditor(); }, "routine-cancel");
  const form = h(doc, "form", { cls: "settings-content-section routines", attrs: { "data-role": "routine-form" } }, [
    field(doc, "routine-name", [name]), field(doc, "routine-prompt", [prompt]),
    field(doc, "routine-schedule", [kind, ...scheduleFields.map(([, node]) => node)]),
    field(doc, "routine-project", [project]), field(doc, "routine-access", [access]),
    label("대화", conversation), label("실행이 끝나면 알림", notifications), formIssue,
    h(doc, "div", { cls: "row-actions" }, [cancel, submit]),
  ]);
  details.appendChild(form);
  details.appendChild(historyField);
  let editing = false;
  let currentId = "";
  let projectWas = "";
  let conversationWas = "";
  let initialSchedule = "";
  let original = null;
  let saving = false;
  let trigger = create;
  let optionKey = "";
  let historyKey = "";
  const rows = new Map();
  const pendingRuns = new Set();
  const editable = (snap) => snap.connection !== "offline" && canEdit(snap);
  scope.cleanup.push(() => {
    for (const row of rows.values()) row.toggle?.dispose();
    rows.clear();
  });
  function choiceOptions(snap) {
    const workspace = snap.ai.workspace;
    const offered = offeredProjects(workspace, projectWas);
    const chats = workspace.conversations.filter((item) => !item.archived || item.id === conversationWas);
    const key = JSON.stringify([projectWas, conversationWas, offered.map((item) => [item.id, projectLabel(item)]), chats.map((item) => [item.id, item.title])]);
    if (key === optionKey) return;
    optionKey = key;
    const oldProject = project.value;
    const oldChat = conversation.value;
    const projectChoices = [option(doc, "", "프로젝트 없음"), ...offered.map((item) => option(doc, item.id, projectLabel(item)))];
    if (projectWas && !offered.some((item) => item.id === projectWas)) projectChoices.push(option(doc, projectWas, "삭제된 프로젝트"));
    const conversationChoices = [option(doc, "", "새 대화에서 실행"), ...chats.map((item) => option(doc, item.id, itemTitle(item)))];
    if (conversationWas && !chats.some((item) => item.id === conversationWas)) conversationChoices.push(option(doc, conversationWas, "기존 대화"));
    reconcile(project, projectChoices);
    reconcile(conversation, conversationChoices);
    project.value = projectChoices.some((item) => item.value === oldProject) ? oldProject : projectWas || "";
    conversation.value = conversationChoices.some((item) => item.value === oldChat) ? oldChat : conversationWas || "";
  }
  function edit(item, from = create) {
    if (!scope.active || saving) return;
    editorVersion++;
    original = item;
    currentId = item?.id || "";
    trigger = from;
    projectWas = item?.project_id || "";
    conversationWas = item?.conversation_id || "";
    editing = true;
    showError(formIssue);
    name.value = item?.name || "";
    prompt.value = item?.prompt || "";
    const schedule = item?.schedule;
    kind.value = schedule?.kind || "daily";
    time.value = schedule?.time || "09:00";
    at.value = schedule?.kind === "once" ? item.local_at || toLocalDateTime(schedule.at_ms) : "";
    minutes.value = String(schedule?.minutes ?? 30);
    weekday.value = String(schedule?.weekday ?? 1);
    weekdays.forEach((box, i) => { box.checked = schedule?.weekdays?.includes(i + 1) || false; });
    day.value = String(schedule?.day ?? 1);
    rule.value = schedule?.rule || "";
    initialSchedule = JSON.stringify(scheduleValues());
    access.value = item ? routinePermission(item) : "off";
    notifications.checked = item?.notifications !== false;
    choiceOptions(ctrl.snapshot());
    project.value = projectWas;
    conversation.value = conversationWas;
    setText(submit, item ? "저장" : "만들기");
    paintSchedule();
    render(ctrl.snapshot());
    name.focus();
  }
  function closeEditor() {
    editorVersion++;
    editing = false;
    currentId = "";
    original = null;
    render(ctrl.snapshot());
    (trigger.isConnected === false ? create : trigger).focus();
  }
  async function save(command) {
    if (!scope.active || !editing || saving || zoneSaving || !editable(ctrl.snapshot()) ||
        (command.id || "") !== currentId) return;
    if (command.project_id && !offeredProjects(ctrl.snapshot().ai.workspace).some((item) => item.id === command.project_id)) {
      return { ok: false, error: "보관된 프로젝트에는 루틴을 지정할 수 없습니다." };
    }
    saving = true;
    render(ctrl.snapshot());
    const reply = await ctrl.send(command);
    saving = false;
    if (scope.active) {
      if (reply?.ok) closeEditor();
      else render(ctrl.snapshot());
    }
    return reply;
  }
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!scope.active || !editing || saving || zoneSaving || !editable(ctrl.snapshot())) return;
    showError(formIssue);
    const values = scheduleValues();
    const built = buildRoutineCommand({
      ...values, name: name.value, prompt: prompt.value, toolMode: access.value,
      projectId: project.value, projectWas, notifications: notifications.checked,
      conversationMode: conversation.value ? "existing" : "new", conversationId: conversation.value,
      keepConversation: conversation.value === conversationWas, keepSchedule: JSON.stringify(values) === initialSchedule,
      hostTimezone: ctrl.snapshot().ai.routines.timezone_follows_system === false,
    }, now(), currentId);
    if (!built.ok) return showError(formIssue, built.error);
    const command = built.command;
    if (original) {
      if (command.name === original.name) delete command.name;
      if (command.prompt === original.prompt) delete command.prompt;
      if (command.notifications === original.notifications) delete command.notifications;
      if (access.value === routinePermission(original)) {
        delete command.permission_mode;
        delete command.tool_mode;
      }
      if (Object.keys(command).length === 2) return closeEditor();
    }
    const live = ctrl.snapshot().ai.routines.items.find((item) => item.id === currentId);
    if (command.permission_mode === "full-access" && live?.permission_mode !== "full-access") {
      const version = editorVersion;
      confirm(submit, { title: "전체 접근을 켤까요?", label: "켜기",
        body: "이 루틴의 실행이 이 컴퓨터 어디서든 파일을 만들고 고치는 것을 묻지 않고 허용합니다.",
        commit: () => version === editorVersion ? save(command) : false });
      return;
    }
    const reply = await save(command);
    if (scope.active && !reply?.ok) showError(formIssue, reply?.error || "루틴을 저장하지 못했습니다.");
  });
  async function openResult(id) {
    try {
      const reply = await openConversation(id);
      if (scope.active && reply && !reply.ok) showError(issue, reply.error || "대화를 열지 못했습니다.");
    } catch { if (scope.active) showError(issue, "대화를 열지 못했습니다."); }
  }
  function paintHistory(item, canChange) {
    const key = JSON.stringify([item?.id, item?.history, canChange]);
    if (key === historyKey) return;
    historyKey = key;
    const entries = item?.history || [];
    reconcile(history, entries.length ? entries.map((entry) => {
      const open = entry.conversation_id ? action(doc, "대화 열기", () => openResult(entry.conversation_id), "routine-history-open") : null;
      if (open) open.disabled = !canChange;
      return h(doc, "li", { cls: "task-meta" }, [
        text(doc, "span", [ROUTINE_STATUS[entry.status], timestamp(entry.at_ms)].filter(Boolean).join(" · ")),
        ...(entry.error ? [text(doc, "span", entry.error)] : []),
        ...(open ? [h(doc, "bdi", { text: entry.conversation_id }), open] : []),
      ]);
    }) : [text(doc, "li", "실행 기록이 없습니다.", "muted")]);
  }
  async function run(itemId) {
    const snap = ctrl.snapshot();
    if (!scope.active || !editable(snap) || snap.ai.routines.running || pendingRuns.size ||
        !snap.ai.routines.items.some((item) => item.id === itemId)) return;
    pendingRuns.add(itemId);
    showError(issue);
    render(snap);
    try {
      const reply = await ctrl.send({ type: "ai_routine_run_now", id: itemId });
      if (scope.active && !reply?.ok) showError(issue, reply?.error || "루틴을 실행하지 못했습니다.");
    } finally {
      pendingRuns.delete(itemId);
      if (scope.active) render(ctrl.snapshot());
    }
  }
  function row(item, key) {
    const { id } = item;
    const title = item.name || "이름 없는 루틴";
    const open = action(doc, title, () => {
      const current = ctrl.snapshot().ai.routines.items.find((entry) => entry.id === id);
      if (current) edit(current, open);
    }, "routine-edit");
    open.setAttribute("dir", "auto");
    const runNow = action(doc, "지금 실행", () => run(id), "routine-run");
    const remove = action(doc, "삭제", () => {
      if (remove.disabled) return;
      return confirm(remove, { title: `‘${title}’ 삭제`, body: "실행 기록이 삭제됩니다. 실행으로 만든 대화는 남습니다.",
        commit: async () => {
          if (!scope.active || !editable(ctrl.snapshot())) return;
          const reply = await ctrl.send({ type: "ai_routine_delete", id });
          if (reply?.ok && scope.active && currentId === id) closeEditor();
          return reply;
        } });
    }, "routine-delete", "ui-button ui-button--sm ui-button--danger");
    const home = item.home_conversation_id ? action(doc, "대화 열기", () => openResult(item.home_conversation_id), "routine-home-open") : null;
    const toggleIssue = errorBox(doc);
    const toggle = item.completed ? null : ui().createSwitch(doc, {
      label: title, value: !item.paused,
      async onChange(enabled) {
        if (!scope.active || !editable(ctrl.snapshot())) throw new Error("루틴 상태를 바꾸지 못했습니다.");
        const reply = await ctrl.send({ type: "ai_routine_pause", id, paused: !enabled });
        if (!reply?.ok) throw new Error(reply?.error || "루틴 상태를 바꾸지 못했습니다.");
        return enabled;
      },
      onError: (error) => showError(toggleIssue, error?.message),
    });
    const schedule = item.local_at ? `${item.local_at.replace("T", " ")} 한 번` : describeSchedule(item.schedule, now());
    const next = item.completed ? "완료됨" : item.paused ? "일시 정지" :
      (item.next_run_at_ms === null ? "" : `다음 실행: ${timestamp(item.next_run_at_ms)}`);
    const last = text(doc, "p", "", "muted");
    const badges = h(doc, "div", { cls: "row-actions" });
    const running = text(doc, "span", ROUTINE_STATUS.running, "ui-badge");
    const waiting = text(doc, "span", ROUTINE_STATUS.waiting, "ui-badge");
    const origin = text(doc, "span", "대화에서 만듦", "ui-badge");
    const muted = text(doc, "span", "알림 끔", "ui-badge");
    const projectText = text(doc, "p", "", "muted");
    const conversationNote = text(doc, "p", "실행할 때마다 새 대화를 만듭니다. 고른 대화에는 이어 쓰지 않습니다.", "muted");
    const el = h(doc, "li", { cls: "task-row routine-row", attrs: { "data-routine-id": id } }, [
      open, text(doc, "p", [schedule, next].filter(Boolean).join(" · "), "muted"), last, badges, projectText, conversationNote,
      h(doc, "div", { cls: "row-actions" }, [...(toggle ? [toggle.el] : []), runNow, ...(home ? [home] : []), remove]),
      toggleIssue,
    ]);
    function updateStatus(item, isRunning, agentRuntime) {
      const result = item.last ? [ROUTINE_STATUS[item.last.status], timestamp(item.last.at_ms)].filter(Boolean).join(" · ") : "아직 실행하지 않았습니다";
      setText(last, `마지막 결과: ${result}`);
      const status = [];
      if (isRunning) status.push(running);
      if (item.last?.status === "waiting" || item.history.some((entry) => entry.status === "waiting")) status.push(waiting);
      if (item.origin === "conversation") status.push(origin);
      if (!item.notifications) status.push(muted);
      badges.hidden = !status.length;
      reconcile(badges, status);
      const project = item.project;
      projectText.hidden = !project;
      if (project) setText(projectText, `프로젝트: ${project.state === "missing" ? "삭제된 프로젝트" :
        projectLabel({ name: project.name, archived: project.state === "archived" })}`);
      conversationNote.hidden = !item.conversation_id || !agentRuntime;
    }
    return { key, el, runNow, remove, home, toggle, updateStatus, disabled: null };
  }
  function render(snap) {
    const state = snap.ai.routines;
    const current = state.items.find((item) => item.id === currentId);
    if (currentId && !current && snap.loaded) editing = false;
    details.hidden = !editing;
    env.setWide?.(editing);
    historyField.hidden = !current;
    form.hidden = !editing;
    create.disabled = !editable(snap) || saving;
    submit.disabled = create.disabled || zoneSaving;
    cancel.disabled = saving;
    timezoneField.hidden = !state.timezone && !state.timezone_missing;
    zone.disabled = !editable(snap) || zoneSaving;
    zoneChange.hidden = !snap.ai.agent_settings || !state.timezone;
    if (zoneChange.hidden) closeZones();
    zoneChange.disabled = !editable(snap) || zoneSaving || zoneLoading || !zone.hidden;
    zoneCancel.disabled = zoneSaving;
    setText(zoneText, state.timezone ? `${state.timezone}${state.timezone_follows_system ? "" : " (직접 고름)"}` : "");
    zoneMissing.hidden = !state.timezone_missing;
    setText(zoneMissing, state.timezone_missing ? `선택한 시간대(${state.timezone_missing})를 찾을 수 없어 Windows의 시간대를 사용합니다.` : "");
    showError(hostIssue, state.error);
    empty.hidden = !snap.loaded || state.items.length > 0;
    if (editing) {
      choiceOptions(snap);
      paintHistory(current, editable(snap));
    }
    const ids = new Set(state.items.map((item) => item.id));
    for (const [id, entry] of rows) {
      if (ids.has(id)) continue;
      entry.toggle?.dispose();
      rows.delete(id);
    }
    const disabled = !editable(snap);
    reconcile(list, state.items.map((item) => {
      const key = JSON.stringify([item.name, item.paused, item.completed, item.schedule, item.local_at, item.next_run_at_ms, item.home_conversation_id]);
      let entry = rows.get(item.id);
      if (entry?.key !== key) {
        entry?.toggle?.dispose();
        entry = row(item, key);
        rows.set(item.id, entry);
      }
      if (entry.disabled !== disabled) {
        entry.disabled = disabled;
        entry.toggle?.setDisabled(disabled);
        entry.remove.disabled = disabled;
        if (entry.home) entry.home.disabled = disabled;
      }
      entry.updateStatus(item, state.running?.routine_id === item.id || pendingRuns.has(item.id), Boolean(snap.ai.agent_settings));
      entry.runNow.disabled = disabled || Boolean(state.running) || pendingRuns.size > 0;
      return entry.el;
    }));
  }
  return scope.bind(render);
}

/** @param {string | {pageId: string}} [route] */
export function mount(root, env, route = "projects") {
  const page = typeof route === "string" ? catalog().resolveRoute(route).pageId : route.pageId;
  if (page === "routines") return mountRoutines(root, env);
  if (page === "projects") return mountProjects(scopeFor(root, env));
  if (page === "archived-chats") return mountArchive(scopeFor(root, env));
  throw new RangeError(`Unsupported work settings page: ${page}`);
}

export function mountPage(route, context, env = /** @type {any} */ ({})) {
  return mount(context.main, { ...env, ...context }, route);
}
