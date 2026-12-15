import { normalizeAttachments, staleNote, urlHost } from "./agent-state.js";
import { button, h, reconcile, setText } from "./dom.js";
import { sessionViewApi } from "./legacy.js";
import { memoryEditor } from "./memory.js";
import { MEMORY } from "./memory-state.js";
import { providerName, str } from "./shared.js";
import { v1Session } from "./state.js";

// ---- messages ------------------------------------------------------------------------

const MESSAGE_STATUS = {
  streaming: "답변을 작성하는 중입니다.",
  cancelled: "취소되었습니다.",
  error: "답변을 받지 못했습니다.",
};

// "기억하기": shows the button, or the editor while it is open.
function syncRemember(entry) {
  if (!entry.canRemember) entry.remembering = false;
  entry.actions.hidden = !entry.canRemember || entry.remembering;
  entry.editor.el.hidden = !entry.remembering;
}

function messageList(doc, ctrl, opts = {}) {
  const list = h(doc, "ol", { cls: "messages", attrs: { "data-role": "messages", "aria-live": "polite" } });
  // `emptyText: ""`: the page shows its own empty screen (the conversation page, shell-frame.js) and this line says nothing.
  const empty = h(doc, "p", { cls: "empty", text: typeof opts.emptyText === "string" ? opts.emptyText : "대화를 시작해 보세요.", attrs: { "data-role": "empty" } });
  const el = h(doc, "div", { cls: "messages-wrap" }, [empty, list]);
  const entries = [];
  let sessionView = null; // v1 renderer, created the first time a v1 conversation is active
  let waitingSource = null; // a transcript message requested before the session view exists: { target, since }
  const clock = () => (typeof opts.now === "function" ? opts.now() : Date.now());
  return {
    el,
    showTranscriptSource(target) {
      if (sessionView) return sessionView.focusSource(target);
      waitingSource = target ? { target, since: clock() } : null;
      return !!waitingSource;
    },
    render({ ai }) {
      if (v1Session(ai)) {
        if (!sessionView) {
          const api = sessionViewApi();
          if (api) {
            sessionView = api.createSessionView(doc, ctrl, {
              win: opts.win, now: opts.now, scroller: opts.scroller, emptyText: opts.emptyText,
              openSettings: opts.openSettings, onArtifactEdit: opts.onArtifactEdit,
            });
            el.appendChild(sessionView.el);
            const waiting = waitingSource;
            waitingSource = null;
            if (waiting && clock() - waiting.since < 15000) sessionView.focusSource(waiting.target);
          }
        }
        if (sessionView) { list.hidden = true; empty.hidden = true; sessionView.render({ ai }); return; }
      } else if (sessionView) {
        if (!sessionView.el.hidden) sessionView.destroy();
        sessionView.el.hidden = true;
        list.hidden = false;
      }
      const scroll = opts.scroller;
      const following = !scroll || scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight < 80;
      ai.messages.forEach((message, index) => {
        if (!entries[index]) {
          const role = h(doc, "strong", { cls: "message-role" });
          const text = h(doc, "div", { cls: "message-text" });
          const status = h(doc, "p", { cls: "message-status" });
          const routine = h(doc, "p", { cls: "message-routine muted", attrs: { "data-role": "message-routine" } });
          routine.hidden = true;
          const queued = h(doc, "p", { cls: "message-queued muted", text: "대기열에서 보냄", attrs: { "data-role": "message-queued" } });
          queued.hidden = true;
          const skill = h(doc, "p", { cls: "message-skill muted", attrs: { "data-role": "message-skill" } });
          skill.hidden = true;
          const sources = h(doc, "ul", { cls: "message-attachments", attrs: { "data-role": "message-attachments", "aria-label": "첨부" } });
          const entry = { role, routine, queued, skill, text, status, sources, key: null, remembering: false, messageId: "", messageText: "" };
          entry.editor = memoryEditor(doc, "remember", {
            label: "기억할 내용",
            onSave: (value) => ctrl.send({ type: "ai_memory_add", text: value, source: { kind: "message", conversation_id: ctrl.snapshot().ai.workspace.active_id, message_id: entry.messageId } }),
            onDone: () => { entry.remembering = false; syncRemember(entry); },
            onCancel: () => { entry.remembering = false; syncRemember(entry); },
          });
          entry.remember = button(doc, "기억하기", () => {
            entry.remembering = true;
            entry.editor.setValue(Array.from(entry.messageText).slice(0, MEMORY.text).join(""));
            syncRemember(entry);
            entry.editor.input.focus();
          }, "text-button", "remember");
          entry.actions = h(doc, "div", { cls: "row-actions message-actions" }, [entry.remember]);
          entry.editor.el.hidden = true;
          entry.row = h(doc, "li", {}, [role, text, sources, status, entry.actions, entry.editor.el, routine, queued, skill]);
          entries[index] = entry;
        }
        const entry = entries[index];
        const user = message.role === "user";
        entry.row.className = "message" + (user ? " is-user" : "");
        entry.row.setAttribute("data-status", str(message.status));
        setText(entry.role, user ? "나" : message.author ? providerName(message.author.provider) : "AI");
        entry.role.setAttribute("title", !user && message.author ? str(message.author.model) : "");
        const routineName = user && message.routine && typeof message.routine === "object" ? str(message.routine.name).trim() || "이름 없음" : "";
        setText(entry.routine, routineName ? `루틴: ${routineName}` : "");
        entry.routine.hidden = !routineName;
        entry.queued.hidden = !(user && message.queued === true);
        const skillMark = user && message.skill && typeof message.skill === "object" ? str(message.skill.title).trim() || str(message.skill.name).trim() : "";
        setText(entry.skill, skillMark ? `스킬: ${skillMark}` : "");
        entry.skill.hidden = !skillMark;
        setText(entry.text, str(message.text));
        const messageId = str(message.id);
        if (entry.messageId !== messageId) { entry.remembering = false; entry.editor.showError(""); }
        entry.messageId = messageId;
        entry.messageText = str(message.text);
        entry.canRemember = messageId !== "" && !!ai.workspace.active_id && entry.messageText.trim() !== "" && message.status !== "streaming";
        syncRemember(entry);
        const attached = user ? normalizeAttachments(message.attachments) : [];
        const sourceKey = JSON.stringify(attached);
        if (entry.key !== sourceKey) {
          entry.key = sourceKey;
          reconcile(entry.sources, attached.map((item) => {
            const host = urlHost(item.url);
            const title = item.title || host || "제목 없음";
            return h(doc, "li", {
              cls: "message-attachment" + (item.stale ? " is-stale" : ""),
              attrs: { "data-role": "message-attachment", "data-stale": item.stale ? "true" : "false" },
              text: `첨부: ${title}${host ? ` (${host})` : ""}${item.stale ? ` · ${staleNote(item)}` : ""}`,
            });
          }));
        }
        entry.sources.hidden = attached.length === 0;
        const note = MESSAGE_STATUS[message.status] || "";
        setText(entry.status, note);
        entry.status.hidden = !note;
      });
      entries.length = ai.messages.length;
      reconcile(list, entries.map((entry) => entry.row));
      empty.hidden = ai.messages.length > 0;
      if (scroll && following) scroll.scrollTop = scroll.scrollHeight;
    },
  };
}

export { messageList };
