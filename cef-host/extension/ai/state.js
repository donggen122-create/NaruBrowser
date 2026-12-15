import { normalizeAgent, normalizeContext, normalizePermissions, normalizeTabChoices } from "./agent-state.js";
import { sessionCardsApi } from "./legacy.js";
import { normalizeMcp } from "./mcp-state.js";
import { normalizeDream, normalizeEpisodes, normalizeMemory, normalizeRecall } from "./memory-state.js";
import { normalizeQueue } from "./queue-state.js";
import { normalizeRoutines } from "./routines-state.js";
import { PROVIDERS, arr, nonNegInt, str } from "./shared.js";
import { normalizeSkills } from "./skills-state.js";
import { normalizeTasks } from "./tasks-state.js";

// ---- the move of the conversations into the new structure (docs/CEF_CUTOVER.md 3.4, 3.5) ----

const MIGRATION_STATUS = ["none", "running", "done", "done_with_errors"];
// `ai.migration`, or null when the core never moved anything in this profile.
function normalizeMigration(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const count = (value) => (nonNegInt(value) ? value : 0);
  return {
    status: MIGRATION_STATUS.includes(raw.status) ? raw.status : "none",
    done: count(raw.done),
    total: count(raw.total),
    migrated: count(raw.migrated),
    failed: arr(raw.failed).filter((item) => item && typeof item === "object" && typeof item.id === "string").map((item) => ({ id: item.id, title: str(item.title), reason: str(item.reason) })),
    queue_items: arr(raw.queue_items).filter((item) => item && typeof item === "object").map((item) => ({ conversation_id: str(item.conversation_id), title: str(item.title), prompt: str(item.prompt) })),
    backup: typeof raw.backup === "string" && raw.backup !== "" ? raw.backup : null,
  };
}

const migrationRunning = (ai) => !!ai.migration && ai.migration.status === "running";
// A conversation the core could not move: it stays in the old shape and is read through `ai.messages`.
const unmovedConversation = (item) => !!item && item.migrated === false;
// Still in the old shape while the core runs the new runtime (it would be moved by a retry).
const oldShapeConversation = (ai, item) => unmovedConversation(item) || (!!ai.agent_settings && !!item && item.runtime !== "v1");
function unmovedActive(ai) {
  const w = ai.workspace;
  return unmovedConversation(w.conversations.find((item) => item.id === w.active_id));
}
const migrationFailure = (ai, id) => (ai.migration && ai.migration.failed.find((item) => item.id === id)) || null;

// A conversation a subagent works in: the core marks it with `subagent { parent_id, description, profile, read_only }`.
const isSubagent = (item) => !!item && !!item.subagent && typeof item.subagent === "object" && typeof item.subagent.parent_id === "string";
// The conversation shown when it is the conversation of a subagent, else null.
function activeSubagent(ai) {
  const w = ai && ai.workspace;
  return (w && w.active_id && arr(w.subagents).find((item) => item.id === w.active_id)) || null;
}

// Reasoning effort of the model menu (docs/CEF_R9_SESSIONS.md 4): the fixed order and the names shown.
const THINKING_LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const THINKING_NAMES = { off: "끔", minimal: "최소", low: "낮음", medium: "보통", high: "높음", xhigh: "매우 높음", max: "최대" };

function normalizeAi(raw) {
  const ai = raw && typeof raw === "object" ? raw : {};
  const w = ai.workspace && typeof ai.workspace === "object" ? ai.workspace : {};
  const idString = (item) => item && typeof item === "object" && typeof item.id === "string";
  const mainConversation = (item) => !item.side_chat_parent_id && item.trigger?.type !== "sidechat";
  return {
    provider: PROVIDERS.includes(ai.provider) ? ai.provider : "openai-codex",
    model: str(ai.model),
    providers: arr(ai.providers)
      .filter((item) => item && PROVIDERS.includes(item.provider))
      .map((item) => ({
        ...item,
        ...(Array.isArray(item.models) ? { models: item.models.filter(idString) } : {}),
        ...(typeof item.verified === "boolean" ? { verified: item.verified } : {}),
      })),
    models: arr(ai.models).filter(idString),
    login_url: typeof ai.login_url === "string" ? ai.login_url : null,
    login_busy: ai.login_busy === true,
    running: ai.running === true,
    messages: arr(ai.messages).filter((item) => item && typeof item === "object"),
    error: str(ai.error),
    agent: normalizeAgent(ai.agent),
    tasks: normalizeTasks(ai.tasks),
    routines: normalizeRoutines(ai.routines),
    permissions: normalizePermissions(ai.permissions),
    memory: normalizeMemory(ai.memory),
    episodes: normalizeEpisodes(ai.episodes),
    dream: normalizeDream(ai.dream),
    recall: normalizeRecall(ai.recall),
    skills: normalizeSkills(ai.skills),
    mcp: normalizeMcp(ai.mcp),
    queue: normalizeQueue(ai.queue),
    context: normalizeContext(ai.context),
    context_total_chars: nonNegInt(ai.context_total_chars) ? ai.context_total_chars : normalizeContext(ai.context).reduce((sum, item) => sum + (item ? item.chars : 0), 0),
    tab_choices: normalizeTabChoices(ai.tab_choices),
    migration: normalizeMigration(ai.migration),
    workspace: {
      ready: w.ready === true,
      error: str(w.error),
      active_id: typeof w.active_id === "string" ? w.active_id : null,
      project_id: typeof w.project_id === "string" ? w.project_id : null,
      query: str(w.query),
      projects: arr(w.projects).filter(idString),
      conversations: arr(w.conversations).filter(idString).filter((item) => !isSubagent(item) && mainConversation(item)),
      ...(Array.isArray(w.archived_conversations) ? {
        archived_conversations: w.archived_conversations.filter(idString).map((item) => ({
          id: item.id,
          title: str(item.title),
          project_id: typeof item.project_id === "string" ? item.project_id : null,
          routine_home: typeof item.routine_home === "string" ? item.routine_home : null,
        })),
      } : {}),
      // The conversations of subagents (docs/CEF_R13_SUBAGENTS.md 2.6): in no list, reached from the line of their parent.
      subagents: arr(w.conversations).filter(idString).filter(isSubagent),
    },
    // v1 agent runtime state (docs/CEF_R2_AGENT_RUNTIME.md 8.2); present only for a v1 active conversation.
    ...(ai.session && typeof ai.session === "object" && !Array.isArray(ai.session) ? { session: ai.session } : {}),
    // The core runs the new agent runtime (docs/CEF_R4_PERMISSIONS.md 8): new conversations become v1.
    ...(ai.agent_settings && typeof ai.agent_settings === "object" && !Array.isArray(ai.agent_settings)
      ? { agent_settings: { default_permission_mode: ["read-only", "guard", "full-access"].includes(ai.agent_settings.default_permission_mode) ? ai.agent_settings.default_permission_mode : "guard", follow_up_behavior: ai.agent_settings.follow_up_behavior === "steer" ? "steer" : "queue", default_thinking_level: THINKING_LEVELS.includes(ai.agent_settings.default_thinking_level) ? ai.agent_settings.default_thinking_level : null, default_fast_mode: typeof ai.agent_settings.default_fast_mode === "boolean" ? ai.agent_settings.default_fast_mode : null, ...(ai.agent_settings.attach && typeof ai.agent_settings.attach === "object" && !Array.isArray(ai.agent_settings.attach) ? { attach: ai.agent_settings.attach } : {}) } } : {}),
  };
}

