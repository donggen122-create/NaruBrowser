import { arr, str } from "./shared.js";

// ---- routines (shape: docs/CEF_C9_ROUTINES.md) -------------------------------------------

// Interval and history: docs/CEF_R10_ROUTINES.md 3 (any whole minute up to a day; fifty runs kept).
const ROUTINE = { name: 80, prompt: 4000, intervalMin: 1, intervalMax: 1440, items: 50, history: 50, rule: 500, monthEnd: -1 };
const ROUTINE_STATUS = {
  completed: "완료", failed: "실패", running: "진행 중", cancelled: "취소됨", limit_reached: "한도 도달",
  interrupted: "중단됨", skipped: "건너뜀", missed: "놓친 실행", unknown: "알 수 없음",
  // A run that asked for an approval, a confirmation or an answer and waits for the user (docs/CEF_R10_ROUTINES.md 5).
  waiting: "확인 필요",
};
const ROUTINE_MODES = ["read-only", "guard", "full-access"];
const DELETE_HOME_QUESTION = "이 대화와 모든 메시지를 삭제할까요? 이 대화의 루틴도 함께 지워집니다.";
const WEEKDAY_NAMES = ["월", "화", "수", "목", "금", "토", "일"]; // 1 = Monday ... 7 = Sunday
const TIME_RE = /^(\d{1,2}):(\d{2})$/;

const finiteMs = (value) => (typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null);
const validTime = (value) => {
  const m = typeof value === "string" ? TIME_RE.exec(value.trim()) : null;
  return m && Number(m[1]) <= 23 && Number(m[2]) <= 59 ? `${m[1].padStart(2, "0")}:${m[2]}` : null;
};
const validWeekday = (value) => (Number.isInteger(value) && value >= 1 && value <= 7 ? value : null);

// Returns null for a shape the page does not know.
function normalizeSchedule(raw) {
  const s = raw && typeof raw === "object" ? raw : {};
  if (s.kind === "once") {
    // The host echoes what it was given: a local "YYYY-MM-DDTHH:MM" string or UTC ms (`at`).
    let at = finiteMs(s.at_ms !== undefined ? s.at_ms : typeof s.at === "number" ? s.at : undefined);
    const local = typeof s.at === "string" ? /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(s.at) : null;
    if (at === null && local) {
      const [y, mo, d, hh, mi] = local.slice(1).map(Number);
      at = new Date(y, mo - 1, d, hh, mi).getTime();
    }
    return at === null || !Number.isFinite(at) ? null : { kind: "once", at_ms: at };
  }
  if (s.kind === "interval") {
    return Number.isInteger(s.minutes) && s.minutes > 0 ? { kind: "interval", minutes: s.minutes } : null;
  }
  if (s.kind === "daily") {
    const time = validTime(s.time);
    if (!time) return null;
    const days = Array.isArray(s.weekdays) ? [...new Set(s.weekdays.map(validWeekday).filter((d) => d !== null))].sort((a, b) => a - b) : [];
    return { kind: "daily", time, weekdays: days.length === 0 || days.length === 7 ? null : days };
  }
  if (s.kind === "weekly") {
    const time = validTime(s.time);
    const weekday = validWeekday(s.weekday);
    return time && weekday ? { kind: "weekly", weekday, time } : null;
  }
  // A day of every month, and a rule in iCalendar text (docs/CEF_R10_ROUTINES.md 4).
  if (s.kind === "monthly") {
    const time = validTime(s.time);
    const { day } = s;
    const validDay = day === ROUTINE.monthEnd || (Number.isInteger(day) && day >= 1 && day <= 31);
    return time && validDay ? { kind: "monthly", day, time } : null;
  }
  if (s.kind === "custom") {
    const rule = typeof s.rule === "string" ? s.rule.trim() : "";
    return rule ? { kind: "custom", rule } : null;
  }
  return null;
}

// The parts of a rule without its start line and its "RRULE:" name, for one line of text.
function ruleParts(rule) {
  const lines = String(rule || "").split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  const line = lines.find((item) => /^RRULE:/i.test(item)) || lines[lines.length - 1] || "";
  return line.replace(/^RRULE:/i, "");
}

function normalizeRun(raw) {
  const r = raw && typeof raw === "object" ? raw : {};
  return {
    status: Object.hasOwn(ROUTINE_STATUS, r.status) ? r.status : "unknown",
    at_ms: finiteMs(r.at_ms !== undefined ? r.at_ms : r.finished_at_ms !== undefined ? r.finished_at_ms : r.started_at_ms),
    conversation_id: str(r.conversation_id),
    error: str(r.error !== undefined ? r.error : r.reason),
  };
}

