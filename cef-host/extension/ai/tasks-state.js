import { arr, str } from "./shared.js";

// ---- tasks page data (shape: docs/CEF_C6_TASKS.md) ---------------------------------------

const TASK_STATUS = {
  running: "진행 중", waiting_approval: "승인 대기", completed: "완료", failed: "오류", cancelled: "취소됨",
  limit_reached: "한도 도달", refused: "거절됨", interrupted: "중단됨", unknown: "알 수 없음",
};
// The status of the session of a v1 conversation (docs/CEF_CUTOVER.md 2.2): in an agent core the task list is
// the list of the conversations with what their session is doing. The labels map directly
// to session execution states (Running / Needs review / Failed / Done).
const SESSION_STATUS = { running: "진행 중", suspended: "확인 필요", errored: "오류", interrupted: "중단됨", idle: "완료", unknown: "알 수 없음" };
const TASK_LIMIT = 100;
const TASK_PREVIEW = 100;
const count = (value) => (Number.isInteger(value) && value >= 0 ? value : 0);

// An item with a `run_id` is a run of the old structure; one without is the session of a v1 conversation
// (`session: true`): { conversation_id, title, status, updated_at_ms, provider, model }.
function normalizeTasks(raw) {
  const tasks = raw && typeof raw === "object" ? raw : {};
  const attention = tasks.attention && typeof tasks.attention === "object" ? tasks.attention : {};
  const items = arr(tasks.items).slice(0, TASK_LIMIT)
    .filter((item) => item && typeof item === "object")
    .map((item) => {
      if (typeof item.run_id === "string" && item.run_id) {
        return {
          run_id: item.run_id,
          conversation_id: typeof item.conversation_id === "string" ? item.conversation_id : "",
          title: str(item.title),
          status: Object.hasOwn(TASK_STATUS, item.status) ? item.status : "unknown",
          started_at_ms: typeof item.started_at_ms === "number" && Number.isFinite(item.started_at_ms) ? item.started_at_ms : null,
          tools: count(item.tools),
          writes: count(item.writes),
          can_retry: item.can_retry === true,
        };
      }
      if (typeof item.conversation_id === "string" && item.conversation_id) {
        return {
          session: true,
          conversation_id: item.conversation_id,
          title: str(item.title),
          status: Object.hasOwn(SESSION_STATUS, item.status) ? item.status : "unknown",
          updated_at_ms: typeof item.updated_at_ms === "number" && Number.isFinite(item.updated_at_ms) && item.updated_at_ms > 0 ? item.updated_at_ms : null,
          provider: str(item.provider),
          model: str(item.model),
          // What the list shows of the conversation besides its title (docs/CEF_R11_TASKS.md 3): the start of its
          // last answer on one line, its project, and whether it is a run of a routine. A core that says none of
          // them gives an empty preview, no project and a conversation of the user.
          preview: Array.from(str(item.preview).replace(/\s+/g, " ").trim()).slice(0, TASK_PREVIEW).join(""),
          project_id: typeof item.project_id === "string" ? item.project_id : "",
          // The project the routine of a run is filed under, for the list only (the run itself is in no project).
          // Present only when there is one, so a core that says none gives the shape it always did.
          ...(typeof item.routine_project_id === "string" && item.routine_project_id ? { routine_project_id: item.routine_project_id } : {}),
          routine: item.routine === true,
          // Something happened in it since the user last looked (docs/CEF_R11_TASKS.md 3).
          unread: item.unread === true,
        };
      }
      return null;
    })
    .filter(Boolean);
  // The session that waits for the user first (docs/CEF_CUTOVER.md 2.2): which conversation, with what, and the
  // line the core says about it. Only when the core names it.
  const session = attention.session && typeof attention.session === "object" ? attention.session : {};
  const waiting = typeof session.conversation_id === "string" && session.conversation_id && typeof session.suspension_id === "string" && session.suspension_id
    ? { conversation_id: session.conversation_id, suspension_id: session.suspension_id, kind: str(session.kind), text: str(attention.text) } : null;
  return { items, attention: { approval: attention.approval === true, ...(waiting ? { waiting } : {}) } };
}

export { SESSION_STATUS, TASK_STATUS, normalizeTasks };
