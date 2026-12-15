import { arr, nonNegInt, str } from "./shared.js";

// ---- MCP servers (Naru Extensions & Automation > Skills & MCP) ---------------------------------

const MCP = { name: 32, secret: 10000 };
const MCP_WARNING = "이 명령은 나루와 같은 권한으로 이 PC에서 실행됩니다.";
const HEADER_NAME_RE = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
const MCP_STATUSES = ["connect", "connecting", "connected", "reconnect", "unreachable", "invalid_server"];
const MCP_AUTH_STATUSES = ["not_required", "authorized", "required"];
const MCP_AUTH_TYPES = ["auto", "none", "headers"];

// Presets. `server` is exactly what ai_mcp_save receives.
const MCP_PRESETS = [
  { id: "granola", name: "Granola", description: "회의 노트를 검색합니다.", server: { enabled: true, transport: { kind: "streamable-http", url: "https://mcp.granola.ai/mcp", auth: { type: "auto" } } } },
  { id: "figma", name: "Figma", description: "디자인 작업을 합니다. Figma Desktop에서 로컬 MCP 서버를 켜 두어야 합니다.", server: { enabled: true, transport: { kind: "streamable-http", url: "http://127.0.0.1:3845/mcp", auth: { type: "none" } } } },
  { id: "blender", name: "Blender", description: "3D 장면을 다룹니다. uv와 Blender MCP 애드온이 필요합니다.", server: { enabled: true, transport: { kind: "stdio", command_line: "uvx blender-mcp", env: {} } } },
];

// Toast and dialog texts for MCP server operations.
const MCP_TEXT = {
  authStart: "인증을 시작하지 못했습니다.",
  unsafeAuthUrl: "안전하지 않은 인증 주소라서 열지 않았습니다.",
  saveOrConnect: "MCP 서버를 저장하거나 연결하지 못했습니다.",
  enable: "MCP 서버를 켜지 못했습니다.",
  delete: "MCP 서버를 지우지 못했습니다.",
  load: "서버 정보를 불러오지 못했습니다.",
  tools: "도구 목록을 불러오지 못했습니다.",
  connectFail: (name, message) => `${name}에 연결하지 못했습니다.${message ? ` ${message}` : ""}`,
  cancelFail: (name) => `${name} 연결 취소에 실패했습니다.`,
  refreshFail: (name) => `${name} 도구를 새로 고치지 못했습니다.`,
  testOk: (name) => `${name}에 연결되었습니다.`,
  presetPrepare: (name) => `${name}을(를) 준비하지 못했습니다.`,
  presetClean: (name) => `${name}을(를) 정리하지 못했습니다.`,
};

function normalizeMcp(raw) {
  const mcp = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const obj = (value) => (value && typeof value === "object" && !Array.isArray(value) ? value : null);
  const strings = (value) => arr(value).filter((item) => typeof item === "string");
  const nullableStr = (value) => (typeof value === "string" && value !== "" ? value : null);
  const seen = new Set();
  const servers = [];
  for (const item of arr(mcp.servers)) {
    const s = obj(item);
    const t = s && obj(s.transport);
    if (!s || !t || typeof s.name !== "string" || s.name === "" || seen.has(s.name)) continue;
    let transport;
    if (t.kind === "stdio") transport = { kind: "stdio", command_line: str(t.command_line), env_names: strings(t.env_names) };
    else if (t.kind === "streamable-http") {
      const a = obj(t.auth) || {};
      transport = { kind: "streamable-http", url: str(t.url), auth: { type: MCP_AUTH_TYPES.includes(a.type) ? a.type : "auto", client_id: nullableStr(a.client_id), has_client_secret: a.has_client_secret === true } };
    } else continue;
    const c = obj(s.connection) || {};
    seen.add(s.name);
    servers.push({
      name: s.name, enabled: s.enabled === true, transport,
      connection: {
        status: MCP_STATUSES.includes(c.status) ? c.status : "connect",
        auth_status: MCP_AUTH_STATUSES.includes(c.auth_status) ? c.auth_status : "not_required",
        message: nullableStr(c.message), authorization_url: nullableStr(c.authorization_url),
      },
      tools_cached: nonNegInt(s.tools_cached) ? s.tools_cached : 0,
      refreshed_at_ms: typeof s.refreshed_at_ms === "number" && Number.isFinite(s.refreshed_at_ms) && s.refreshed_at_ms >= 0 ? s.refreshed_at_ms : null,
    });
  }
  return { servers, error: str(mcp.error) };
}

// Name rules (1.2, 1.3): 1 to 32 characters of [A-Za-z0-9_-]; typed text is filtered, not rejected.
const filterMcpName = (text) => String(text).replace(/[^A-Za-z0-9_-]/g, "").slice(0, MCP.name);

function mcpNameProblem(name) {
  const text = String(name);
  if (text === "") return "이름을 입력해 주세요.";
  if (text.length > MCP.name) return `이름은 ${MCP.name}자까지 쓸 수 있습니다.`;
  if (!/^[A-Za-z0-9_-]+$/.test(text)) return "이름에는 영문, 숫자, _, -만 쓸 수 있습니다.";
  return "";
}

