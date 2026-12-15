// Pure view model for the v1 agent conversation (docs/CEF_R2_AGENT_RUNTIME.md 8.2/8.3).
// No DOM here: rows + live message + session state in, turns out.
// Works as a classic script (global NaruSessionModel) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const arr = (value) => (Array.isArray(value) ? value : []);
  const isObj = (value) => !!value && typeof value === "object" && !Array.isArray(value);
  const num = (value) => (typeof value === "number" && Number.isFinite(value) ? value : null);

  const OUTPUT_LIMIT = 8000; // chars of a tool output shown before "전체 출력 보기"
  const GROUP_MAX = 200;
  const MIN_HEADER_MS = 1000;
  const GAP_MS = 3600000; // date divider after an hour of silence
  const HIDDEN_TOOLS = new Set(["get_time", "write_todos", "subagent_wait"]);
  const FILE_TOOLS = { read_file: "read", write_file: "write", edit_file: "edit" };
  const PARTIAL_KEYS = ["path", "file_path", "title", "code", "action", "description", "task_id"];

  // ---- small pure helpers -------------------------------------------------------------------

  // 12초 / 3분 5초 / 1시간 2분 / 1일 2시간 3분
  function formatDuration(ms) {
    const total = Math.max(0, Math.floor((Number(ms) || 0) / 1000));
    const s = total % 60;
    const m = Math.floor(total / 60) % 60;
    const hours = Math.floor(total / 3600) % 24;
    const days = Math.floor(total / 86400);
    if (days > 0) return `${days}일 ${hours}시간 ${m}분`;
    if (total >= 3600) return `${hours}시간 ${m}분`;
    if (total >= 60) return `${m}분 ${s}초`;
    return `${s}초`;
  }

  function decodeJsonFragment(body) {
    try { return JSON.parse(`"${body}"`); } catch { /* incomplete escape at the end */ }
    const trimmed = body.replace(/\\u[0-9a-fA-F]{0,3}$/, "").replace(/\\$/, "");
    try { return JSON.parse(`"${trimmed}"`); } catch { return trimmed; }
  }

  // Tool arguments are an object in finished rows and a possibly unfinished JSON text while streaming.
  // Complete JSON -> the object. Otherwise only the short string fields (path, file_path, title).
  function parseToolArgs(raw) {
    if (isObj(raw)) return raw;
    if (typeof raw !== "string" || raw.trim() === "") return {};
    try {
      const value = JSON.parse(raw);
      return isObj(value) ? value : {};
    } catch { /* partial JSON */ }
    const out = {};
    for (const key of PARTIAL_KEYS) {
      const found = new RegExp(`"${key}"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)(?:"|\\\\?$)`).exec(raw);
      if (found) out[key] = decodeJsonFragment(found[1]);
    }
    return out;
  }

  // The last **bold phrase** of a thinking text, or null.
  function lastBoldPhrase(text) {
    const pattern = /\*\*([^\n*]+)\*\*/g;
    let last = null;
    let found;
    while ((found = pattern.exec(str(text))) !== null) { const phrase = found[1].trim(); if (phrase) last = phrase; }
    return last;
  }

  // Attachments of a user-message-metadata row (docs/CEF_R5_CONTEXT.md 1.2), a steering row, or the {type, name}
  // summary of a queued / steering item in the state. Unknown types are skipped, not dropped from the row.
  function normalizeAttachments(list) {
    const out = [];
    for (const item of arr(list)) {
      if (!isObj(item)) continue;
      const type = str(item.type);
      const base = { type, id: str(item.id), name: str(item.name) };
      if (type === "file") {
        const pasted = isObj(item.pastedText) ? { characterCount: num(item.pastedText.characterCount) || 0, preview: str(item.pastedText.preview) } : null;
        out.push({ ...base, mimeType: str(item.mimeType), path: str(item.path), size: num(item.size), pastedText: pasted });
      } else if (type === "directory") out.push({ ...base, path: str(item.path) });
      else if (type === "tab") out.push({ ...base, url: str(item.url), targetId: str(item.targetId), current: item.current === true });
      else if (type === "selection") out.push({ ...base, text: str(item.text), sourceKind: str(item.sourceKind), selectionKind: str(item.selectionKind), comment: str(item.comment), truncated: item.truncated === true });
    }
    return out;
  }

  const baseName = (path) => str(path).split(/[\\/]/).filter(Boolean).pop() || "";

  function textOf(content) {
    if (typeof content === "string") return content;
    return arr(content).filter((part) => part && part.type === "text" && typeof part.text === "string").map((part) => part.text).join("\n");
  }

  const sameText = (a, b) => str(a).split(/\s+/).filter(Boolean).join(" ") === str(b).split(/\s+/).filter(Boolean).join(" ");

  // Text of an assistant part without protocol leftovers; "" when only blanks remain.
  function cleanText(text) {
    const cleaned = str(text).replace(/<has_function_call>/g, "").replace(/<system-message>[\s\S]*?<\/system-message>/g, "");
    return cleaned.trim() === "" ? "" : cleaned.replace(/^\s*\n/, "").replace(/\s+$/, "");
  }

  // ---- tool lines -----------------------------------------------------------------------------

  const TOOL_ICONS = { read: "≡", write: "+", edit: "✎", tool: "⚙", group: "▦", question: "?", confirm: "✔", repl: "‹›", fetch: "◍", subagent: "⑂" };
  // repl icon kinds, one glyph per kind.
  const REPL_ICONS = { type: "⌨", tab: "❐", click: "⌖", scroll: "↕", screenshot: "▣", browser: "◍", code: "‹›" };
  const REPL_TITLE = "코드 실행";
  const REPL_REDACTED = "[redacted]";
  const REPL_ICON_GLOBALS = /\b(?:page|tabs|openTab|closeTab)\b/;
  const REPL_SUMMARY_GLOBALS = /\b(?:page|tabs|openTab|closeTab)\b|\bsnapshot\(/;
  /** @type {[string, RegExp][]} */
  const REPL_ACTIONS = [
    ["type", /\.(?:fill|type|pressSequentially|insertText)\(|\bkeyboard\./g],
    ["tab", /\b(?:openTab|closeTab)\b|\btabs\[/g],
    ["click", /\.(?:click|dblclick|tap|check)\(/g],
    ["scroll", /scrollIntoView|mouse\.wheel/g],
    ["screenshot", /\b(?:screenshot|annotatedScreenshot)\(/g],
  ];

  // Icon kind selection: with a browser global in the title or code, the icon kind is
  // the action (type, tab, click, scroll, screenshot) that appears LAST in the code; "browser" when none matches; else "code".
  function replIconKind(title, code) {
    if (!REPL_ICON_GLOBALS.test(code) && !REPL_ICON_GLOBALS.test(title)) return "code";
    const hay = `${title}\n${code}`;
    let best = "browser";
    let bestAt = -1;
    for (const [kind, pattern] of REPL_ACTIONS) {
      pattern.lastIndex = 0;
      let found;
      while ((found = pattern.exec(hay)) !== null) { if (found.index >= bestAt) { bestAt = found.index; best = kind; } }
    }
    return best;
  }

  // End index (exclusive) of the string literal starting at `i` (quote ', " or `); text.length when unterminated.
  function skipString(text, i) {
    const quote = text[i];
    let k = i + 1;
    while (k < text.length) {
      const ch = text[k];
      if (ch === "\\") { k += 2; continue; }
      if (ch === quote) return k + 1;
      if (quote === "`" && ch === "$" && text[k + 1] === "{") {
        let depth = 1;
        k += 2;
        while (k < text.length && depth > 0) {
          const c = text[k];
          if (c === "'" || c === '"' || c === "`") { k = skipString(text, k); continue; }
          if (c === "{") depth += 1; else if (c === "}") depth -= 1;
          k += 1;
        }
        continue;
      }
      k += 1;
    }
    return text.length;
  }

  // Top-level argument spans of the call whose "(" is at `open`. An unfinished call (streaming) yields what is there so far.
  function callArgs(text, open) {
    const args = [];
    let depth = 0;
    let start = open + 1;
    let k = open + 1;
    while (k < text.length) {
      const ch = text[k];
      if (ch === "'" || ch === '"' || ch === "`") { k = skipString(text, k); continue; }
      if (ch === "(" || ch === "[" || ch === "{") depth += 1;
      else if (ch === ")" || ch === "]" || ch === "}") {
        if (depth === 0) { args.push({ start, end: k }); return args; }
        depth -= 1;
      } else if (ch === "," && depth === 0) { args.push({ start, end: k }); start = k + 1; }
      k += 1;
    }
    args.push({ start, end: text.length });
    return args;
  }

  // Text typed by .fill/.type/.pressSequentially/.insertText calls becomes [redacted].
  // Only string literals (', " or `) are replaced: the LAST string-literal argument of a call. A literal in first position
  // followed by another non-object argument is a selector (page.fill(selector, value)) and stays. Variables and expressions stay.
  function redactCode(code) {
    const pattern = /\.(?:fill|type|pressSequentially|insertText)\s*\(/g;
    let out = "";
    let done = 0;
    let found;
    while ((found = pattern.exec(code)) !== null) {
      if (found.index < done) continue;
      const args = callArgs(code, found.index + found[0].length - 1);
      const literal = args.map((span) => {
        let a = span.start;
        while (a < span.end && /\s/.test(code[a])) a += 1;
        if (a >= span.end || !"'\"`".includes(code[a])) return null;
        const stop = skipString(code, a);
        return stop >= span.end || code.slice(stop, span.end).trim() === "" ? { start: a, end: Math.min(stop, span.end) } : null;
      });
      let pick = -1;
      for (let n = literal.length - 1; n >= 0; n -= 1) if (literal[n]) { pick = n; break; }
      if (pick === 0 && args.length >= 2 && !code.slice(args[1].start, args[1].end).trim().startsWith("{")) pick = -1;
      if (pick < 0) continue;
      const lit = literal[pick];
      if (!lit) continue;
      out += code.slice(done, lit.start) + REPL_REDACTED;
      done = lit.end;
      pattern.lastIndex = Math.max(pattern.lastIndex, done);
    }
    return out + code.slice(done);
  }
  // Tools with their own line wording and panel; never grouped (docs/CEF_R4_PERMISSIONS.md 6.3).
  const SPECIAL_TOOLS = { ask_user_question: "question", request_action_confirmation: "confirm" };
  const ANSWERS_MARK = "User responses to asked questions:";
  const CONFIRMED_MARK = "User confirmed the action";

  function resultText(result) {
    return result ? arr(result.content).filter((part) => part && part.type === "text").map((part) => str(part.text)).join("\n") : "";
  }

  function resultImages(result) {
    return result ? arr(result.content).filter((part) => part && part.type === "image" && typeof part.path === "string").map((part) => ({ path: part.path, mimeType: str(part.mimeType) })) : [];
  }

  // A failed result whose fix is in the settings (an MCP server to sign in to again, one that is down): { server, reason }.
  function settingsFixOf(result) {
    const d = result && result.isError && isObj(result.details) ? result.details : null;
    return d && d.open_settings === true ? { server: str(d.server), reason: str(d.reason) } : null;
  }

  function diffOf(result) {
    const diff = result && isObj(result.details) ? result.details.diff : null;
    return isObj(diff) ? diff : null;
  }

  // The unresolved suspension of a session state, or null. A resolved one (response or resolved_at_ms) is gone.
  function activeSuspension(session) {
    const sus = isObj(session) && isObj(session.suspension) ? session.suspension : null;
    if (!sus || !str(sus.id) || !["approval", "action-confirmation", "ask-user-question"].includes(str(sus.kind))) return null;
    if (num(sus.resolved_at_ms) !== null || (sus.response !== undefined && sus.response !== null)) return null;
    return sus;
  }

  // "- <header>: <answer>" lines under the marker; the answer of `header` with "custom: " removed, or null.
  function answerFor(text, header) {
    const at = text.indexOf(ANSWERS_MARK);
    if (at < 0 || !header) return null;
    const prefix = `- ${header}: `;
    for (const line of text.slice(at + ANSWERS_MARK.length).split(/\r?\n/)) {
      if (line.startsWith(prefix)) return line.slice(prefix.length).replace(/^custom: /, "");
    }
    return null;
  }

  function questionCount(args, text) {
    if (Array.isArray(args.questions)) return args.questions.length;
    const found = /Asked user (\d+) question/.exec(text);
    return found ? Number(found[1]) : 0;
  }

  function specialTitle(kind, args, text, phase, failed) {
    if (kind === "question") {
      if (failed) return "질문하지 못함";
      if (phase !== "past") return "질문 준비 중";
      return `질문 ${questionCount(args, text) || 1}개 함`;
    }
    if (phase !== "past") return "행동 검토 중";
    return failed || !text.startsWith(CONFIRMED_MARK) ? "행동 확인 안 됨" : "행동 확인됨";
  }

  // The search of the browsing history (docs/CEF_R12_TOOLS.md 3): a tool line with its own title, the ordinary output panel.
  function historyTitle(phase, failed) {
    if (failed) return "방문 기록 검색 실패";
    return phase === "present" ? "방문 기록 검색 중" : phase === "past" ? "방문 기록 검색함" : "방문 기록 검색";
  }

  // Tools of Naru itself whose line says what happened in words; every other tool shows its name
  // (docs/CEF_R10_ROUTINES.md 6, docs/CEF_R11_TASKS.md 5). A notice that was skipped is no failure: the line says
  // what was asked, the panel says what came of it.
  const NAMED_TOOLS = {
    routine_update: { present: "루틴 바꾸는 중", past: "루틴 바꿈", base: "루틴 바꾸기", failed: "루틴을 바꾸지 못함" },
    notification: { present: "알림 요청 중", past: "알림 요청함", base: "알림 요청", failed: "알림 요청 실패" },
    notify_parent: { present: "집 대화에 알리는 중", past: "집 대화에 알림", base: "집 대화에 알리기", failed: "집 대화에 알리지 못함" },
  };

  // ---- subagents (docs/CEF_R13_SUBAGENTS.md 2.6) ----
  //
  // A `spawn` call of the tool `subagent` is one line of the block "하위 에이전트 N개 실행 중 / 실행함": what the line
  // shows comes from `ai.session.subagents` (found by the id of the call) while the core knows the child, and from the
  // arguments and the result of the call otherwise. A `resume` call is an ordinary line; `list_models` is not drawn.
  const SUBAGENT_TOOL = "subagent";
  const SUBAGENT_STATUS = ["running", "waiting_approval", "completed", "failed", "stopped"];
  const subagentIsActive = (status) => status === "running" || status === "waiting_approval";
  const SUBAGENT_APPROVAL_ACTIVITY = "승인 대기 중";
  const SUBAGENT_PROFILES = ["default", "context_explorer", "code_explorer", "fork_self"];
  const subagentProfile = (value) => SUBAGENT_PROFILES.includes(value) ? value : "";
  const SUBAGENT_ACTIVITY = 100;
  const SUBAGENT_NAME = "하위 에이전트";

  function subagentAction(args, result) {
    const details = result && isObj(result.details) ? result.details : {};
    return str(args.action) || str(details.action);
  }

  const oneLine = (text, max) => { const flat = str(text).replace(/\s+/g, " ").trim(); return flat.length > max ? `${flat.slice(0, max)}…` : flat; };

  // What a subagent is doing, in the words of the page. The core gives one line (`activity`) and, while a tool call
  // of the subagent is going on, the name of that tool (`activity_tool`) with the title of the call as the line.
  function subagentActivity(raw) {
    if (raw.status === "waiting_approval") return SUBAGENT_APPROVAL_ACTIVITY;
    const line = oneLine(raw.activity, SUBAGENT_ACTIVITY);
    const tool = str(raw.activity_tool);
    if (!tool) return line;
    if (HIDDEN_TOOLS.has(tool)) return "생각 중";
    if (tool === "repl") return line || "코드 실행 중";
    if (FILE_TOOLS[tool]) return toolTitle(FILE_TOOLS[tool], tool, baseName(line), "present", false, "");
    if (tool === "webfetch") return `${hostOf(line) || "웹 페이지"} 가져오는 중`;
    return toolTitle("tool", tool, "", "present", false, "");
  }

  // `ai.session.subagents` -> { byCall: tool call id -> item, byTask: task id -> item }.
  function normalizeSubagents(session) {
    const byCall = new Map();
    const byTask = new Map();
    for (const raw of arr(session && session.subagents)) {
      if (!isObj(raw) || !str(raw.task_id)) continue;
      const item = {
        taskId: str(raw.task_id),
        callId: str(raw.tool_call_id),
        description: str(raw.description).trim(),
        profile: subagentProfile(raw.profile),
        background: raw.background === true,
        model: str(raw.model),
        status: SUBAGENT_STATUS.includes(raw.status) ? raw.status : "completed",
        startedAt: num(raw.started_at_ms),
        finishedAt: num(raw.finished_at_ms),
        activity: subagentActivity(raw),
      };
      if (item.callId) byCall.set(item.callId, item);
      byTask.set(item.taskId, item);
    }
    return { byCall, byTask };
  }

  // What a line of the block shows for one `spawn` call.
  function subagentOf(step, args, result, ctx, failed, text) {
    const known = ctx.subagents ? ctx.subagents.byCall.get(step.id) || null : null;
    const details = result && isObj(result.details) ? result.details : {};
    const description = (known && known.description) || str(args.description).trim() || str(details.description).trim() || SUBAGENT_NAME;
    if (known) return { ...known, description };
    // No child is known for the call: it has not been made yet, it was refused, or the conversation is gone.
    const notice = ctx.subagentNotices.get(str(details.task_id));
    const status = !result ? (ctx.streaming ? "running" : "stopped") : failed ? "failed" : notice ? notice.status : SUBAGENT_STATUS.includes(details.status) ? details.status : "completed";
    return {
      taskId: str(details.task_id), callId: step.id, description, profile: subagentProfile(args.subagent_profile) || subagentProfile(details.profile), model: str(details.model),
      background: details.background === true || args.run_in_background === true,
      status, startedAt: null, finishedAt: null,
      activity: status === "waiting_approval" ? SUBAGENT_APPROVAL_ACTIVITY : status === "failed" ? oneLine(text, SUBAGENT_ACTIVITY) || "실패" : status === "stopped" ? "중단됨" : "",
    };
  }

  function resumeTitle(args, ctx, phase, failed) {
    const known = ctx.subagents ? ctx.subagents.byTask.get(str(args.task_id)) || null : null;
    const base = failed ? "하위 에이전트를 이어 가지 못함" : phase === "present" ? "하위 에이전트 이어 가는 중" : phase === "past" ? "하위 에이전트 이어 감" : "하위 에이전트 이어 가기";
    return known && known.description ? `${base} · ${known.description}` : base;
  }

  // Title wording by tool and phase. phase: "present" (running), "past" (has a result), "base" (stopped, no result).
  function toolTitle(kind, name, fileName, phase, failed, skill) {
    if (kind === "tool" && Object.hasOwn(NAMED_TOOLS, name)) return failed ? NAMED_TOOLS[name].failed : NAMED_TOOLS[name][phase] || NAMED_TOOLS[name].base;
    if (kind === "tool") return name === "history_search" ? historyTitle(phase, failed) : name;
    // A read of a skill's SKILL.md (details.skill of the result, docs/CEF_R7_SKILLS.md 3): the skill is named, not the file.
    if (skill && kind === "read" && !failed && phase !== "base") return phase === "present" ? `${skill} 스킬 읽는 중` : `${skill} 스킬 사용`;
    const file = fileName || "파일";
    if (kind === "read") return failed ? "읽기 실패" : `${file} ${phase === "present" ? "읽는 중" : phase === "past" ? "읽음" : "읽기"}`;
    if (kind === "write") return failed ? "쓰기 실패" : `${file} ${phase === "present" ? "쓰는 중" : phase === "past" ? "씀" : "쓰기"}`;
    return failed ? "고치기 실패" : `${file} ${phase === "present" ? "고치는 중" : phase === "past" ? "고침" : "고치기"}`;
  }

  // The host of an address ("" when it is none).
  function hostOf(address) {
    try { return new URL(str(address)).host; } catch { return ""; }
  }

  // A webfetch line (docs/CEF_R12_TOOLS.md 2): the title of the page when the result has one, else the host.
  const FETCH_NAME_LIMIT = 80;
  function fetchTitle(args, result, phase, failed) {
    if (failed) return "가져오기 실패";
    const details = result && isObj(result.details) ? result.details : {};
    const found = str(details.title).trim() || hostOf(details.finalUrl) || hostOf(args.url) || "웹 페이지";
    const name = found.length > FETCH_NAME_LIMIT ? `${found.slice(0, FETCH_NAME_LIMIT)}…` : found;
    return `${name} ${phase === "present" ? "가져오는 중" : phase === "past" ? "가져옴" : "가져오기"}`;
  }

  // "<folder>/SKILL.md" -> "<folder>": the name of a skill that is being read and has no result yet.
  function skillFolderOf(path) {
    const parts = str(path).replace(/\\/g, "/").split("/").filter(Boolean);
    return parts.length >= 2 && parts[parts.length - 1] === "SKILL.md" ? parts[parts.length - 2] : "";
  }

  function makeLine(step, ctx) {
    const result = ctx.results.get(step.id) || null;
    const args = parseToolArgs(step.arguments);
    const kind = FILE_TOOLS[step.name] || SPECIAL_TOOLS[step.name] || (step.name === "repl" ? "repl" : step.name === "webfetch" ? "fetch" : "tool");
    const failed = !!(result && result.isError);
    const waiting = !result && !!ctx.suspendedId && step.id === ctx.suspendedId;
    const phase = result ? "past" : ctx.streaming || waiting ? "present" : "base";
    const diff = diffOf(result);
    const fileName = baseName(args.path || args.file_path || (diff && diff.path));
    // The name arrives with the result; while the call runs, a read of a file named SKILL.md is titled by its folder.
    const skill = kind === "read" && !failed ? (result ? (isObj(result.details) ? str(result.details.skill).trim() : "") : skillFolderOf(args.path || args.file_path)) : "";
    const images = resultImages(result);
    const text = resultText(result);
    const agentAction = step.name === SUBAGENT_TOOL ? subagentAction(args, result) : "";
    if (agentAction === "spawn") {
      const agent = subagentOf(step, args, result, ctx, failed, text);
      return {
        type: "line", key: step.id || step.fallbackKey, id: step.id, name: step.name, kind: "subagent", icon: TOOL_ICONS.subagent, iconKind: null, browser: false,
        phase: subagentIsActive(agent.status) ? "present" : result ? "past" : "base",
        title: agent.description, skill: "", error: agent.status === "failed", waiting: false, standalone: false, hasResult: !!result, success: !!result && !failed,
        stats: null, expand: "none", panel: null, images: [], fix: null, agent,
      };
    }
    let stats = null;
    if (!failed && diff && (kind === "write" || kind === "edit")) {
      stats = kind === "write" ? { added: num(diff.added) || 0, removed: null } : { added: num(diff.added) || 0, removed: num(diff.removed) || 0 };
    }
    let panel = null;
    if (kind === "question") {
      if (failed) panel = { type: "error", text: text || "질문에 실패했습니다." };
      else if (result) panel = { type: "questions", items: arr(args.questions).filter(isObj).map((q) => ({ question: str(q.question), answer: answerFor(text, str(q.header)) })) };
    } else if (kind === "confirm") {
      if (failed) panel = { type: "error", text: text || "도구 실행에 실패했습니다." };
      else if (str(args.title) || str(args.message)) panel = { type: "confirm", title: str(args.title), message: str(args.message) };
    } else if (kind === "write" || kind === "edit") {
      if (failed) panel = { type: "error", text: text || "도구 실행에 실패했습니다." };
      else if (diff) panel = { type: "diff", path: str(diff.path), added: num(diff.added) || 0, removed: num(diff.removed) || 0, patch: str(diff.patch), truncated: diff.truncated === true };
    } else if (kind === "repl") {
      const code = str(args.code);
      const cut = text.length > OUTPUT_LIMIT;
      const elapsed = result && isObj(result.details) ? num(result.details.elapsedMs) : null;
      // Only the redacted code leaves this function; the original never reaches the view.
      panel = {
        type: "repl",
        code: redactCode(code),
        meta: elapsed === null ? "" : `${Math.round(elapsed)}ms ⋅ ${Math.ceil(code.length / 4)} tokens`,
        state: failed ? "error" : result ? "done" : phase === "present" ? "running" : "stopped",
        text: cut ? text.slice(0, OUTPUT_LIMIT) : text,
        truncated: cut || (result && result.truncated === true),
        rowId: result && result.id !== undefined ? result.id : null,
      };
    } else if (kind === "tool" || kind === "fetch") {
      const cut = text.length > OUTPUT_LIMIT;
      panel = {
        type: "output",
        state: failed ? "error" : result ? "done" : phase === "present" ? "running" : "stopped",
        text: cut ? text.slice(0, OUTPUT_LIMIT) : kind === "fetch" && result && !failed && !text.trim() ? "가져온 내용이 없습니다" : text,
        truncated: cut || (result && result.truncated === true),
        rowId: result && result.id !== undefined ? result.id : null,
      };
    }
    const replTitle = kind === "repl" ? str(args.title).trim() : "";
    const replCode = kind === "repl" ? str(args.code) : "";
    const iconKind = kind === "repl" ? replIconKind(replTitle, replCode) : null;
    return {
      type: "line",
      key: step.id || step.fallbackKey,
      id: step.id,
      name: step.name,
      kind,
      icon: iconKind ? REPL_ICONS[iconKind] : TOOL_ICONS[kind],
      iconKind,
      browser: kind === "repl" && REPL_SUMMARY_GLOBALS.test(replCode),
      phase,
      title: kind === "repl" ? replTitle || REPL_TITLE : kind === "fetch" ? fetchTitle(args, result, phase, failed) : kind === "question" || kind === "confirm" ? specialTitle(kind, args, text, phase, failed) : step.name === SUBAGENT_TOOL ? (agentAction === "resume" ? resumeTitle(args, ctx, phase, failed) : SUBAGENT_NAME) : toolTitle(kind, step.name, fileName, phase, failed, skill),
      skill: result ? skill : "",
      error: failed,
      waiting,
      standalone: kind === "question" || kind === "confirm",
      hasResult: !!result,
      success: !!result && !failed,
      stats,
      expand: kind === "read" ? "none" : kind === "question" ? "open" : kind === "confirm" || kind === "repl" || kind === "fetch" ? "manual" : "default",
      panel,
      images,
      fix: settingsFixOf(result),
    };
  }

  const PRIORITY = { edit: 1, web: 3, read: 4, tool: 5 };

  // parts: [{prio, text}] -> "a, b, c, +N개 더" (3 at most); "도구 활동" when empty.
  function buildSummary(parts, maxParts = 3) {
    if (!parts.length) return "도구 활동";
    const sorted = parts.map((part, index) => ({ ...part, index })).sort((a, b) => a.prio - b.prio || a.index - b.index);
    const shown = sorted.slice(0, maxParts).map((part) => part.text);
    const rest = sorted.length - shown.length;
    return shown.join(", ") + (rest > 0 ? `, +${rest}개 더` : "");
  }

  function summarizeGroup(lines) {
    const ok = lines.filter((line) => line.success);
    const edits = ok.filter((line) => line.kind === "write" || line.kind === "edit");
    const skills = ok.filter((line) => line.kind === "read" && line.skill);
    const reads = ok.filter((line) => line.kind === "read" && !line.skill);
    const tools = ok.filter((line) => line.kind === "tool");
    const repls = ok.filter((line) => line.kind === "repl");
    const fetches = ok.filter((line) => line.kind === "fetch");
    const browsing = repls.find((line) => line.browser);
    const parts = [];
    if (edits.length) {
      const added = edits.reduce((sum, line) => sum + (line.stats ? line.stats.added : 0), 0);
      const removed = edits.reduce((sum, line) => sum + (line.stats ? line.stats.removed || 0 : 0), 0);
      parts.push({ prio: PRIORITY.edit, text: `파일 ${edits.length}개 고침${added || removed ? ` +${added} -${removed}` : ""}` });
    }
    if (skills.length) parts.push({ prio: PRIORITY.read, text: skills.length === 1 ? `${skills[0].skill} 스킬 사용` : `스킬 ${skills.length}개 사용` });
    if (reads.length) parts.push({ prio: PRIORITY.read, text: `파일 ${reads.length}개 읽음` });
    if (tools.length) parts.push({ prio: PRIORITY.tool, text: `도구 ${tools.length}개 사용` });
    if (fetches.length) parts.push({ prio: PRIORITY.web, text: fetches.length === 1 ? fetches[0].title : `웹 페이지 ${fetches.length}개 가져옴`, icon: TOOL_ICONS.fetch });
    // repl: a successful call with a browser global -> "웹 탐색" (priority 3), otherwise "동작 실행" (priority 5)
    if (browsing) parts.push({ prio: PRIORITY.web, text: "웹 탐색", icon: browsing.icon });
    else if (repls.length) parts.push({ prio: PRIORITY.tool, text: "동작 실행", icon: repls[0].icon });
    const top = parts.slice().sort((a, b) => a.prio - b.prio)[0];
    return { title: buildSummary(parts), icon: !top ? TOOL_ICONS.tool : top.icon || (top.prio === PRIORITY.edit ? TOOL_ICONS.edit : top.prio === PRIORITY.read ? TOOL_ICONS.read : TOOL_ICONS.tool) };
  }

  // Consecutive groupable lines (thinking steps do not break a run; images and text do) become one group.
  // Consecutive `spawn` lines become one block of subagents, which is never folded into a group.
  function groupLines(lines) {
    const out = [];
    let run = [];
    let agents = [];
    const flush = () => {
      if (run.length >= 2) {
        const summary = summarizeGroup(run);
        out.push({ type: "group", key: `g:${run[0].key}`, title: summary.title, icon: summary.icon, phase: run.some((line) => line.phase === "present") ? "present" : "past", calls: run, error: run.some((line) => line.error) });
      } else out.push(...run);
      run = [];
    };
    const flushAgents = () => {
      if (!agents.length) return;
      const going = agents.some((line) => subagentIsActive(line.agent.status));
      out.push({ type: "agents", key: `a:${agents[0].key}`, title: `${SUBAGENT_NAME} ${agents.length}개 ${going ? "실행 중" : "실행함"}`, icon: TOOL_ICONS.subagent, phase: going ? "present" : "past", calls: agents, error: false });
      agents = [];
    };
    for (const line of lines) {
      if (line.kind === "subagent") { flush(); agents.push(line); continue; }
      flushAgents();
      if (line.images.length || line.standalone) { flush(); out.push(line); continue; }
      run.push(line);
      if (run.length >= GROUP_MAX) flush();
    }
    flush();
    flushAgents();
    return out;
  }

  // ---- turns ------------------------------------------------------------------------------------

  function rowSteerId(row) { return str(row.steeringId, String(row.id === undefined ? "" : row.id)); }

  function turnUsage(messages) {
    const fields = ["input", "output", "cacheRead", "cacheWrite", "totalTokens"];
    const tokens = Object.fromEntries(fields.map((field) => [field, { sum: 0n, reported: 0 }]));
    let requests = 0;
    let unreported = 0;
    for (const message of messages) {
      if (message.live) continue;
      requests += 1;
      let reported = false;
      if (isObj(message.usage)) {
        for (const field of fields) {
          const value = message.usage[field];
          if (!Number.isSafeInteger(value) || value < 0) continue;
          tokens[field].sum += BigInt(value);
          tokens[field].reported += 1;
          reported = true;
        }
      }
      if (!reported) unreported += 1;
    }
    if (!requests) return null;
    // Keep the provider's total separate from the input and cache counts.
    for (const count of Object.values(tokens)) {
      const c = /** @type {any} */ (count);
      c.sum = c.reported ? c.sum.toString() : null;
    }
    return { requests, unreported, tokens };
  }

  function buildTurn(t, isLast, ctx) {
    const streamingTurn = isLast && ctx.running;
    const suspension = isLast && !streamingTurn && ctx.suspension ? ctx.suspension : null;

    // 1. atoms (message parts in order), then steering bubbles inserted by their `after` position.
    /** @type {any[]} */
    const seq = [];
    for (const message of t.messages) {
      message.parts.forEach((part, idx) => { if (isObj(part)) seq.push({ type: "atom", msg: message, idx, part, ts: message.timestamp }); });
    }
    for (const steer of t.steers) {
      const after = steer.after;
      let at = -1;
      if (after && num(after.timestamp) !== null) {
        const limit = num(after.contentIndex) === null ? Infinity : after.contentIndex;
        seq.forEach((node, i) => { if (node.type === "atom" && (node.ts < after.timestamp || (node.ts === after.timestamp && node.idx <= limit))) at = i; });
      }
      const node = { type: "steering", steer };
      if (at >= 0) {
        let pos = at + 1;
        while (pos < seq.length && seq[pos].type === "steering") pos += 1;
        seq.splice(pos, 0, node);
      } else {
        const stamp = num(steer.timestamp);
        const pos = stamp === null ? -1 : seq.findIndex((n) => n.type === "atom" && n.ts > stamp);
        if (pos >= 0) seq.splice(pos, 0, node); else seq.push(node);
      }
    }

    for (const notice of t.subagentNotices) {
      const pos = seq.findIndex((node) => node.type === "atom" && node.ts > notice.timestamp);
      seq.splice(pos < 0 ? seq.length : pos, 0, { type: "subagent-done", notice });
    }

    // The call a suspension waits on: its tool_call_id, else the last call without a result.
    let suspendedId = "";
    if (suspension) {
      suspendedId = str(suspension.tool_call_id);
      for (let i = seq.length - 1; i >= 0 && !suspendedId; i -= 1) {
        const part = seq[i].type === "atom" ? seq[i].part : null;
        if (part && part.type === "toolCall" && str(part.id) && !ctx.results.has(str(part.id))) suspendedId = str(part.id);
      }
    }
    const lineCtx = { results: ctx.results, streaming: streamingTurn, suspendedId, subagents: ctx.subagents, subagentNotices: ctx.subagentNotices };

    // 2. blocks: a steering bubble splits the activity row.
    /** @type {any[]} */
    const blocks = [];
    /** @type {any} */
    let block = null;
    for (const node of seq) {
      if (node.type === "steering") { block = null; blocks.push({ type: "steering", steer: node.steer }); continue; }
      if (node.type === "subagent-done") { block = null; blocks.push(node); continue; }
      if (!block) { block = { type: "activity", atoms: [] }; blocks.push(block); }
      block.atoms.push(node);
    }

    // 3. items: text -> content; thinking and tool calls -> steps (adjacent steps merge).
    const contentRows = new WeakMap();
    for (const blk of blocks) {
      if (blk.type !== "activity") continue;
      /** @type {any[]} */
      const items = [];
      /** @type {any} */
      let steps = null;
      for (const atom of blk.atoms) {
        const part = atom.part;
        if (part.type === "text") {
          const text = cleanText(part.text);
          if (!text) continue;
          steps = null;
          const item = { type: "content", key: `c:${atom.ts}:${atom.idx}`, text, phase: str(part.phase) || null };
          contentRows.set(item, atom.msg);
          items.push(item);
          continue;
        }
        if (part.type !== "thinking" && part.type !== "toolCall") continue;
        if (part.type === "thinking" && str(part.thinking !== undefined ? part.thinking : part.text).trim() === "") continue; // blank thinking is dropped
        if (part.type === "toolCall" && part.name === "subagent_wait") continue;
        if (!steps) { steps = { type: "steps", key: `s:${atom.ts}:${atom.idx}`, status: "done", live: false, steps: [] }; items.push(steps); }
        if (atom.msg.live) steps.live = true;
        if (part.type === "thinking") {
          steps.steps.push({ kind: "thinking", text: str(part.thinking !== undefined ? part.thinking : part.text) });
        } else if (!HIDDEN_TOOLS.has(str(part.name)) && !(str(part.name) === SUBAGENT_TOOL && subagentAction(parseToolArgs(part.arguments), ctx.results.get(str(part.id))) === "list_models")) {
          steps.steps.push({ kind: "tool", id: str(part.id), name: str(part.name), arguments: part.arguments, fallbackKey: `t:${atom.ts}:${atom.idx}` });
        }
      }
      const lastMsg = blk.atoms.length ? blk.atoms[blk.atoms.length - 1].msg : null;
      items.forEach((it, i) => {
        const item = /** @type {any} */ (it);
        if (item.type !== "steps") return;
        const next = items[i + 1];
        const endsOk = !lastMsg || ["stop", "length", "toolUse", ""].includes(str(lastMsg.stopReason)) || lastMsg.live;
        item.status = item.live ? "streaming" : next && next.type === "content" ? "done" : endsOk ? "done" : "stopped";
        item.lines = groupLines(item.steps.filter((step) => step.kind === "tool").map((step) => makeLine(step, lineCtx)));
        item.thinking = item.steps.filter((step) => step.kind === "thinking").map((step) => step.text);
        delete item.steps; // raw arguments can be large; the lines carry what is shown
      });
      blk.items = items;
    }
    const activity = blocks.filter((blk) => blk.type === "activity" && blk.items.length > 0);

    // 4. the final answer = content after the last steps item of the last activity row.
    let answer = null;
    let answerRowOfText = null;
    const lastActivity = activity[activity.length - 1] || null;
    if (lastActivity && (!streamingTurn || blocks[blocks.length - 1].type !== "subagent-done")) {
      let cut = lastActivity.items.length;
      while (cut > 0 && lastActivity.items[cut - 1].type === "content") cut -= 1;
      const tail = lastActivity.items.slice(cut);
      if (tail.length) {
        answer = { key: tail[0].key, text: tail.map((item) => item.text).join("\n\n"), phase: tail[tail.length - 1].phase };
        const firstRow = contentRows.get(tail[0]);
        if (tail.every((item) => contentRows.get(item) === firstRow)) answerRowOfText = firstRow;
        lastActivity.items = lastActivity.items.slice(0, cut);
      }
    }

    // 5. running tail: consecutive calls at the end are drawn by the running line.
    let tailGroup = null;
    const lastBlock = blocks[blocks.length - 1];
    if (streamingTurn && lastBlock && lastBlock.type === "activity" && lastBlock.items.length) {
      const lastItem = lastBlock.items[lastBlock.items.length - 1];
      const lastLine = lastItem.type === "steps" && lastItem.lines.length ? lastItem.lines[lastItem.lines.length - 1] : null;
      // The block of subagents stays where it is: its lines say what each of them is doing.
      if (lastLine && lastLine.type === "agents") tailGroup = null;
      else if (lastLine && lastLine.type === "group") tailGroup = lastItem.lines.pop();
      // A single trailing call is hidden from the rows as well; a call with images keeps its own line.
      else if (lastLine && !lastLine.images.length) {
        lastItem.lines.pop();
        tailGroup = { type: "group", key: `g:${lastLine.key}`, title: lastLine.title, icon: lastLine.icon, phase: lastLine.phase, calls: [lastLine], error: lastLine.error };
      }
    }

    const body = [];
    for (const blk of blocks) {
      if (blk.type === "steering") { body.push({ type: "steering", key: `m:${blk.steer.key}`, id: blk.steer.id, text: blk.steer.text, state: blk.steer.state, ...(blk.steer.attachments ? { attachments: blk.steer.attachments } : {}) }); continue; }
      if (blk.type === "subagent-done") { body.push({ type: blk.type, key: `a:${blk.notice.id}`, ...blk.notice }); continue; }
      for (const item of blk.items) body.push(item);
    }

    const allLines = [];
    for (const entry of body) {
      if (entry.type !== "steps") continue;
      for (const line of entry.lines) { if (line.type === "group" || line.type === "agents") allLines.push(...line.calls); else allLines.push(line); }
    }
    if (tailGroup) allLines.push(...tailGroup.calls);
    // A refused or failed subagent is told by its own line: it does not keep the fold open as an error does.
    const hasErrorResult = allLines.some((line) => line.error && line.kind !== "subagent");
    const agentGoing = allLines.some((line) => line.kind === "subagent" && subagentIsActive(line.agent.status));
    const hasSteps = activity.some((blk) => blk.items.some((item) => item.type === "steps")) || tailGroup !== null;

    // 6. error item: only the last answer row of the conversation, never while streaming
    // 4. Coalesce adjacent read/write/shell events in the active turn.
    let error = null;
    const lastMessage = t.messages[t.messages.length - 1];
    if (isLast && lastMessage && !lastMessage.live && (lastMessage.stopReason === "error" || lastMessage.stopReason === "aborted") && !streamingTurn) {
      let message = str(lastMessage.errorMessage).trim();
      for (const [, result] of ctx.results) {
        if (result && result.isError && /database or disk is full/i.test(resultText(result)) && t.messages.some((m) => arr(m.parts).some((p) => p && p.type === "toolCall" && p.id === result.toolCallId))) { message = resultText(result).trim(); break; }
      }
      if (message) error = { kind: lastMessage.stopReason === "aborted" ? "aborted" : "error", message };
    }

    // The row a branch is taken from: the last assistant row of the turn that was written (not the one still streaming).
    const answered = [...t.messages].reverse().find((message) => !message.live && typeof message.id === "number");
    const answerRow = answered ? answered.id : null;
    // The private "도움 됨 / 개선 필요" mark belongs only to an answer that ended by itself: text, no tool call, no failure.
    const markable = !!answered && answered.stopReason === "stop"
      && arr(answered.parts).some((p) => p && p.type === "text" && str(p.text).trim() !== "")
      && !arr(answered.parts).some((p) => p && p.type === "toolCall");

    // Current records have an end row. Older records can end with the final assistant response alone.
    const finished = t.ended || !!t.budgetNotice || (!t.hasStart && ["stop", "length"].includes(lastMessage?.stopReason));
    const usage = t.user && finished && !streamingTurn && !suspension ? turnUsage(t.messages) : null;

    const finalStarted = t.finalTs !== null;
    const startTs = t.startTs !== null ? t.startTs : t.user ? t.user.timestamp : null;
    // While waiting for the user the clock stops at the moment the wait began.
    const waitStart = suspension ? (num(suspension.created_at_ms) !== null ? suspension.created_at_ms : t.lastTs) : null;
    const endTs = suspension ? waitStart : finalStarted ? t.finalTs : streamingTurn ? null : t.endTs !== null ? t.endTs : t.lastTs;
    const duration = startTs !== null && endTs !== null ? Math.max(0, endTs - startTs) : null;
    const exists = hasSteps || streamingTurn || !!suspension;
    const fold = {
      exists,
      running: streamingTurn,
      waiting: !!suspension,
      finalStarted,
      hasErrorResult,
      startTs,
      endTs,
      headerVisible: exists && (streamingTurn || !!suspension || duration === null || duration >= MIN_HEADER_MS),
      defaultOpen: !!suspension || (streamingTurn && (!finalStarted || hasErrorResult || agentGoing)),
    };

    return {
      key: t.turnId || (t.user ? `u:${t.user.id}` : t.routineResult ? `r:${t.routineResult.id}` : t.subagentNotices.length ? `a:${t.subagentNotices[0].id}` : t.synthetic ? "pending" : `t:${t.messages.length ? t.messages[0].timestamp : "x"}`),
      turnId: t.turnId,
      isLast,
      running: streamingTurn,
      user: t.user,
      ...(t.routineResult ? { routineResult: t.routineResult } : {}),
      divider: null,
      ...(t.restarts ? { restarts: t.restarts } : {}),
      ...(t.budgetNotice ? { budgetNotice: t.budgetNotice } : {}),
      fold,
      body,
      answer,
      ...(usage ? { usage } : {}),
      ...(answer && !streamingTurn && answerRow !== null ? { answerRowId: answerRow } : {}),
      ...(answerRowOfText && !streamingTurn && !answerRowOfText.live &&
        ["stop", "length"].includes(answerRowOfText.stopReason) &&
        !answerRowOfText.parts.some((part) => part?.type === "toolCall")
        ? { answerSource: { id: answerRowOfText.id, timestamp: answerRowOfText.timestamp } } : {}),
      // The row id is a position in the record and is reused after an edit: the answer is named with its timestamp too.
      ...(answer && !streamingTurn && answerRow !== null && markable && typeof answered.timestamp === "number" ? { feedbackRowId: answerRow, feedbackAt: answered.timestamp } : {}),
      // "기억하기" names one stored answer row: the shown answer must be the text of that single row (an answer made of
      // several rows has no one row to name).
      ...(answer && !streamingTurn && answerRow !== null && markable && typeof answered.timestamp === "number" && sameText(answer.text, arr(answered.parts).filter((p) => p && p.type === "text").map((p) => cleanText(p.text)).filter(Boolean).join("\n\n")) ? { rememberRowId: answerRow, rememberAt: answered.timestamp } : {}),
      files: streamingTurn ? [] : turnFiles(t.messages, ctx.results, t.observedFiles),
      ...(!streamingTurn && arr(t.observedFiles).length >= TURN_ARTIFACT_LIMIT ? { artifactLimitReached: true } : {}),
      error,
      tailGroup,
      // internal: for the running line and the interruption/error rules
      // The retry is offered only after a stop (aborted) or a failure (error) of the last answer, or when the turn
      // has a message and no answer at all (the run never started): never for a finished answer.
      _canRetry: isLast && !streamingTurn && (t.messages.length === 0 ? !!t.user : !!lastMessage && !lastMessage.live && (lastMessage.stopReason === "error" || lastMessage.stopReason === "aborted")),
      _lastBlock: lastBlock || null,
      _endsWithText: answer !== null && lastBlock === lastActivity,
      _startTs: startTs,
      _lastTs: t.lastTs,
    };
  }

  const TURN_ARTIFACT_LIMIT = 200; // MAX_ENTRIES in src/session_artifacts.rs

  // Keep tool report order, then add observed changes. A REPL report alone specifies no type of change.
  function turnFiles(messages, results, observedFiles) {
    const files = new Map();
    for (const message of messages) {
      for (const part of arr(message.parts)) {
        if (!isObj(part) || part.type !== "toolCall") continue;
        const name = str(part.name);
        if (name !== "write_file" && name !== "edit_file" && name !== "repl") continue;
        const result = results.get(str(part.id));
        if (!result || result.isError || !isObj(result.details)) continue;
        for (const path of arr(result.details.filesChanged)) {
          if (typeof path !== "string" || path === "") continue;
          const known = files.get(path);
          if (!known || name === "write_file" || (known.changeUnknown && name === "edit_file")) {
            files.set(path, { path, created: name === "write_file", ...(name === "repl" ? { changeUnknown: true } : {}) });
          }
        }
      }
    }
    for (const file of arr(observedFiles)) {
      if (!isObj(file) || typeof file.created !== "boolean" || !/^artifacts\/[^/\\:\u0000-\u001f\u007f]+$/.test(str(file.path))) continue;
      const known = files.get(file.path);
      if (!known || known.changeUnknown) files.set(file.path, { path: file.path, created: file.created, observed: true });
    }
    return Array.from(files.values());
  }

  const SOURCE_ID = /^[A-Za-z0-9_-]{1,128}$/;
  const SOURCE_URL = /^https?:\/\/[^\s\u0000-\u001f\u007f]+$/i;

  // The sources of every tool result of the conversation (details.sources: [{id, url, title}]): only http and https
  // addresses, ids of letters, digits, _ and -, the first one wins for an id.
  function collectSources(results) {
    const out = [];
    const seen = new Set();
    for (const result of results.values()) {
      const list = result && isObj(result.details) ? result.details.sources : null;
      for (const item of arr(list)) {
        if (!isObj(item)) continue;
        const id = str(item.id);
        const url = str(item.url).trim();
        if (!SOURCE_ID.test(id) || seen.has(id) || !SOURCE_URL.test(url)) continue;
        seen.add(id);
        out.push({ id, url, title: str(item.title).trim() });
      }
    }
    return out;
  }

  const TODO_STATUS = ["pending", "in_progress", "completed", "cancelled"];

  function todoPill(session) {
    if (!session) return null;
    const status = str(session.status);
    const todos = arr(session.todos).filter((item) => isObj(item)).map((item) => ({ id: str(item.id), content: str(item.content), status: TODO_STATUS.includes(item.status) ? item.status : "pending" }));
    if (!(status === "running" || status === "suspended") || todos.length === 0) return null;
    return { done: todos.filter((item) => item.status === "completed").length, total: todos.length, items: todos };
  }

  // rows: records with `id` (see the contract 2.2). session: the `ai.session` state (8.2). now: ms.
  /** @param {any} [options] */
  function buildSessionModel({ rows = [], session = null, now = Date.now() } = {}) {
    const s = /** @type {any} */ (session);
    const sess = isObj(s) ? s : null;
    const status = sess ? str(sess.status) : "idle";
    const running = status === "running";
    const turns = [];
    const results = new Map();
    for (const row of arr(rows)) if (isObj(row) && row.role === "toolResult") results.set(str(row.toolCallId), row);

    /** @type {any} */
    let cur = null;
    const newTurn = (extra = {}) => {
      cur = { turnId: null, user: null, startTs: null, finalTs: null, endTs: null, ended: false, hasStart: false, messages: [], steers: [], subagentNotices: [], lastTs: null, synthetic: false, ...extra };
      turns.push(cur);
      return cur;
    };
    const subagentNotices = new Map();
    const addSteer = (t, entry) => { t.steers.push({ ...entry, key: entry.id || `${entry.timestamp}` }); };

    let pendingMeta = []; // attachments of a user-message-metadata row wait for the user row that follows it
    const marks = []; // session-branch rows: the line is drawn before the turn that starts at `at`, or after the last one
    for (const row of arr(rows)) {
      if (!isObj(row)) continue;
      const ts = num(row.timestamp);
      if (row.role === "user-message-metadata") { pendingMeta = normalizeAttachments(row.attachments); continue; }
      // A branch row is no turn and no error, and it does not move the clock of the turn before it.
      if (row.role === "session-branch") {
        const parent = isObj(row.parentSession) ? row.parentSession : {};
        marks.push({ at: turns.length, id: row.id, parentId: str(parent.id), title: str(parent.title) });
        continue;
      }
      switch (row.role) {
        case "turn-lifecycle": {
          const event = str(row.event);
          if (event === "start") {
            if (cur && !cur.hasStart && cur.messages.length === 0 && !cur.ended) { cur.hasStart = true; cur.turnId = str(row.turnId) || cur.turnId; cur.startTs = ts; }
            else newTurn({ hasStart: true, turnId: str(row.turnId) || null, startTs: ts, lastTs: ts });
          } else if (cur) {
            if (event === "final-started") cur.finalTs = ts;
            else if (event === "resumed") cur.finalTs = null;
            else if (event === "end") { cur.endTs = ts; cur.ended = true; }
            // The run was cut by a restart of the app and went on in this turn (docs/CEF_R9_SESSIONS.md 5).
            else if (event === "restarted") cur.restarts = (cur.restarts || 0) + 1;
          }
          break;
        }
        case "user": {
          const meta = isObj(row.metadata) ? row.metadata : {};
          const content = arr(row.content);
          const text = textOf(row.content);
          // A steered message that leads its run (what waited through a stop is sent together, the steered messages
          // first) is the first message of that turn: it is drawn as a message, in the order it was sent.
          const leadsRun = !!cur && cur.hasStart && !cur.user && cur.messages.length === 0 && !cur.ended && cur.steers.length === 0;
          if (meta.steer === true && !leadsRun) {
            if (!cur) newTurn({ lastTs: ts });
            const id = str(meta.steeringMessageId);
            const same = cur.steers.find((s) => (id && s.id === id) || (!s.consumed && s.text === text));
            const pendingSteer = pendingMeta;
            pendingMeta = []; // never null: the next user row reads its length
            if (same) { same.consumed = true; if (pendingSteer.length && !same.attachments) same.attachments = pendingSteer; }
            else { addSteer(cur, { id, timestamp: ts, text, after: null, state: "consumed", consumed: true, ...(pendingSteer.length ? { attachments: pendingSteer } : {}) }); }
            break;
          }
          const user = { id: row.id, timestamp: ts, text, images: content.filter((part) => part && part.type === "image" && typeof part.path === "string").map((part) => ({ path: part.path, mimeType: str(part.mimeType) })) };
          if (pendingMeta.length) user.attachments = pendingMeta;
          if (meta.steer === true) user.steered = true; // a steering message that leads its run: no source for "기억하기"
          pendingMeta = [];
          if (cur && cur.hasStart && !cur.user && cur.messages.length === 0 && !cur.ended) cur.user = user;
          else newTurn({ user, lastTs: ts });
          if (cur.startTs === null) cur.startTs = ts;
          break;
        }
        // The result of a run of a routine came to this conversation, its home (docs/CEF_R10_ROUTINES.md 6.2): the
        // row { role: "system-message", kind: "routine_notification", routine_notification: { routine_id, name,
        // run_conversation_id } } starts a turn the way a message of the user does. Its text is not given to the
        // page: the turn is drawn with one line that names the routine.
        case "system-message": {
          if (row.kind === "turn_token_budget" && str(row.content).trim()) {
            if (!cur || cur.ended) newTurn({ lastTs: ts });
            cur.budgetNotice = row.content;
            break;
          }
          if (row.kind === "subagent_done" && isObj(row.subagent_done)) {
            const { task_id, description, status } = row.subagent_done;
            if (!str(task_id) || !SUBAGENT_STATUS.includes(status)) break;
            const notice = { id: row.id, timestamp: ts, taskId: task_id, description: str(description).trim() || SUBAGENT_NAME, status };
            if (!cur || cur.ended) newTurn({ lastTs: ts });
            if (cur.startTs === null) cur.startTs = ts;
            cur.subagentNotices.push(notice);
            subagentNotices.set(task_id, notice);
            break;
          }
          const from = isObj(row.routine_notification) ? row.routine_notification : null;
          if (str(row.kind) !== "routine_notification" || !from) break;
          const routineResult = { id: row.id, timestamp: ts, routineId: str(from.routine_id), name: str(from.name), runConversationId: str(from.run_conversation_id) };
          if (cur && cur.hasStart && !cur.user && !cur.routineResult && cur.messages.length === 0 && !cur.ended) cur.routineResult = routineResult;
          else newTurn({ routineResult, lastTs: ts });
          if (cur.startTs === null) cur.startTs = ts;
          break;
        }
        case "steering": {
          if (!cur) newTurn({ lastTs: ts });
          const id = rowSteerId(row);
          const steerFiles = normalizeAttachments(row.attachments);
          addSteer(cur, { id, timestamp: ts, text: textOf(row.content), after: isObj(row.after) ? row.after : null, state: "consumed", consumed: false, ...(steerFiles.length ? { attachments: steerFiles } : {}) });
          break;
        }
        case "assistant": {
          if (!cur || cur.ended) newTurn({ lastTs: ts });
          if (cur.startTs === null) cur.startTs = ts;
          cur.messages.push({ id: row.id, timestamp: ts, stopReason: str(row.stopReason), errorMessage: str(row.errorMessage), parts: arr(row.content), usage: row.usage, live: false });
          break;
        }
        case "turn-artifacts": {
          const answer = cur?.messages.at(-1);
          if (answer && !cur.ended && answer.id === row.answerRowId && answer.timestamp === row.answerAt) cur.observedFiles = arr(row.files);
          // This metadata does not change the time shown with the answer.
          continue;
        }
        default: break;
      }
      if (cur && ts !== null) cur.lastTs = ts;
    }

    // Pending steering messages from the state (the row appears once the core consumes them).
    if (sess) {
      for (const item of arr(sess.steering)) {
        if (!isObj(item)) continue;
        const id = str(item.id);
        if (turns.some((t) => t.steers.some((s) => id && s.id === id))) continue;
        if (!cur) newTurn({ lastTs: null });
        const pendingFiles = normalizeAttachments(item.attachments);
        addSteer(cur, { id, timestamp: num(item.timestamp), text: str(item.text), after: isObj(item.after) ? item.after : null, state: str(item.state) || "pending", consumed: false, ...(pendingFiles.length ? { attachments: pendingFiles } : {}) });
      }
    }

    // The streaming message joins the last open turn; a new run before its user row arrives gets a placeholder turn.
    const live = sess && isObj(sess.live) ? sess.live : null;
    const liveStamp = live ? num(live.timestamp) : null;
    const liveWritten = liveStamp !== null && turns.some((t) => t.messages.some((m) => m.timestamp === liveStamp));
    if (running && (live || !cur || cur.ended) ) {
      if (!cur || cur.ended) newTurn({ synthetic: true });
      if (live && !liveWritten) cur.messages.push({ id: null, timestamp: liveStamp === null ? now : liveStamp, stopReason: "", errorMessage: "", parts: arr(live.parts), live: true });
    }

    const suspension = activeSuspension(sess);
    const subagents = normalizeSubagents(sess);
    const view = turns.map((t, index) => buildTurn(t, index === turns.length - 1, { running, results, suspension, subagents, subagentNotices }));
    const tailBranches = [];
    for (const mark of marks) {
      const entry = { id: mark.id, parentId: mark.parentId, title: mark.title };
      const turn = /** @type {any} */ (view[mark.at]);
      if (turn) (turn.branches || (turn.branches = [])).push(entry);
      else tailBranches.push(entry);
    }
    view.forEach((turn, index) => {
      const startTs = turn._startTs;
      const prev = view[index - 1];
      const prevEnd = prev ? prev._lastTs : null;
      if (startTs !== null && (index === 0 || (prevEnd !== null && startTs - prevEnd > GAP_MS))) (/** @type {any} */ (turn)).divider = { ts: startTs };
    });

    // Running line (bottom): streaming, and the last item is not text.
    const last = view[view.length - 1] || null;
    const retry = sess && isObj(sess.retry) ? { attempt: num(sess.retry.attempt) || 0, max: num(sess.retry.max_attempts) || 0 } : null;
    let indicator = null;
    if (running && last && !retry) {
      if (!last._endsWithText) indicator = describeIndicator(last._lastBlock, last.tailGroup);
    }
    const lastCanRetry = !!(last && last._canRetry);
    for (const turn of view) {
      const t = /** @type {any} */ (turn);
      delete t._canRetry; delete t._lastBlock; delete t._endsWithText; delete t._startTs; delete t._lastTs;
    }

    const lastTurn = view[view.length - 1] || null;
    const errorShown = !!(lastTurn && lastTurn.error && !(status === "interrupted" && lastTurn.error.kind === "aborted"));
    const canRetry = (status === "errored" || status === "interrupted") && lastCanRetry && !running;
    if (lastTurn && lastTurn.error) {
      if (status === "interrupted" && lastTurn.error.kind === "aborted") lastTurn.error = null; // the interruption line replaces it
      else (/** @type {any} */ (lastTurn.error)).retry = canRetry && !running;
    }
    const sessAny = /** @type {any} */ (sess);
    const sessionError = sessAny && status === "errored" && !errorShown && str(sessAny.error) ? { message: str(sessAny.error), retry: canRetry } : null;

    const queued = sessAny ? arr(sessAny.queued).filter(isObj).map((item) => { const files = normalizeAttachments(item.attachments); return { timestamp: num(item.timestamp), text: str(item.text), ...(files.length ? { attachments: files } : {}) }; }) : [];
    return {
      turns: view,
      sources: collectSources(results),
      indicator,
      retry,
      interrupted: status === "interrupted" && !running,
      interruptedRetry: status === "interrupted" && canRetry,
      sessionError,
      todo: todoPill(sess),
      queued,
      ...(tailBranches.length ? { tailBranches } : {}),
      running,
      status,
      suspension: suspension ? { id: str(suspension.id), kind: str(suspension.kind) } : null,
      empty: view.length === 0 && !indicator,
    };
  }

  // What the running line shows: the tool that has no result yet, else the latest thinking title.
  function describeIndicator(block, tailGroup) {
    const items = block && block.type === "activity" ? block.items : [];
    const lastSteps = items.length && items[items.length - 1].type === "steps" ? items[items.length - 1] : null;
    if (lastSteps) {
      const lines = [];
      for (const line of lastSteps.lines) { if (line.type === "group" || line.type === "agents") lines.push(...line.calls); else lines.push(line); }
      if (tailGroup) lines.push(...tailGroup.calls);
      const pending = lines.filter((line) => !line.hasResult);
      if (pending.length) {
        const line = pending[pending.length - 1];
        // The lines of the subagents are in the block above: the running line only says that they are waited for.
        if (line.kind === "subagent") return { kind: "tool", title: `${SUBAGENT_NAME} 기다리는 중`, icon: line.icon, tail: tailGroup };
        return { kind: "tool", title: line.title, icon: line.icon, tail: tailGroup };
      }
      const thinking = lastSteps.thinking;
      if (thinking.length) return { kind: "thinking", title: lastBoldPhrase(thinking[thinking.length - 1]) || "생각 중", icon: "…", tail: tailGroup };
    }
    return { kind: "thinking", title: "생각 중", icon: "…", tail: tailGroup };
  }

  // Header text of the process fold: "12초째 작업 중" / "3분 5초 동안 작업함".
  function foldHeader(fold, now) {
    const end = fold.endTs !== null && fold.endTs !== undefined ? fold.endTs : now;
    const ms = fold.startTs === null || fold.startTs === undefined ? null : Math.max(0, end - fold.startTs);
    if (fold.running) return ms === null ? "작업 중" : `${formatDuration(ms)}째 작업 중`;
    return ms === null ? "잠시 동안 작업함" : `${formatDuration(ms)} 동안 작업함`;
  }

  // Keeps one running-line value on screen for at least `minMs`. prev: {key, since} | null.
  // Returns {value, since, waitMs}; waitMs > 0 means "ask again after that long".
  function holdIndicator(prev, next, now, minMs = 1000) {
    if (!next) return { value: null, key: "", since: now, waitMs: 0 };
    const key = `${next.kind}|${next.title}|${next.icon}`;
    if (!prev || !prev.value) return { value: next, key, since: now, waitMs: 0 };
    if (prev.key === key) return { value: next, key, since: prev.since, waitMs: 0 };
    const age = now - prev.since;
    if (age >= minMs) return { value: next, key, since: now, waitMs: 0 };
    return { value: prev.value, key: prev.key, since: prev.since, waitMs: minMs - age };
  }

  // How many turns come after the turn of the user row `userId`: the turn-lifecycle `start` rows after the row. A message
  // written by an edit stands before the start row of its own turn (the first row after it is that start row): that
  // start does not count. Rows are the whole record from the start.
  function countLaterTurns(rows, userId) {
    const after = arr(rows).filter((row) => isObj(row) && typeof row.id === "number" && row.id > userId).sort((a, b) => a.id - b.id);
    const starts = after.filter((row) => row.role === "turn-lifecycle" && str(row.event) === "start").length;
    const own = after.length > 0 && after[0].role === "turn-lifecycle" && str(after[0].event) === "start";
    return Math.max(0, starts - (own ? 1 : 0));
  }

  // ---- incremental row store --------------------------------------------------------------------

  const rowOffset = (row) => (typeof row.id === "number" ? row.id : typeof row.row_id === "number" ? row.row_id : null);

  // send(command) -> Promise<reply>; schedule(fn, ms); onChange() after rows were added.
  function createRowStore({ send, schedule, onChange, limit = 500, retryMs = 2000 }) {
    /** @type {any} */
    const st = { conversationId: null, revision: 0, rows: [], lastId: null, target: null, inflight: false, generation: 0, blockedUntilTarget: null, backoff: false, version: 0, feedback: {}, feedbackRevision: null, feedbackTicket: 0 };

    function readMarks(source, into) {
      if (!isObj(source)) return;
      for (const key of Object.keys(source)) { const word = source[key]; if (word === "helpful" || word === "improve") into[key] = word; }
    }

    // Another screen changed a mark (the core's feedback_revision moved): the marks are read again from the core, which is
    // the one that knows them, and replace what is held. The rows are kept. A failed read is tried again at the next state.
    async function refreshFeedback() {
      const generation = st.generation;
      const conversationId = st.conversationId;
      const ticket = ++st.feedbackTicket;
      const next = {};
      let after = null;
      for (;;) {
        let reply = null;
        try { reply = await send({ type: "ai_session_rows", conversation_id: conversationId, after, limit }); } catch { reply = null; }
        if (generation !== st.generation || ticket !== st.feedbackTicket) return;
        if (!reply || !reply.ok) { st.feedbackRevision = -1; return; }
        readMarks(reply.feedback, next);
        const ids = arr(reply.rows).filter(isObj).map(rowOffset).filter((id) => id !== null);
        if (reply.more !== true || !ids.length) break;
        after = ids[ids.length - 1];
      }
      st.feedback = next;
      st.version += 1;
      onChange();
    }

    function reset(conversationId) {
      st.conversationId = conversationId;
      st.rows = [];
      st.feedback = {}; // the private marks of the answers read so far: row id -> "helpful" | "improve"
      st.feedbackRevision = null; // the first state after a reset is the one the rows are read at
      st.feedbackTicket += 1;
      st.lastId = null;
      st.target = null;
      st.generation += 1;
      st.inflight = false;
      st.backoff = false;
      st.version += 1;
    }

    async function pull() {
      const generation = st.generation;
      const conversationId = st.conversationId;
      st.inflight = true;
      let more = true;
      try {
        const stalled = () => {
          st.backoff = true;
          schedule(() => { if (generation === st.generation) { st.backoff = false; onChange(); } }, retryMs);
        };
        const behind = () => st.target !== null && (st.lastId === null || st.lastId < st.target);
        while (more) {
          const reply = await send({ type: "ai_session_rows", conversation_id: conversationId, after: st.lastId, limit });
          if (generation !== st.generation) return;
          if (!reply || !reply.ok) { stalled(); break; }
          let advanced = false;
          readMarks(reply.feedback, st.feedback);
          for (const row of arr(reply.rows).filter(isObj)) {
            const id = rowOffset(row);
            if (id !== null && st.lastId !== null && id <= st.lastId) continue;
            st.rows.push(row);
            if (id !== null) st.lastId = id;
            advanced = true;
          }
          if (advanced) { st.version += 1; onChange(); }
          if (!advanced) { if (behind()) stalled(); break; }
          more = reply.more === true || behind();
        }
      } finally {
        if (generation === st.generation) st.inflight = false;
      }
    }

    return {
      // Call on every state push: conversationId (string|null), session.last_row_id (number|null) and
      // session.transcript_revision. A new revision means the record was rewritten (an edited message): every row held is
      // stale (ids after the cut are reused by new rows), so they are read again from the start, never merged.
      // feedbackRevision (session.feedback_revision): a change of it means a mark was changed, here or in another view.
      sync(conversationId, lastRowId, revision, feedbackRevision) {
        const rev = num(revision) || 0;
        if (conversationId !== st.conversationId || (conversationId && rev !== st.revision)) reset(conversationId);
        st.revision = rev;
        if (!conversationId) return;
        const fr = num(feedbackRevision);
        if (fr !== null) {
          const moved = st.feedbackRevision !== null && st.feedbackRevision !== fr;
          st.feedbackRevision = fr;
          if (moved) refreshFeedback();
        }
        const target = num(lastRowId);
        if (target === null) return;
        if (st.lastId !== null && target < st.lastId) { reset(conversationId); }
        st.target = target;
        if (st.inflight || st.backoff) return;
        if (st.lastId === null || st.lastId < target) pull();
      },
      rows: () => st.rows,
      // The mark of an answer by its row id ("helpful" | "improve" | null); setFeedback keeps what the core confirmed.
      feedback: (rowId) => st.feedback[rowId] || null,
      setFeedback(rowId, word) { if (word === "helpful" || word === "improve") st.feedback[rowId] = word; else delete st.feedback[rowId]; },
      lastId: () => st.lastId,
      revision: () => st.revision,
      version: () => st.version,
      // true while the state is ahead of the rows (the view keeps the previous live message meanwhile)
      behind: () => st.target !== null && (st.lastId === null || st.lastId < st.target),
      busy: () => st.inflight,
    };
  }

  // Only user bubbles and finished answers drawn from one saved row have a position in the transcript.
  function transcriptSource(turn, role) {
    const source = role === "user" ? turn.user : role === "assistant" ? turn.answerSource : null;
    if (!source || !Number.isSafeInteger(source.id) || source.id < 0 ||
        !Number.isSafeInteger(source.timestamp) || source.timestamp < 0) return null;
    return { rowId: source.id, at: source.timestamp, role };
  }

  const api = {
    formatDuration, parseToolArgs, lastBoldPhrase, buildSessionModel, buildSummary, summarizeGroup, groupLines, foldHeader, holdIndicator,
    todoPill, normalizeAttachments, createRowStore, countLaterTurns, redactCode, replIconKind, REPL_ICONS, activeSuspension, answerFor, toolTitle, baseName, cleanText, OUTPUT_LIMIT, HIDDEN_TOOLS, normalizeSubagents, subagentIsActive, SUBAGENT_TOOL, transcriptSource,
  };
  r.NaruSessionModel = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