function normalizeRoutines(raw) {
  const r = raw && typeof raw === "object" && !Array.isArray(raw) ? raw : {};
  const lf = r.last_finished && typeof r.last_finished === "object" ? r.last_finished : null;
  return {
    items: arr(r.items).filter((i) => i && typeof i === "object" && typeof i.id === "string" && i.id !== "").slice(0, ROUTINE.items).map((i) => {
      const conv = i.conversation && typeof i.conversation === "object" && typeof i.conversation.conversation_id === "string" && i.conversation.conversation_id
        ? i.conversation.conversation_id : "";
      const history = arr(i.history).filter((e) => e && typeof e === "object").slice(0, ROUTINE.history).map(normalizeRun);
      return {
        id: i.id, name: str(i.name), prompt: str(i.prompt), schedule: normalizeSchedule(i.schedule),
        ...(i.schedule?.kind === "once" && typeof i.schedule.at === "string" ? { local_at: i.schedule.at } : {}),
        conversation_id: conv, tool_mode: i.tool_mode === "read" ? "read" : "off",
        // What its runs may do: read-only (nobody is asked), or guard / full access (a run that has to ask waits).
        permission_mode: ROUTINE_MODES.includes(i.permission_mode) ? i.permission_mode : "read-only",
        provider: str(i.provider), model: str(i.model), paused: i.paused === true,
        // A routine that runs once and has run (docs/CEF_R10_ROUTINES.md 3): it stays in the list and rests.
        completed: i.completed === true,
        // Its own notice when a run ends (docs/CEF_R11_TASKS.md 2): on unless it was turned off.
        notifications: i.notifications !== false,
        // The schedule as iCalendar text, whatever its kind.
        rule: str(i.rule),
        // The conversation the results of its runs go to (docs/CEF_R10_ROUTINES.md 6.1); empty without one.
        home_conversation_id: str(i.home_conversation_id),
        // Made on the routines page, or by an agent in a conversation with `routine_update` (6.3).
        origin: i.origin === "conversation" ? "conversation" : "page",
        // The project the user filed the routine under, and what it is now (the core says "active", "archived" or
        // "missing"); empty and null for a routine without one. It groups the runs in the task list and nothing else.
        project_id: str(i.project_id),
        project: i.project && typeof i.project === "object" && typeof i.project.id === "string" && i.project.id
          ? { id: i.project.id, name: str(i.project.name), state: i.project.state === "active" || i.project.state === "archived" ? i.project.state : "missing" } : null,
        next_run_at_ms: finiteMs(i.next_run_at_ms),
        last: i.last && typeof i.last === "object" ? normalizeRun(i.last) : null,
        history,
      };
    }),
    timezone: str(r.timezone),
    // Which zone that is (docs/CEF_R10_ROUTINES.md 4): the one of Windows, or one the user chose. A stored choice
    // Windows does not know any more is named in `timezone_missing`. A core that says nothing follows Windows.
    timezone_key: str(r.timezone_key),
    timezone_follows_system: r.timezone_follows_system !== false,
    timezone_missing: str(r.timezone_missing),
    // The routine run in progress (C9); the user's own sends wait until it ends.
    running: r.running && typeof r.running === "object" && typeof r.running.routine_id === "string" && r.running.routine_id
      ? { routine_id: r.running.routine_id, name: str(r.running.name), conversation_id: str(r.running.conversation_id) } : null,
    error: str(r.error),
    last_finished: lf && typeof lf.routine_id === "string" && lf.routine_id && finiteMs(lf.finished_at_ms) !== null
      ? { routine_id: lf.routine_id, name: str(lf.name), status: str(lf.status), finished_at_ms: lf.finished_at_ms, conversation_id: str(lf.conversation_id) } : null,
  };
}

// "09:05" -> "오전 9:05", "00:00" -> "오전 12:00", "12:30" -> "오후 12:30".
function formatClock(time) {
  const ok = validTime(time);
  if (!ok) return "";
  const hour = Number(ok.slice(0, 2));
  return `${hour < 12 ? "오전" : "오후"} ${hour % 12 || 12}:${ok.slice(3)}`;
}

function weekdaysText(days) {
  if (!days) return "매일";
  const key = days.join(",");
  if (key === "1,2,3,4,5") return "평일";
  if (key === "6,7") return "주말";
  return days.map((d) => WEEKDAY_NAMES[d - 1]).join("·");
}

