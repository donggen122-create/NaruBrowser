import { button, h, option, reconcile, setText } from "./dom.js";
import { composerToolsApi } from "./legacy.js";
import { offeredProjects, paintProjectMark, projectLabel } from "./projects.js";
import { DELETE_HOME_QUESTION } from "./routines-state.js";
import { LIMITS, MENU_SEARCH_FROM, SEARCH_DELAY_MS, arr, chars, providerName, str } from "./shared.js";
import { canEdit } from "./state.js";

const WORKSPACE_CONVERSATIONS_CHANGED = "naru:workspace-conversations-changed";
const ARCHIVE_PAGE_SIZE = 20;

/**
 * @param {import("../types/naru-api.d.ts").ArchivedConversationSummary[]} archive
 * @param {number} index
 * @param {Set<string>} removed
 */
function archivedConversationPage(archive, index, removed) {
  const rows = removed.size ? archive.filter((item) => !removed.has(item.id)) : archive;
  const last = Math.max(0, Math.ceil(rows.length / ARCHIVE_PAGE_SIZE) - 1);
  const page = Math.min(Math.max(0, index), last);
  const start = page * ARCHIVE_PAGE_SIZE;
  return { items: rows.slice(start, start + ARCHIVE_PAGE_SIZE), index: page, more: page < last, total: rows.length };
}

// ---- conversation list of the settings page (search, filter, project, rows with their actions) ----
// The list of the conversation page is the sidebar of shell-frame.js.

