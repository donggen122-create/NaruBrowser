import { arr, nonNegInt, str } from "./shared.js";

// ---- memory (shape: docs/CEF_C8_MEMORY.md) -----------------------------------------------

const MEMORY = { text: 500, items: 200, trash: 200, total: 4000 };
const EPISODE_RETENTION = [30, 90, 0];

// A message source of the v1 runtime is `v1:<row id>:<row time>` (src/shell_core.rs). Only exactly that shape (two
// plain safe integers) points at a row; anything else (an old source such as "m9") only opens its conversation.
function memorySourceTarget(source) {
  if (!source || source.kind !== "message" || typeof source.conversation_id !== "string" || source.conversation_id === "") return null;
  const match = /^v1:(\d{1,15}):(\d{1,15})$/.exec(typeof source.message_id === "string" ? source.message_id : "");
  return match ? { conversationId: source.conversation_id, rowId: Number(match[1]), at: Number(match[2]) } : null;
}

function normalizeMemory(raw) {
  const memory = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const time = (value) => (typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 8640000000000000 ? value : null);
  const source = (value) => {
    const s = value && typeof value === "object" ? value : {};
    return {
      kind: s.kind === "message" || s.kind === "import" ? s.kind : "user",
      conversation_id: str(s.conversation_id), message_id: str(s.message_id), title: str(s.title),
    };
  };
  const valid = (item) => item && typeof item === "object" && typeof item.id === "string" && item.id !== "" && typeof item.text === "string";
  return {
    enabled: memory.enabled !== false,
    items: arr(memory.items).filter(valid).slice(0, MEMORY.items).map((item) => ({
      id: item.id, text: item.text, enabled: item.enabled !== false, source: source(item.source), updated_at_ms: time(item.updated_at_ms),
    })),
    trash: arr(memory.trash).filter(valid).slice(0, MEMORY.trash).map((item) => ({ id: item.id, text: item.text, deleted_at_ms: time(item.deleted_at_ms) })),
    used_chars: nonNegInt(memory.used_chars) ? memory.used_chars : 0,
    limit_chars: nonNegInt(memory.limit_chars) && memory.limit_chars > 0 ? memory.limit_chars : MEMORY.total,
    omitted: nonNegInt(memory.omitted) ? memory.omitted : 0,
    error: str(memory.error),
  };
}

function normalizeEpisodes(raw) {
  const episodes = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const items = [];
  const ids = new Set();
  for (const item of arr(episodes.items)) {
    if (!item || typeof item !== "object" || !str(item.id).trim() || ids.has(item.id) || !str(item.text).trim()) continue;
    ids.add(item.id);
    items.push({
      id: item.id, text: item.text, conversation_id: str(item.conversation_id),
      row_id: nonNegInt(item.row_id) ? item.row_id : null,
      row_at: nonNegInt(item.row_at) ? item.row_at : null,
      at_ms: nonNegInt(item.at_ms) && item.at_ms <= 8640000000000000 ? item.at_ms : null,
    });
  }
  return {
    enabled: episodes.enabled === true,
    retention_days: EPISODE_RETENTION.includes(episodes.retention_days) ? episodes.retention_days : 30,
    items,
    error: str(episodes.error),
  };
}

function normalizeDream(raw) {
  const dream = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const topics = [];
  const topicNames = new Set();
  for (const item of arr(dream.topics)) {
    if (!str(item?.topic).trim() || !str(item.text).trim() || topicNames.has(item.topic)) continue;
    topicNames.add(item.topic);
    topics.push({ topic: item.topic, text: item.text, source_ids: [...new Set(arr(item.source_ids).filter((id) => str(id).trim()))] });
  }
  const history = [];
  const runIds = new Set();
  for (const item of arr(dream.history)) {
    if (!str(item?.id).trim() || runIds.has(item.id)) continue;
    runIds.add(item.id);
    history.push({
      id: item.id, at_ms: nonNegInt(item.at_ms) && item.at_ms <= 8640000000000000 ? item.at_ms : null,
      model: str(item.model), automatic: item.automatic === true, changed: nonNegInt(item.changed) ? item.changed : null,
      reverted: item.reverted === true, can_revert: item.can_revert === true,
    });
  }
  return { automatic: dream.automatic === true, running: dream.running === true, available: dream.available === true, topics, history, error: str(dream.error), notice: str(dream.notice) };
}

function normalizeRecall(raw) {
  return {
    enabled: raw?.enabled === true,
    ready: raw?.ready === true,
    loading: raw?.loading === true,
    error: str(raw?.error),
    revision: nonNegInt(raw?.revision) ? raw.revision : null,
  };
}

export {
  EPISODE_RETENTION,
  MEMORY,
  memorySourceTarget,
  normalizeDream,
  normalizeEpisodes,
  normalizeMemory,
  normalizeRecall,
};
