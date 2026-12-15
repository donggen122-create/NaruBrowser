import { arr, chars, nonNegInt, str } from "./shared.js";

// ---- agent / page context state (shape: docs/CEF_C2_AGENT.md) ----------------------------

const TOOL_NAMES = {
  list_tabs: "선택된 탭 확인",
  inspect_tab: "페이지 내용 읽기",
  open_tab: "새 백그라운드 탭 열기",
  navigate: "기존 탭 이동",
  click: "클릭",
  fill: "입력",
  scroll: "스크롤",
};
const TOOL_STATES = {
  running: "진행 중", ok: "완료", complete: "완료", error: "실패", cancelled: "중지됨", denied: "거절됨",
};
const APPROVAL_TOOLS = ["open_tab", "navigate", "click", "fill", "scroll"];
const ACTION_TOOLS = ["click", "fill", "scroll"];
const TARGET_FIELD_LIMIT = 1024;
const FILL_TEXT_LIMIT = 8192;
const AGENT_STATUS_LIMIT = 160;
const AGENT_TOOL_LIMIT = 24;
const isAgentId = (value) => typeof value === "string" && /^[0-9A-Za-z-]{8,64}$/.test(value);

function isWebUrl(value) {
  if (typeof value !== "string" || !/^https?:\/\//i.test(value) || /[\s\u0000-\u001f\u007f]/.test(value)) return false;
  try { const url = new URL(value); return !!url.hostname && !url.username && !url.password; } catch { return false; }
}

function normalizeAction(tool, value) {
  if (!value || typeof value !== "object") return null;
  if (tool === "scroll") {
    if ((value.direction !== "up" && value.direction !== "down") || !Number.isSafeInteger(value.pixels) || value.pixels <= 0) return null;
    return { target_role: "", target_name: "", text: "", direction: value.direction, pixels: value.pixels };
  }
  if (typeof value.target_role !== "string" || !value.target_role) return null;
  if (value.target_name != null && typeof value.target_name !== "string") return null;
  const out = {
    target_role: value.target_role.slice(0, TARGET_FIELD_LIMIT), target_name: str(value.target_name).slice(0, TARGET_FIELD_LIMIT),
    text: "", direction: null, pixels: null,
  };
  if (tool === "fill") {
    if (typeof value.text !== "string") return null;
    out.text = value.text.slice(0, FILL_TEXT_LIMIT);
  }
  return out;
}

const REMEMBER_VALUES = ["once", "run", "site"];
const LEVELS = ["ask", "allow", "deny"];
const RULE_LIMIT = 500;
const GRANT_LIMIT = 50;
function webOrigin(value) {
  if (typeof value !== "string" || !isWebUrl(value)) return "";
  try { return new URL(value).origin; } catch { return ""; }
}
// Valid unique values; missing or empty means a one-time answer only.
function normalizeRememberOptions(value) {
  const list = arr(value).filter((item, index, all) => REMEMBER_VALUES.includes(item) && all.indexOf(item) === index);
  return list.length ? list : ["once"];
}
const hostOf = (origin) => { try { return new URL(origin).host; } catch { return origin; } };

function normalizeApproval(value, runId) {
  if (!value || typeof value !== "object" || !runId || value.run_id !== runId) return null;
  if (!isAgentId(value.call_id) || !isAgentId(value.approval_id) || !APPROVAL_TOOLS.includes(value.tool)) return null;
  if (!nonNegInt(value.expires_in_ms)) return null;
  const key = [value.run_id, value.call_id, value.approval_id].join("/");
  if (ACTION_TOOLS.includes(value.tool)) {
    if (value.destination_url != null) return null;
    const action = normalizeAction(value.tool, value.action);
    if (!action) return null;
    const current = str(value.current_url);
    if (value.tool !== "scroll" && !current) return null;
    return {
      run_id: value.run_id, call_id: value.call_id, approval_id: value.approval_id, tool: value.tool,
      current_url: current, target_title: "", destination_url: null, origin: webOrigin(value.origin), action,
      remember_options: normalizeRememberOptions(value.remember_options),
      expires_in_ms: value.expires_in_ms, key,
    };
  }
  if (!isWebUrl(value.destination_url)) return null;
  const current = value.tool === "navigate" ? str(value.current_url) : "";
  if (value.tool === "navigate" && !current) return null;
  return {
    run_id: value.run_id, call_id: value.call_id, approval_id: value.approval_id, tool: value.tool,
    current_url: current, target_title: value.tool === "navigate" ? str(value.target_title) : "",
    destination_url: value.destination_url, origin: new URL(value.destination_url).origin, action: null,
    remember_options: ["once"],
    expires_in_ms: value.expires_in_ms, key,
  };
}

function normalizeAgent(raw) {
  const agent = raw && typeof raw === "object" ? raw : {};
  const available = agent.available === true;
  const enabled = available && agent.enabled === true;
  const running = available && agent.running === true;
  const runId = isAgentId(agent.run_id) ? agent.run_id : null;
  return {
    available, enabled, running,
    mode: agent.mode === "navigate" || agent.mode === "act" ? agent.mode : "read",
    run_id: runId,
    status: available ? str(agent.status).slice(0, AGENT_STATUS_LIMIT).trim() : "",
    tools: available ? arr(agent.tools).slice(0, AGENT_TOOL_LIMIT)
      .filter((tool) => tool && typeof tool === "object" && Object.hasOwn(TOOL_NAMES, tool.name) && Object.hasOwn(TOOL_STATES, tool.status))
      .map((tool) => ({ name: tool.name, status: tool.status })) : [],
    approval: running ? normalizeApproval(agent.approval, runId) : null,
    run_grants: running ? arr(agent.run_grants).slice(0, GRANT_LIMIT)
      .filter((grant) => grant && typeof grant === "object" && ACTION_TOOLS.includes(grant.tool) && webOrigin(grant.origin))
      .map((grant) => ({ origin: webOrigin(grant.origin), tool: grant.tool })) : [],
  };
}

function normalizePermissions(raw) {
  const value = raw && typeof raw === "object" ? raw : {};
  return {
    rules: arr(value.rules).slice(0, RULE_LIMIT)
      .filter((rule) => rule && typeof rule === "object" && ACTION_TOOLS.includes(rule.tool) && LEVELS.includes(rule.level) && webOrigin(rule.origin))
      .map((rule) => ({ origin: webOrigin(rule.origin), tool: rule.tool, level: rule.level })),
    error: str(value.error),
  };
}

const CONTEXT_LIMIT_CHARS = 60000;
const CONTEXT_ITEM_LIMIT = 20;
const TAB_CHOICE_LIMIT = 50;

function urlHost(url) {
  if (!isWebUrl(url)) return "";
  try { return new URL(url).host; } catch { return ""; }
}

const DEFAULT_TITLES = { page: "현재 페이지", selection: "선택한 글자", file: "파일", image: "이미지" };

function normalizeContextItem(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const kind = raw.kind === "selection" || raw.kind === "file" || raw.kind === "image" ? raw.kind : "page";
  const text = kind === "image" ? "" : str(raw.text);
  return {
    kind,
    tab_id: nonNegInt(raw.tab_id) ? raw.tab_id : null,
    title: str(raw.title) || DEFAULT_TITLES[kind],
    url: str(raw.url),
    bytes: nonNegInt(raw.bytes) ? raw.bytes : 0,
    width: nonNegInt(raw.width) ? raw.width : 0,
    height: nonNegInt(raw.height) ? raw.height : 0,
    mime: str(raw.mime),
    text,
    truncated: raw.truncated === true,
    stale: raw.stale === true,
    stale_reason: raw.stale_reason === "closed" || raw.stale_reason === "navigated" ? raw.stale_reason : null,
    chars: kind === "image" ? 0 : nonNegInt(raw.chars) ? raw.chars : chars(text),
  };
}

// Accepts the current array shape and the older single object / null shapes.
function normalizeContext(raw) {
  const list = Array.isArray(raw) ? raw : raw && typeof raw === "object" ? [raw] : [];
  return list.slice(0, CONTEXT_ITEM_LIMIT).map(normalizeContextItem).filter(Boolean);
}

function normalizeTabChoices(raw) {
  return arr(raw).slice(0, TAB_CHOICE_LIMIT)
    .filter((item) => item && typeof item === "object" && nonNegInt(item.tab_id))
    .map((item) => ({ tab_id: item.tab_id, title: str(item.title), url: str(item.url), active: item.active === true }));
}

function normalizeAttachments(raw) {
  return arr(raw).slice(0, CONTEXT_ITEM_LIMIT)
    .filter((item) => item && typeof item === "object" && !Array.isArray(item))
    .map((item) => ({
      kind: item.kind === "selection" || item.kind === "file" || item.kind === "image" ? item.kind : "page",
      title: str(item.title), url: str(item.url), stale: item.stale === true, chars: nonNegInt(item.chars) ? item.chars : 0,
      bytes: nonNegInt(item.bytes) ? item.bytes : 0, width: nonNegInt(item.width) ? item.width : 0, height: nonNegInt(item.height) ? item.height : 0,
    }));
}

const staleNote = (item) => (item.stale_reason === "closed" ? "탭이 닫혔습니다"
  : item.kind === "selection" ? "원본 페이지가 바뀌었을 수 있습니다" : "이후 페이지가 바뀌었습니다");

export {
  CONTEXT_LIMIT_CHARS,
  LEVELS,
  TOOL_NAMES,
  TOOL_STATES,
  hostOf,
  normalizeAgent,
  normalizeAttachments,
  normalizeContext,
  normalizePermissions,
  normalizeTabChoices,
  staleNote,
  urlHost,
};