function conversationList(doc, ctrl, opts = {}) {
  const ui = opts.ui || { projectId: null };
  const win = opts.win || globalThis;
  let archived = false;
  let draft = null;
  let timer = null;
  let composing = false;

  const projectSelect = h(doc, "select", { attrs: { "aria-label": "프로젝트", "data-role": "list-project" } });
  const filter = h(doc, "select", { attrs: { "aria-label": "대화 보기", "data-role": "list-filter" } }, [option(doc, "normal", "대화"), option(doc, "archived", "보관함")]);
  const search = h(doc, "input", { cls: "search-input", attrs: { type: "search", "aria-label": "대화 검색", placeholder: "대화 검색", "data-role": "search", maxlength: String(LIMITS.search) } });
  const status = h(doc, "p", { cls: "list-status", attrs: { "data-role": "list-status", role: "status" } });
  const list = h(doc, "ul", { cls: "conversation-list", attrs: { "data-role": "conversation-list" } });
  const tools = h(doc, "div", { cls: "list-tools" }, [projectSelect, filter]);
  const el = h(doc, "div", { cls: "conversation-panel" }, [search, tools, status, list]);

  function flush() {
    if (timer !== null) { win.clearTimeout(timer); timer = null; }
    if (draft === null || composing) return;
    const { ai } = ctrl.snapshot();
    if (draft !== ai.workspace.query) ctrl.send({ type: "ai_search_conversations", query: draft });
  }
  function queue() {
    if (timer !== null) win.clearTimeout(timer);
    timer = win.setTimeout(flush, SEARCH_DELAY_MS);
  }
  search.addEventListener("compositionstart", () => { composing = true; });
  search.addEventListener("compositionend", () => { composing = false; update(); });
  search.addEventListener("input", () => { if (!composing) update(); });
  function update() {
    draft = Array.from(search.value).slice(0, LIMITS.search).join("").trim();
    queue();
  }
  projectSelect.addEventListener("change", () => { ui.projectId = projectSelect.value || null; render(ctrl.snapshot()); if (opts.onProject) opts.onProject(); });
  filter.addEventListener("change", () => { archived = filter.value === "archived"; render(ctrl.snapshot()); });

  const entries = new Map();
  let projectKey = null;

  function makeEntry(item) {
    const title = h(doc, "span", { cls: "row-title" });
    const meta = h(doc, "span", { cls: "row-meta" });
    const mark = h(doc, "span", { cls: "project-mark", attrs: { "data-role": "project-mark" } });
    mark.hidden = true;
    const main = h(doc, "div", { cls: "conversation-row" }, [title, mark, meta]);
    const row = h(doc, "li", { attrs: { "data-id": item.id } }, [main]);
    const entry = { row, main, title, meta, mark, item, editing: false, confirming: false };
    const open = button(doc, "열기", () => {
      ctrl.send({ type: "ai_select_conversation", id: entry.item.id }).then((result) => { if (result.ok && opts.onOpen) opts.onOpen(entry.item.id); });
    }, "small-button", "open");
    const rename = button(doc, "이름 바꾸기", () => { entry.editing = true; titleInput.value = entry.item.title; syncRow(entry); titleInput.focus(); }, "small-button", "rename");
    const archive = button(doc, "", () => ctrl.send({ type: "ai_archive_conversation", id: entry.item.id, archived: !entry.item.archived }), "small-button", "archive");
    const remove = button(doc, "삭제", () => { entry.confirming = true; syncRow(entry); }, "small-button is-danger", "delete");
    const assign = h(doc, "select", { attrs: { "aria-label": "프로젝트 지정", "data-role": "assign" } });
    assign.addEventListener("change", () => {
      const snap = ctrl.snapshot();
      const projectId = assign.value || null;
      if (!canEdit(snap) || (projectId && !offeredProjects(snap.ai.workspace).some((p) => p.id === projectId))) {
        render(snap);
        return;
      }
      return ctrl.send({ type: "ai_assign_project", id: entry.item.id, project_id: projectId });
    });
    const titleInput = h(doc, "input", { attrs: { type: "text", "aria-label": "대화 이름", maxlength: String(LIMITS.title), "data-role": "title-input" } });
    const save = button(doc, "저장", () => {
      const value = titleInput.value.trim();
      if (!value || chars(value) > LIMITS.title) return;
      ctrl.send({ type: "ai_rename_conversation", id: entry.item.id, title: value });
      entry.editing = false; syncRow(entry);
    }, "small-button", "rename-save");
    const cancelEdit = button(doc, "취소", () => { entry.editing = false; syncRow(entry); }, "small-button", "rename-cancel");
    const editBox = h(doc, "div", { cls: "inline-edit", attrs: { "data-role": "rename-box" } }, [titleInput, save, cancelEdit]);
    // The home conversation of a routine takes the routine with it (docs/CEF_R10_ROUTINES.md 6.4).
    const confirmText = h(doc, "p", { text: entry.item.routine_home ? DELETE_HOME_QUESTION : "이 대화와 모든 메시지를 삭제할까요?", attrs: { "data-role": "delete-question" } });
    const confirmYes = button(doc, "대화 삭제", () => { ctrl.send({ type: "ai_delete_conversation", id: entry.item.id }); entry.confirming = false; syncRow(entry); }, "small-button is-danger", "delete-confirm");
    const confirmNo = button(doc, "취소", () => { entry.confirming = false; syncRow(entry); }, "small-button", "delete-cancel");
    const confirmBox = h(doc, "div", { cls: "confirm", attrs: { "data-role": "delete-box" } }, [confirmText, h(doc, "div", { cls: "row-actions" }, [confirmNo, confirmYes])]);
    const actions = h(doc, "div", { cls: "row-actions" }, [open, rename, archive, remove]);
    row.appendChild(actions);
    row.appendChild(assign);
    row.appendChild(editBox);
    row.appendChild(confirmBox);
    Object.assign(entry, { open, rename, archive, remove, assign, titleInput, editBox, confirmBox, actions, assignKey: null });
    return entry;
  }

  function syncRow(entry) {
    entry.editBox.hidden = !entry.editing;
    entry.confirmBox.hidden = !entry.confirming;
    entry.actions.hidden = entry.editing || entry.confirming;
  }

  function render(snap) {
    const { ai } = snap;
    const w = ai.workspace;
    // Project options shared by the filter and the assignment selects of the rows.
    // The filter lists put-away projects too (marked): their conversations are still found here.
    const key = JSON.stringify(w.projects.map((p) => [p.id, str(p.name), p.archived === true]));
    if (key !== projectKey) {
      reconcile(projectSelect, [option(doc, "", "모든 프로젝트"), ...w.projects.map((p) => option(doc, p.id, projectLabel(p)))]);
      projectKey = key;
    }
    if (ui.projectId && !w.projects.some((p) => p.id === ui.projectId)) ui.projectId = null;
    projectSelect.value = ui.projectId || "";
    projectSelect.disabled = !w.ready;
    filter.value = archived ? "archived" : "normal";
    filter.disabled = !w.ready;
    search.disabled = !w.ready;
    if (draft !== null && draft === w.query && timer === null) draft = null;
    if (draft === null && !composing && search.value.trim() !== w.query) search.value = w.query;

    const waiting = draft !== null && draft !== w.query;
    const matches = w.ready && !waiting
      ? w.conversations.filter((item) => item.archived === archived && (!ui.projectId || item.project_id === ui.projectId))
      : [];
    const ids = new Set(matches.map((item) => item.id));
    for (const id of [...entries.keys()]) if (!ids.has(id)) entries.delete(id);
    const names = new Map(w.projects.map((p) => [p.id, str(p.name)]));
    const rows = matches.map((item) => {
      let entry = entries.get(item.id);
      if (!entry) { entry = makeEntry(item); entries.set(item.id, entry); }
      entry.item = item;
      setText(entry.title, str(item.title));
      entry.main.setAttribute("title", str(item.title));
      setText(entry.meta, [providerName(item.provider), names.get(item.project_id)].filter(Boolean).join(" · "));
      paintProjectMark(doc, entry.mark, w.projects.find((p) => p.id === item.project_id));
      const editable = canEdit(snap);
      setText(entry.archive, item.archived ? "복원" : "보관");
      for (const control of [entry.open, entry.rename, entry.archive, entry.remove, entry.assign, entry.titleInput]) control.disabled = !editable;
      // A move offers the projects not put away, and the row's own project even when it is.
      const assignKey = key + "\n" + (item.project_id || "");
      if (entry.assignKey !== assignKey) {
        reconcile(entry.assign, [option(doc, "", "프로젝트 없음"), ...offeredProjects(w, item.project_id).map((p) => option(doc, p.id, projectLabel(p)))]);
        entry.assignKey = assignKey;
      }
      entry.assign.value = names.has(item.project_id) ? item.project_id : "";
      syncRow(entry);
      return entry.row;
    });
    reconcile(list, rows);
    setText(status, !w.ready ? "" : waiting ? "대화를 검색하는 중입니다."
      : rows.length ? "" : w.query ? "검색에 일치하는 대화가 없습니다." : archived ? "보관된 대화가 없습니다." : "저장된 대화가 없습니다.");
  }

  return { el, render };
}

