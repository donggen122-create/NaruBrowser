import { button, h, setText } from "./dom.js";
import { sessionCardsApi } from "./legacy.js";
import { arr, str } from "./shared.js";
import { activeSubagent, migrationFailure, migrationRunning, unmovedActive, v1Session } from "./state.js";

// ---- connection / error bar ----------------------------------------------------------

function statusBar(doc) {
  const connection = h(doc, "p", { cls: "notice", attrs: { role: "status", "data-role": "connection" } });
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "error" } });
  // While the core moves the conversations the workspace is locked; that is said quietly, not as an error.
  const migration = h(doc, "p", { cls: "notice", attrs: { role: "status", "data-role": "migration-progress" } });
  migration.hidden = true;
  const el = h(doc, "div", { cls: "status-bar" }, [connection, migration, error]);
  return {
    el,
    render(snap) {
      const moving = migrationRunning(snap.ai);
      migration.hidden = !moving;
      setText(migration, moving ? `대화를 새 구조로 옮기는 중입니다 (${snap.ai.migration.done}/${snap.ai.migration.total})` : "");
      connection.hidden = snap.connection === "online";
      setText(connection, snap.connection === "offline"
        ? "나루 호스트와 연결이 끊겼습니다. 다시 연결하는 중입니다."
        : "나루 호스트에 연결하는 중입니다.");
      const messages = [];
      for (const message of [snap.ai.error, moving ? "" : snap.ai.workspace.error, snap.commandError]) {
        if (message && !messages.includes(message)) messages.push(message);
      }
      error.hidden = messages.length === 0;
      setText(error, messages.join("\n"));
    },
  };
}

// The notice above the old transcript of a conversation that could not be moved (docs/CEF_CUTOVER.md 3.5):
// why, and a retry. The composer is locked by `locked()` of the composer; a refusal of the retry comes back
// through the command error of the status bar.
function unmovedNotice(doc, ctrl) {
  const text = h(doc, "span", { cls: "ui-notice-text", attrs: { "data-role": "unmoved-text" } });
  const retry = button(doc, "다시 시도", () => {
    const { ai } = ctrl.snapshot();
    if (ai.workspace.active_id) ctrl.send({ type: "ai_migration_retry", id: ai.workspace.active_id });
  }, "ui-button ui-button--outline ui-button--sm", "unmoved-retry");
  const el = h(doc, "div", { cls: "ui-notice ui-notice--warn", attrs: { role: "status", "data-role": "unmoved-notice" } }, [text, retry]);
  el.hidden = true;
  return {
    el,
    render({ ai }) {
      const shown = unmovedActive(ai);
      el.hidden = !shown;
      if (!shown) return;
      const failure = migrationFailure(ai, ai.workspace.active_id);
      setText(text, `이 대화는 새 구조로 옮기지 못했습니다.${failure && failure.reason ? ` ${failure.reason}` : ""}`);
      retry.disabled = migrationRunning(ai);
    },
  };
}

// The band above the conversation of a subagent (docs/CEF_R13_SUBAGENTS.md 2.6): what it is, and the way back to
// the conversation that started it. Nothing is written into such a conversation from here: the composer is hidden.
function subagentNotice(doc, ctrl) {
  const text = h(doc, "div", { attrs: { dir: "auto", "data-role": "subagent-text" } });
  const waiting = h(doc, "div", { text: "상위 대화에서 승인을 기다립니다.", attrs: { "data-role": "subagent-approval-wait" } });
  waiting.hidden = true;
  const back = button(doc, "상위 대화로", () => {
    const child = activeSubagent(ctrl.snapshot().ai);
    if (child) ctrl.send({ type: "ai_select_conversation", id: child.subagent.parent_id });
  }, "ui-button ui-button--outline ui-button--sm", "subagent-back");
  const el = h(doc, "div", { cls: "ui-notice ui-notice--quiet subagent-notice", attrs: { role: "status", "data-role": "subagent-notice" } }, [h(doc, "div", { cls: "ui-notice-text" }, [text, waiting]), back]);
  el.hidden = true;
  return {
    el,
    render({ ai }) {
      const child = activeSubagent(ai);
      el.hidden = !child;
      if (!child) return;
      const cardsApi = sessionCardsApi();
      const suspension = cardsApi && cardsApi.normalizeSuspension(v1Session(ai));
      waiting.hidden = !suspension || suspension.kind !== "approval";
      const name = str(child.subagent.description).trim() || str(child.title).trim();
      setText(text, `하위 에이전트${name ? ` · ${name}` : ""}${child.subagent.read_only === true ? " · 읽기 전용" : ""}`);
      back.disabled = !arr(ai.workspace.conversations).some((item) => item.id === child.subagent.parent_id);
    },
  };
}

export { statusBar, subagentNotice, unmovedNotice };