// `_2`, `_3`... until unique, always within 32 characters.
function uniqueMcpName(base, taken) {
  const clean = filterMcpName(base);
  const used = taken instanceof Set ? taken : new Set(taken);
  if (clean !== "" && !used.has(clean)) return clean;
  const stem = clean === "" ? "server" : clean;
  for (let n = 2; ; n += 1) {
    const suffix = `_${n}`;
    const candidate = stem.slice(0, MCP.name - suffix.length) + suffix;
    if (!used.has(candidate)) return candidate;
  }
}

// 3.13: https anywhere, http only for loopback hosts. Redirects and credentials are never accepted.
function isLoopbackHost(host) {
  const name = String(host).replace(/^\[|\]$/g, "").toLowerCase();
  if (name === "localhost" || name.endsWith(".localhost") || name === "0.0.0.0" || name === "::1" || name === "::") return true;
  return /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(name);
}

function mcpUrlProblem(url) {
  const text = String(url).trim();
  if (text === "") return "주소를 입력해 주세요.";
  const rule = "원격 MCP 주소는 https여야 합니다. 이 PC의 개발 서버만 http://localhost 같은 루프백 주소를 쓸 수 있습니다.";
  let u;
  try { u = new (globalThis.URL || URL)(text); } catch { return "올바른 주소가 아닙니다."; }
  if (u.protocol !== "https:" && u.protocol !== "http:") return rule;
  if (!u.hostname) return "올바른 주소가 아닙니다.";
  if (u.username || u.password) return "주소에 사용자 이름이나 비밀번호를 넣을 수 없습니다.";
  if (u.protocol === "http:" && !isLoopbackHost(u.hostname)) return rule;
  return "";
}

// Only https (or loopback http) authorization pages are ever opened (3.5, 3.13).
function isSafeAuthUrl(url) {
  if (typeof url !== "string" || url === "" || /[\s\u0000-\u001f\u007f]/.test(url)) return false;
  return mcpUrlProblem(url) === "";
}

// Shell-like split of a one-line command (1.3): quotes and backslash escapes. Only the first token must exist.
function parseCommandLine(text) {
  const raw = String(text);
  if (/[\r\n]/.test(raw)) return { error: "명령은 한 줄로 입력해 주세요.", tokens: [] };
  const tokens = [];
  let current = "";
  let started = false;
  let quote = "";
  for (let i = 0; i < raw.length; i += 1) {
    const c = raw[i];
    if (quote === "'") { if (c === "'") quote = ""; else current += c; continue; }
    if (quote === '"') {
      if (c === '"') quote = "";
      else if (c === "\\" && (raw[i + 1] === '"' || raw[i + 1] === "\\")) { current += raw[i + 1]; i += 1; }
      else current += c;
      continue;
    }
    if (c === "'" || c === '"') { quote = c; started = true; }
    else if (c === "\\" && i + 1 < raw.length) { current += raw[i + 1]; i += 1; started = true; }
    else if (/\s/.test(c)) { if (started || current !== "") { tokens.push(current); current = ""; started = false; } }
    else { current += c; started = true; }
  }
  if (quote) return { error: "따옴표가 닫히지 않았습니다.", tokens: [] };
  if (started || current !== "") tokens.push(current);
  if (tokens.length === 0 || tokens[0] === "") return { error: "실행할 명령을 입력해 주세요.", tokens: [] };
  return { error: "", tokens };
}

// Lines of `NAME=value` (blank lines ignored). kind: "env" or "header".
function parseNameValueLines(text, kind) {
  const bad = kind === "header" ? "헤더는 줄마다 NAME=value 한 개씩 써 주세요." : "Env는 줄마다 NAME=value 형식으로 써 주세요.";
  const values = {};
  for (const line of String(text).split(/\r?\n/)) {
    if (line.trim() === "") continue;
    const at = line.indexOf("=");
    const name = at < 0 ? "" : line.slice(0, at).trim();
    if (name === "" || /\s/.test(name) || (kind === "header" && !HEADER_NAME_RE.test(name))) return { error: bad, values: {} };
    Object.defineProperty(values, name, { value: line.slice(at + 1).trim(), enumerable: true, writable: true, configurable: true });
  }
  return { error: "", values };
}

const linesOf = (values) => Object.entries(values && typeof values === "object" ? values : {}).filter(([, v]) => typeof v === "string").map(([k, v]) => `${k}=${v}`).join("\n");

function normalizeMcpUrl(url) {
  try {
    const u = new (globalThis.URL || URL)(String(url).trim());
    u.hash = "";
    const path = u.pathname === "/" ? "" : u.pathname.replace(/\/+$/, "");
    return `${u.protocol}//${u.host}${path}${u.search}`;
  } catch { return ""; }
}