// Korean description of a schedule; `now` only decides whether a one-time date shows its year.
function describeSchedule(raw, now = Date.now()) {
  const s = normalizeSchedule(raw);
  if (!s) return "일정을 알 수 없습니다";
  if (s.kind === "interval") {
    return s.minutes % 60 === 0 ? `${s.minutes / 60}시간마다` : `${s.minutes}분마다`;
  }
  if (s.kind === "weekly") return `매주 ${WEEKDAY_NAMES[s.weekday - 1]}요일 ${formatClock(s.time)}`;
  if (s.kind === "monthly") {
    const day = s.day === ROUTINE.monthEnd ? "마지막 날" : `${s.day}일`;
    return `매월 ${day} ${formatClock(s.time)}`;
  }
  if (s.kind === "custom") return `사용자 지정: ${ruleParts(s.rule)}`;
  if (s.kind === "daily") {
    const when = formatClock(s.time);
    if (!s.weekdays) return `매일 ${when}`;
    const text = weekdaysText(s.weekdays);
    return text === "평일" || text === "주말" ? `${text} ${when}` : `매주 ${text}요일 ${when}`;
  }
  const d = new Date(typeof s.at_ms === "number" ? s.at_ms : 0);
  const year = d.getFullYear() === new Date(now).getFullYear() ? "" : `${d.getFullYear()}년 `;
  const clock = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  return `${year}${d.getMonth() + 1}월 ${d.getDate()}일 ${formatClock(clock)} 한 번`;
}

const pad2 = (n) => String(n).padStart(2, "0");

