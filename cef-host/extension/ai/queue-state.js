import { PROVIDERS, arr, nonNegInt, str } from "./shared.js";

// ---- message queue (shape: docs/CEF_C10_QUEUE.md) ----------------------------------------

const QUEUE = { max: 5, preview: 80 };
const QUEUE_MODES = { read: "읽기", navigate: "탭 작업", act: "페이지 조작" };

function normalizeQueue(raw) {
  const queue = raw && typeof raw === "object" ? raw : {};
  const items = arr(queue.items).filter((item) => item && typeof item === "object" && typeof item.id === "string" && item.id !== "").slice(0, 50).map((item) => ({
    id: item.id,
    conversation_id: typeof item.conversation_id === "string" ? item.conversation_id : null,
    title: str(item.title),
    prompt: str(item.prompt),
    provider: PROVIDERS.includes(item.provider) ? item.provider : null,
    model: str(item.model),
    mode: Object.prototype.hasOwnProperty.call(QUEUE_MODES, item.mode) ? item.mode : "off",
    attachments: nonNegInt(item.attachments) ? item.attachments : 0,
    queued_at_ms: nonNegInt(item.queued_at_ms) ? item.queued_at_ms : 0,
  }));
  return { items, paused: queue.paused === true, reason: str(queue.reason), notice: str(queue.notice) };
}

const queueFull = (ai) => ai.queue.items.length >= QUEUE.max;

export { QUEUE, QUEUE_MODES, normalizeQueue, queueFull };