// Does this server already stand for the preset? (http: normalized URL; stdio: same command line.)
function mcpPresetMatches(preset, server) {
  const p = preset.server.transport;
  const t = server.transport;
  if (p.kind !== t.kind) return false;
  if (p.kind === "stdio") return p.command_line.trim().split(/\s+/).join(" ") === t.command_line.trim().split(/\s+/).join(" ");
  return normalizeMcpUrl(p.url) === normalizeMcpUrl(t.url);
}

function mcpStatusDot(server) {
  if (server.transport.kind !== "streamable-http" || !server.enabled) return null;
  const c = server.connection;
  if (c.status === "connected") return c.auth_status === "required" ? { tone: "warn", label: "연결됨 · 인증 필요" } : { tone: "ok", label: "연결됨" };
  if (c.status === "unreachable") return { tone: "bad", label: "연결할 수 없음" };
  if (c.status === "invalid_server") return { tone: "bad", label: "잘못된 서버" };
  return null;
}

// One item list per server (6.2). `action` doubles as the data-action attribute.
function mcpMenuItems(server, settings = false) {
  const http = server.transport.kind === "streamable-http";
  const c = server.connection;
  const items = [];
  if (http) {
    if (c.status === "connect") items.push({ action: "connect", label: "연결" });
    else if (c.status === "connecting") items.push({ action: "cancel", label: "취소" });
    else if (c.status === "reconnect") items.push({ action: "reconnect", label: "다시 연결" });
    else if (c.status === "unreachable") items.push({ action: "retry", label: "다시 시도" });
    else if (c.status === "connected" && c.auth_status === "required") items.push({ action: "authorize", label: "인증" });
  }
  const endpoint = http ? server.transport.url : server.transport.command_line;
  if (!settings) items.push({ action: "edit", label: "고치기" });
  items.push({ action: "test", label: settings ? "연결 테스트" : "연결 시험", disabled: endpoint.trim() === "" });
  items.push({ action: "tools", label: "도구 보기" });
  if (server.enabled && (!http || c.status === "connected")) items.push({ action: "refresh", label: settings ? "도구 새로고침" : "도구 새로 고침" });
  if (settings) items.push({ action: "edit", label: "편집" });
  const authorized = http && c.status === "connected" && server.transport.auth.type === "auto";
  if (authorized) items.push({ action: "disconnect", label: settings ? "연결 해제" : "연결 끊기", danger: true });
  if (!authorized || settings) items.push({ action: "delete", label: settings ? "삭제" : "지우기", danger: true });
  return items;
}

// The only place that knows the shape of the server payload sent to / read from the core
// (ai_mcp_save, ai_mcp_test, ai_mcp_server_get) and core worker status JSON.
const MCP_SHAPE = {
  // form -> { server, client_secret? }
  build(form, enabled) {
    if (form.kind === "stdio") {
      return { server: { enabled, transport: { kind: "stdio", command_line: form.command.trim(), env: form.env } } };
    }
    const auth = form.auth === "none" ? { type: "none" }
      : form.auth === "headers" ? { type: "headers", headers: form.headers }
        : { type: "auto", ...(form.clientId.trim() !== "" ? { client_id: form.clientId.trim() } : {}) };
    const out = { server: { enabled, transport: { kind: "streamable-http", url: form.url.trim(), auth } } };
    if (form.auth === "auto" && form.clientSecret !== "") out.client_secret = form.clientSecret;
    return out;
  },
  // ai_mcp_server_get reply server -> form field values
  read(server, includeValues = true) {
    const t = server && typeof server === "object" && server.transport && typeof server.transport === "object" ? server.transport : null;
    if (!t) return null;
    if (t.kind === "stdio") return { kind: "stdio", command: str(t.command_line), env: includeValues ? linesOf(t.env) : "" };
    if (t.kind !== "streamable-http") return null;
    const a = t.auth && typeof t.auth === "object" ? t.auth : {};
    const auth = MCP_AUTH_TYPES.includes(a.type) ? a.type : "auto";
    return { kind: "streamable-http", url: str(t.url), auth, clientId: str(a.client_id), headers: includeValues ? linesOf(a.headers || t.headers) : "" };
  },
};

function relativeTime(ms, now) {
  if (typeof ms !== "number" || !Number.isFinite(ms)) return "알 수 없음";
  const seconds = Math.max(0, Math.round((now - ms) / 1000));
  if (seconds < 60) return "방금 전";
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}분 전`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}시간 전`;
  return `${Math.floor(hours / 24)}일 전`;
}

export {
  MCP,
  MCP_PRESETS,
  MCP_SHAPE,
  MCP_TEXT,
  MCP_WARNING,
  filterMcpName,
  isSafeAuthUrl,
  mcpMenuItems,
  mcpNameProblem,
  mcpPresetMatches,
  mcpStatusDot,
  mcpUrlProblem,
  normalizeMcp,
  normalizeMcpUrl,
  parseCommandLine,
  parseNameValueLines,
  relativeTime,
  uniqueMcpName,
};
