import { button, h, reconcile, setText } from "./dom.js";
import { sessionViewApi } from "./legacy.js";
import { QUEUE, QUEUE_MODES } from "./queue-state.js";
import { LIMITS, chars, str } from "./shared.js";
import { v1Session } from "./state.js";

function queueView(doc, ctrl) {
  const rows = new Map(); // id -> entry; keeps open editors across state pushes
  let confirming = false;
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "queue-error" } });
  error.hidden = true;
  function showError(text) { setText(error, text || ""); error.hidden = !text; }
  async function run(command, fallback) {
    const reply = await ctrl.send(command);
    showError(reply.ok ? "" : str(reply.error, fallback));
    return reply;
  }

  const bannerText = h(doc, "span", { attrs: { "data-role": "queue-paused-text" } });
  const resume = button(doc, "다시 시작", () => run({ type: "ai_queue_resume" }, "다시 시작하지 못했습니다."), "small-button", "queue-resume");
  const banner = h(doc, "div", { cls: "queue-paused notice", attrs: { role: "status", "data-role": "queue-paused" } }, [bannerText, resume]);
  // Host notes about the queue itself (items removed with their conversation, a damaged file).
  const notice = h(doc, "p", { cls: "notice muted", attrs: { role: "status", "data-role": "queue-notice" } });
  notice.hidden = true;
  banner.hidden = true;
  const heading = h(doc, "strong", { cls: "queue-title", attrs: { "data-role": "queue-title" } });
  const clear = button(doc, "모두 지우기", () => { confirming = true; paint(); }, "small-button is-danger", "queue-clear");
  const list = h(doc, "ol", { cls: "queue-list", attrs: { "data-role": "queue-list", "aria-label": "대기열" } });
  const confirmText = h(doc, "p", { attrs: { "data-role": "queue-clear-text" } });
  const confirmNo = button(doc, "취소", () => { confirming = false; paint(); }, "small-button", "queue-clear-cancel");
  const confirmYes = button(doc, "모두 지우기 확인", async () => {
    confirming = false;
    await run({ type: "ai_queue_clear" }, "지우지 못했습니다.");
    paint();
  }, "small-button is-danger", "queue-clear-confirm");
  const confirmBox = h(doc, "div", { cls: "confirm", attrs: { "data-role": "queue-clear-box" } }, [confirmText, h(doc, "div", { cls: "row-actions" }, [confirmNo, confirmYes])]);
  confirmBox.hidden = true;
  const head = h(doc, "div", { cls: "queue-head" }, [heading, clear]);
  // v1 conversations replace this list: the dock shows the todo pill and the queued follow-ups (read only).
  const dockApi = sessionViewApi();
  const dock = dockApi ? dockApi.createDock(doc, ctrl) : null;
  const el = h(doc, "section", { cls: "queue", attrs: { "data-role": "queue", "aria-label": "대기열" } }, [...(dock ? [dock.el] : []), head, banner, notice, list, confirmBox, error]);
  el.hidden = true;
  let legacyHidden = false;

  function makeEntry(id) {
    const entry = /** @type {any} */ ({ id, editing: false, item: null });
    const number = h(doc, "span", { cls: "queue-number", attrs: { "data-role": "queue-number" } });
    const prompt = h(doc, "span", { cls: "queue-prompt", attrs: { "data-role": "queue-prompt", dir: "auto" } });
    const meta = h(doc, "span", { cls: "queue-meta muted", attrs: { "data-role": "queue-meta", dir: "auto" } });
    const input = h(doc, "textarea", { cls: "queue-input", attrs: { rows: "2", maxlength: String(LIMITS.prompt), "aria-label": "대기 중인 메시지 고치기", "data-role": "queue-edit-text" } });
    const editError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "queue-edit-error" } });
    editError.hidden = true;
    const fail = (text) => { setText(editError, text); editError.hidden = false; };
    const edit = button(doc, "고치기", () => { entry.editing = true; input.value = entry.item ? entry.item.prompt : ""; editError.hidden = true; paint(); input.focus(); }, "small-button", "queue-edit");
    const up = button(doc, "위로", () => run({ type: "ai_queue_move", id, delta: -1 }, "옮기지 못했습니다."), "small-button", "queue-up");
    const down = button(doc, "아래로", () => run({ type: "ai_queue_move", id, delta: 1 }, "옮기지 못했습니다."), "small-button", "queue-down");
    const remove = button(doc, "빼기", () => run({ type: "ai_queue_remove", id }, "빼지 못했습니다."), "small-button is-danger", "queue-remove");
    const actions = h(doc, "div", { cls: "row-actions queue-actions" }, [edit, up, down, remove]);
    const save = button(doc, "저장", async () => {
      const text = input.value.trim();
      if (!text) { fail("메시지를 입력하세요."); return; }
      if (chars(text) > LIMITS.prompt) { fail("메시지는 8,000자까지 보낼 수 있습니다."); return; }
      save.disabled = true;
      const reply = await ctrl.send({ type: "ai_queue_update", id, prompt: text });
      save.disabled = false;
      if (reply.ok) { entry.editing = false; editError.hidden = true; showError(""); } else fail(str(reply.error, "고치지 못했습니다."));
      paint();
    }, "small-button", "queue-edit-save");
    const cancel = button(doc, "취소", () => { entry.editing = false; editError.hidden = true; paint(); }, "small-button", "queue-edit-cancel");
    const editor = h(doc, "div", { cls: "queue-editor" }, [input, h(doc, "div", { cls: "row-actions" }, [cancel, save]), editError]);
    editor.hidden = true;
    entry.row = h(doc, "li", { cls: "queue-item", attrs: { "data-role": "queue-item", "data-id": id } }, [h(doc, "div", { cls: "queue-summary" }, [number, prompt, meta]), actions, editor]);
    Object.assign(entry, { number, prompt, meta, up, down, actions, input, editor });
    return entry;
  }

  function paint() {
    const { ai } = ctrl.snapshot();
    if (dock) {
      dock.render(ctrl.snapshot());
      if (v1Session(ai)) {
        for (const node of [head, banner, notice, list, confirmBox, error]) node.hidden = true;
        legacyHidden = true;
        el.className = "queue is-session"; // the dock alone, as wide as the composer (composer.css)
        el.hidden = !dock.visible();
        return;
      }
      if (legacyHidden) { legacyHidden = false; el.className = "queue"; head.hidden = false; list.hidden = false; error.hidden = !error.textContent; }
    }
    const queue = ai.queue;
    const live = new Set(queue.items.map((item) => item.id));
    for (const id of [...rows.keys()]) if (!live.has(id)) rows.delete(id);
    const nodes = [];
    queue.items.forEach((item, index) => {
      let entry = rows.get(item.id);
      if (!entry) { entry = makeEntry(item.id); rows.set(item.id, entry); }
      entry.item = item;
      setText(entry.number, String(index + 1));
      const chars80 = Array.from(item.prompt);
      setText(entry.prompt, chars80.length > QUEUE.preview ? chars80.slice(0, QUEUE.preview).join("") + "…" : item.prompt);
      entry.prompt.setAttribute("title", item.prompt);
      const parts = [];
      if (item.conversation_id && item.conversation_id !== ai.workspace.active_id) parts.push(`대화: ${item.title || "제목 없음"}`);
      if (QUEUE_MODES[item.mode]) parts.push(QUEUE_MODES[item.mode]);
      if (item.attachments > 0) parts.push(`첨부 ${item.attachments}개`);
      setText(entry.meta, parts.join(" · "));
      entry.meta.hidden = parts.length === 0;
      entry.up.disabled = index === 0;
      entry.down.disabled = index === queue.items.length - 1;
      entry.editor.hidden = !entry.editing;
      entry.actions.hidden = entry.editing;
      nodes.push(entry.row);
    });
    reconcile(list, nodes);
    if (queue.items.length === 0) confirming = false;
    el.hidden = queue.items.length === 0 && !queue.paused && !queue.notice;
    setText(notice, queue.notice);
    notice.hidden = !queue.notice;
    setText(heading, `대기열 ${queue.items.length}/${QUEUE.max}`);
    clear.hidden = queue.items.length === 0 || confirming;
    confirmBox.hidden = !confirming;
    setText(confirmText, `대기 중인 메시지 ${queue.items.length}개를 모두 지울까요?`);
    banner.hidden = !queue.paused;
    setText(bannerText, queue.paused ? (queue.reason ? `대기열이 멈췄습니다: ${queue.reason}` : "대기열이 멈췄습니다.") : "");
  }

  return { el, render: paint };
}

export { queueView };