// ---- compact conversation switcher (side panel) --------------------------------------

// The title of the conversation on the screen, as a button that opens the list of conversations (the side
// panel's header). A press on an entry selects it, as the select did; the last entry is "설정" when the page
// gives `openSettings`. The button itself never rests (settings stay reachable); the entries of the
// conversations rest while a run goes on, as the select did.
function conversationSwitcher(doc, ctrl, opts = {}) {
  const T = composerToolsApi();
  const label = h(doc, "span", { cls: "panel-switcher-label" });
  const button = h(doc, "button", { cls: "ui-button panel-switcher", attrs: { type: "button", "aria-label": "대화 선택", "data-role": "switcher" } }, [
    label, h(doc, "span", { cls: "ui-tool-chev", attrs: { "aria-hidden": "true" } }, [T.icon(doc, "chevron-down", 12)]),
  ]);
  const holder = h(doc, "div", { cls: "panel-switcher-holder" }, [button]);
  // Without the conversations of routine runs, except the one that is shown (docs/CEF_R10_ROUTINES.md 6.1).
  const listed = (w) => w.conversations.filter((item) => !item.archived && (!item.routine_run || item.id === w.active_id));
  const nameOf = (w) => {
    const active = w.conversations.find((item) => item.id === w.active_id) || arr(w.subagents).find((item) => item.id === w.active_id);
    return (active && str(active.title)) || "새 대화";
  };
  function items() {
    const snap = ctrl.snapshot();
    const w = snap.ai.workspace;
    const off = !canEdit(snap);
    const rows = listed(w).map((item) => ({
      id: item.id, label: str(item.title) || "새 대화", role: "radio", group: "conversation", checked: item.id === w.active_id, disabled: off, dataRole: "switcher-option",
      onSelect: () => { if (item.id !== ctrl.snapshot().ai.workspace.active_id) ctrl.send({ type: "ai_select_conversation", id: item.id }); },
    }));
    const out = rows.length > MENU_SEARCH_FROM ? [{ type: "search", placeholder: "대화 검색", label: "대화 검색" }, ...rows] : rows;
    if (opts.openSettings) out.push({ type: "separator" }, { id: "settings", label: "설정", icon: "gear", dataRole: "open-settings-top", onSelect: () => opts.openSettings() });
    return out;
  }
  const menu = T.menuButton(doc, {
    button, parent: holder, placement: "bottom-start", label: "대화 선택", dataRole: "switcher-menu", win: opts.win, items,
    key: () => {
      const snap = ctrl.snapshot();
      const w = snap.ai.workspace;
      return JSON.stringify([w.active_id, canEdit(snap), listed(w).map((item) => [item.id, str(item.title)])]);
    },
  });
  return {
    el: holder,
    render(snap) {
      const name = nameOf(snap.ai.workspace);
      setText(label, name);
      button.setAttribute("title", name);
      menu.refresh(false);
    },
  };
}

export { archivedConversationPage, conversationList, conversationSwitcher, WORKSPACE_CONVERSATIONS_CHANGED };