// The v1 session state when the active conversation uses the new runtime, else null.
function v1Session(ai) {
  if (!ai || !ai.session) return null;
  const w = ai.workspace;
  const current = w && w.conversations.find((item) => item.id === w.active_id);
  // The list is what a search left of it: a conversation that is shown may not be in it. The session
  // state is sent for the conversation shown, and its id is that conversation's.
  if (!current) return w && w.active_id && ai.session.id === w.active_id ? ai.session : null;
  return current.runtime === "v1" ? ai.session : null;
}

// A conversation that does not exist yet in an agent core: it will run on the v1 runtime.
function v1Draft(ai) {
  return !!ai && !!ai.agent_settings && !v1Session(ai) && ai.messages.length === 0;
}

// The composer of the new runtime is in use: a v1 conversation, or a new conversation of an agent core.
const newRuntime = (ai) => !!(v1Session(ai) || v1Draft(ai));

// `ai_new_conversation`. In an agent core the new conversation starts with the final-confirm choice the
// user made last (docs/CEF_R4_PERMISSIONS.md 5): the browser remembers it, the core does not.
function newConversationCommand(ai, win, projectId) {
  const command = { type: "ai_new_conversation", project_id: projectId || null };
  const cards = sessionCardsApi();
  const remembered = ai && ai.agent_settings
    ? (cards && typeof cards.readFinalConfirm === "function" ? cards.readFinalConfirm(win) : readFinalConfirm(win))
    : null;
  if (remembered !== null) command.final_confirm = remembered;
  return command;
}

const FINAL_CONFIRM_KEY = "naru.final-confirm";
function readFinalConfirm(win) {
  try {
    const value = win && win.localStorage ? win.localStorage.getItem(FINAL_CONFIRM_KEY) : null;
    return value === "1" ? true : value === "0" ? false : null;
  } catch { return null; }
}

function started(ai) {
  const session = v1Session(ai);
  if (session) return !!session.last_row_id || session.status !== "idle";
  return (Array.isArray(ai?.messages) && ai.messages.length > 0) || ai?.running === true || ai?.agent?.running === true;
}

function archivedActive(ai) {
  const w = ai && ai.workspace;
  if (!w || !w.active_id) return false;
  return w.conversations.some((item) => item.id === w.active_id && item.archived === true)
    || arr(w.archived_conversations).some((item) => item.id === w.active_id);
}

function providerInfo(ai, provider) {
  return ai.providers.find((item) => item.provider === provider) || null;
}

function isConnected(ai, provider = ai.provider) {
  const info = providerInfo(ai, provider);
  return !!info && info.available === true && info.connected === true;
}

const busy = (ai) => ai.running || ai.login_busy || ai.agent.running;
const canEdit = (snap) => snap.ai.workspace.ready && !snap.ai.running && !snap.ai.agent.running;

export {
  THINKING_LEVELS,
  THINKING_NAMES,
  activeSubagent,
  archivedActive,
  busy,
  canEdit,
  isConnected,
  isSubagent,
  migrationFailure,
  migrationRunning,
  newConversationCommand,
  newRuntime,
  normalizeAi,
  normalizeMigration,
  oldShapeConversation,
  providerInfo,
  readFinalConfirm,
  started,
  unmovedActive,
  unmovedConversation,
  v1Draft,
  v1Session,
};