// <input type="datetime-local"> value ("2026-11-13T15:00", local time) <-> UTC milliseconds.
function parseLocalDateTime(text, utc = false) {
  const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(String(text).trim());
  if (!m) return null;
  const [y, mo, d, hh, mi] = m.slice(1).map(Number);
  if (y < 1970) return null;
  const date = utc ? new Date(Date.UTC(y, mo - 1, d, hh, mi)) : new Date(y, mo - 1, d, hh, mi);
  const ok = utc
    ? date.getUTCFullYear() === y && date.getUTCMonth() === mo - 1 && date.getUTCDate() === d && date.getUTCHours() === hh && date.getUTCMinutes() === mi
    : date.getFullYear() === y && date.getMonth() === mo - 1 && date.getDate() === d && date.getHours() === hh && date.getMinutes() === mi;
  return ok ? date.getTime() : null;
}
function toLocalDateTime(ms) {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}T${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

// What a run of a routine may do, as one choice (docs/CEF_R10_ROUTINES.md 5).
const ROUTINE_PERMISSIONS = [
  { value: "off", label: "도구 사용 끔", short: "도구 끔" },
  { value: "read", label: "읽기 전용 (읽는 도구만)", short: "도구 읽기" },
  { value: "guard", label: "가드 (필요하면 멈추고 묻기)", short: "권한 가드" },
  { value: "full-access", label: "전체 접근", short: "권한 전체 접근" },
];
const routinePermission = (item) => (item.permission_mode === "guard" || item.permission_mode === "full-access" ? item.permission_mode : item.tool_mode === "read" ? "read" : "off");

// values: { name, prompt, kind, at, minutes, time, weekdays: [1..7], weekday, conversationMode, conversationId, toolMode }.
// Returns { ok: true, command } or { ok: false, error }; the host validates again.
function buildRoutineCommand(values, now = Date.now(), id = "") {
  const L = ROUTINE;
  const name = String(values.name || "").trim();
  if (!name) return { ok: false, error: "이름을 입력해 주세요." };
  if (Array.from(name).length > L.name) return { ok: false, error: `이름은 ${L.name}자까지 입력할 수 있습니다.` };
  const prompt = String(values.prompt || "").trim();
  if (!prompt) return { ok: false, error: "질문을 입력해 주세요." };
  if (Array.from(prompt).length > L.prompt) return { ok: false, error: "질문은 4,000자까지 입력할 수 있습니다." };
  let schedule;
  if (id && values.keepSchedule === true) {
    // Omit unchanged schedules, including one-time schedules that have already run.
  } else if (values.kind === "once") {
    const local = String(values.at || "").trim();
    const at = parseLocalDateTime(local, values.hostTimezone === true);
    if (at === null) return { ok: false, error: "실행할 날짜와 시각을 입력해 주세요." };
    if (!values.hostTimezone && at <= now) return { ok: false, error: "지난 시각입니다. 앞으로의 시각을 골라 주세요." };
    // The host resolves the unchanged wall time in the configured Windows zone.
    schedule = { kind: "once", at: local };
  } else if (values.kind === "interval") {
    const text = String(values.minutes === undefined ? "" : values.minutes).trim();
    const minutes = /^\d+$/.test(text) ? Number(text) : NaN;
    if (!(minutes >= L.intervalMin && minutes <= L.intervalMax)) return { ok: false, error: "간격은 1분부터 1,440분(24시간)까지 정할 수 있습니다." };
    schedule = { kind: "interval", minutes };
  } else if (values.kind === "daily" || values.kind === "weekdays" || values.kind === "weekly" || values.kind === "monthly") {
    const time = validTime(values.time);
    if (!time) return { ok: false, error: "시각은 HH:MM 형식(예: 09:00)으로 입력해 주세요." };
    if (values.kind === "weekly") {
      const weekday = Number(values.weekday);
      if (!(Number.isInteger(weekday) && weekday >= 1 && weekday <= 7)) return { ok: false, error: "요일을 골라 주세요." };
      schedule = { kind: "weekly", weekday, time };
    } else if (values.kind === "monthly") {
      const text = String(values.day === undefined ? "" : values.day).trim();
      const day = text === String(L.monthEnd) || /^\d+$/.test(text) ? Number(text) : NaN;
      if (!(day === L.monthEnd || (day >= 1 && day <= 31))) return { ok: false, error: "1일부터 31일 사이의 날짜나 마지막 날을 골라 주세요." };
      schedule = { kind: "monthly", day, time };
    } else if (values.kind === "weekdays") {
      // Monday to Friday: the daily schedule with those days.
      schedule = { kind: "daily", time, weekdays: [1, 2, 3, 4, 5] };
    } else {
      const days = [...new Set((values.weekdays || []).map(Number).filter((d) => Number.isInteger(d) && d >= 1 && d <= 7))].sort((a, b) => a - b);
      schedule = { kind: "daily", time, weekdays: days.length === 0 || days.length === 7 ? null : days };
    }
  } else if (values.kind === "custom") {
    // A rule in iCalendar text; the host reads it and says what it does not take.
    const rule = String(values.rule || "").trim();
    if (!rule) return { ok: false, error: "반복 규칙을 입력해 주세요." };
    if (Array.from(rule).length > L.rule) return { ok: false, error: `반복 규칙은 ${L.rule}자까지 입력할 수 있습니다.` };
    schedule = { kind: "custom", rule };
  } else {
    return { ok: false, error: "일정 종류를 골라 주세요." };
  }
  /** @type {any} */
  let conversation = "new";
  if (values.conversationMode === "existing") {
    if (!values.conversationId) return { ok: false, error: "이어갈 대화를 골라 주세요." };
    conversation = { conversation_id: values.conversationId };
  }
  /** @type {any} */
  const command = {
    type: id ? "ai_routine_update" : "ai_routine_create",
    ...(id ? { id } : {}), name, prompt, ...(schedule ? { schedule } : {}),
    ...(id && values.keepConversation ? {} : { conversation }),
    tool_mode: ROUTINE_PERMISSIONS.some((p) => p.value !== "off" && p.value === values.toolMode) ? "read" : "off",
    // The one choice of the form is two fields of the core: guard and full access are permission modes, and the
    // two read-only choices differ in the tools of the run.
    permission_mode: values.toolMode === "guard" || values.toolMode === "full-access" ? values.toolMode : "read-only",
    // The notice when a run ends (docs/CEF_R11_TASKS.md 2): on unless the form turned it off.
    notifications: values.notifications !== false,
  };
  // The project the runs are filed under in the task list (nothing else about the routine). A new routine sends it
  // only when one is chosen; an edit sends it only when the choice changed, as the id or as null to clear it, so a
  // save of something else leaves a project that was put away or deleted alone.
  const project = String(values.projectId || "");
  if (id) { if (project !== String(values.projectWas || "")) command.project_id = project || null; }
  else if (project) command.project_id = project;
  return { ok: true, command };
}

export {
  buildRoutineCommand,
  ROUTINE_PERMISSIONS,
  routinePermission,
  toLocalDateTime,
  DELETE_HOME_QUESTION,
  ROUTINE,
  ROUTINE_STATUS,
  WEEKDAY_NAMES,
  describeSchedule,
  formatClock,
  normalizeRoutines,
  normalizeSchedule,
};
