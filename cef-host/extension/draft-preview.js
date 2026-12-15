// Read-only preview of a mail / message / calendar / post draft before user approval.
// Used by the final-confirmation card (artifact { type, data }) and by a finished assistant answer (a closed code
// fence whose language is a draft type and whose content is the JSON data object).
// Only text is drawn (textContent): nothing here opens a link or tab, reaches the network, or runs anything.
// A shape it does not know returns null, so the caller keeps its plain code block / JSON.
// Works as a classic script (global NaruDraft) and as a CommonJS module (node tests).
(function (root, factory) {
  const r = /** @type {any} */ (root);
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else r.NaruDraft = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  "use strict";

  const MAX_BYTES = 64 * 1024; // the same limit as the artifact of request_action_confirmation (src/agent_rt/tools/confirm.rs)

  // A field is [label, accepted keys of the data object (the first present one is shown), long text?].
  const field = (label, keys, long) => ({ label, keys, long: !!long });
  const BODY = ["body", "text", "message", "content"];
  const POST = { label: "게시글 초안", bodyExport: true, fields: [field("텍스트", ["text", "body", "content", "message"], true)] };
  const KINDS = {
    "gmail-draft": { label: "메일 초안", fields: [
      field("수신자", ["to", "recipients", "recipient"]), field("참조", ["cc"]), field("숨은 참조", ["bcc"]),
      field("제목", ["subject", "title"]), field("본문", BODY, true)] },
    "imessage-draft": { label: "iMessage 초안", bodyExport: true, fields: [
      field("수신자", ["to", "recipient", "recipients", "contact"]), field("메시지", BODY, true)] },
    "linkedin-message-draft": { label: "LinkedIn 메시지 초안", bodyExport: true, fields: [
      field("수신자", ["to", "recipient", "recipients", "name"]), field("제목", ["subject"]), field("메시지", BODY, true)] },
    "slack-message-draft": { label: "Slack 메시지 초안", bodyExport: true, fields: [
      field("채널", ["channel", "to", "recipient"]), field("메시지", ["message", "body", "text", "content"], true)] },
    "discord-message-draft": { label: "Discord 메시지 초안", bodyExport: true, fields: [
      field("채널", ["channel", "server", "to", "recipient"]), field("메시지", ["message", "body", "text", "content"], true)] },
    "telegram-message-draft": { label: "Telegram 메시지 초안", bodyExport: true, fields: [
      field("채팅", ["chat", "to", "recipient", "channel"]), field("메시지", ["message", "body", "text", "content"], true)] },
    "whatsapp-message-draft": { label: "WhatsApp 메시지 초안", bodyExport: true, fields: [
      field("수신자", ["to", "recipient", "contact", "phone"]), field("메시지", ["message", "body", "text", "content"], true)] },
    "calendar-event-draft": { label: "캘린더 일정 초안", fields: [
      field("제목", ["title", "summary", "subject", "name"]), field("시작", ["start", "start_time", "startTime", "begin"]),
      field("종료", ["end", "end_time", "endTime"]), field("장소", ["location", "place"]),
      field("참석자", ["attendees", "guests", "participants"]), field("설명", ["description", "body", "notes", "text"], true)] },
    "linkedin-post-draft": POST,
    "x-tweet-draft": POST,
  };

  const isObj = (value) => !!value && typeof value === "object" && !Array.isArray(value);
  const known = (type) => typeof type === "string" && Object.hasOwn(KINDS, type);

  function text(value) {
    if (typeof value === "string") return value.trim() ? value : null;
    if (typeof value === "number" && Number.isFinite(value)) return String(value);
    if (Array.isArray(value) && value.length) {
      const parts = value.map((item) => (typeof item === "string" ? item.trim() : null));
      return parts.every((p) => p) ? parts.join(", ") : null;
    }
    return null;
  }

  function el(doc, tag, cls, content, role) {
    const node = doc.createElement(tag);
    if (cls) node.className = cls;
    if (content !== undefined) node.textContent = content;
    if (role) node.setAttribute("data-role", role);
    return node;
  }

  // ---- Local calendar file (.ics) of a calendar-event-draft: built only when the user clicks, saved through a temporary
  // Blob link. Plain event only: no METHOD, ATTENDEE, ORGANIZER or alarm, so nothing here invites or schedules anyone.
  const CAL_PRODID = "-//Naru Browser//Calendar Draft//KO";
  const u8len = (ch) => { const cp = ch.codePointAt(0); return cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4; };
  const pad = (n, width) => String(n).padStart(width, "0");
  const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

  // RFC 5545 TEXT: every line break becomes the two characters \n, so a value can never start a new property.
  function icsEscape(value) {
    return String(value).replace(LONE_SURROGATE, "�")
      .replace(/\r\n|[\r\n\u2028\u2029\u0085]/g, "\n")
      .replace(/[\u0000-\u0008\u000b-\u001f\u007f]/g, "")
      .replace(/[\\;,]/g, "\\$&").replace(/\n/g, "\\n");
  }

  // One logical line folded to at most 75 UTF-8 octets per physical line (continuations start with one space);
  // a character is never split.
  function icsFold(line) {
    let out = "";
    let used = 0;
    for (const ch of line) {
      const n = u8len(ch);
      if (used + n > 75) { out += "\r\n "; used = 1; }
      out += ch;
      used += n;
    }
    return out;
  }

  // A real calendar moment as a Date (UTC fields) or null. Leap days and month lengths are checked by round-trip.
  function utcDate(y, mo, d, h, mi, s) {
    if (y < 1 || y > 9999) return null;
    const date = new Date(0);
    date.setUTCFullYear(y, mo - 1, d);
    date.setUTCHours(h, mi, s, 0);
    if (date.getUTCFullYear() !== y || date.getUTCMonth() !== mo - 1 || date.getUTCDate() !== d) return null;
    return date;
  }
  const dateValue = (date) => `${pad(date.getUTCFullYear(), 4)}${pad(date.getUTCMonth() + 1, 2)}${pad(date.getUTCDate(), 2)}`;
  const stampValue = (date) => `${dateValue(date)}T${pad(date.getUTCHours(), 2)}${pad(date.getUTCMinutes(), 2)}${pad(date.getUTCSeconds(), 2)}Z`;
  const inRange = (date) => !!date && date.getUTCFullYear() >= 1 && date.getUTCFullYear() <= 9999;

  const DATE_ONLY = /^(\d{4})-(\d{2})-(\d{2})$/;
  const DATE_TIME = /^(\d{4})-(\d{2})-(\d{2})[Tt ](\d{2}):(\d{2})(?::(\d{2})(?:\.\d{1,9})?)?(Z|z|[+-]\d{2}:?\d{2})$/;
  const NO_ZONE = /^\d{4}-\d{2}-\d{2}[Tt ]\d{2}:\d{2}(?::\d{2}(?:\.\d{1,9})?)?$/;

  // -> { kind: "date" | "time", date } or { reason }. A time needs an explicit Z / offset: no zone is ever guessed.
  function parseMoment(raw, label) {
    if (typeof raw !== "string") return { reason: `${label} 값이 문자열 날짜가 아닙니다.` };
    const value = raw.trim();
    let m = DATE_ONLY.exec(value);
    if (m) {
      const date = utcDate(+m[1], +m[2], +m[3], 0, 0, 0);
      return date ? { kind: "date", date } : { reason: `${label}이(가) 실제 달력에 없는 날짜입니다.` };
    }
    m = DATE_TIME.exec(value);
    if (m) {
      const zone = m[7].toUpperCase();
      let offset = 0;
      if (zone !== "Z") {
        const hh = +zone.slice(1, 3);
        const mm = +zone.slice(-2);
        if (hh > 23 || mm > 59) return { reason: `${label}의 UTC 오프셋이 올바르지 않습니다.` };
        offset = (zone[0] === "-" ? -1 : 1) * (hh * 60 + mm);
      }
      const hour = +m[4];
      const minute = +m[5];
      const second = m[6] === undefined ? 0 : +m[6];
      if (hour > 23 || minute > 59 || second > 59) return { reason: `${label}의 시각이 올바르지 않습니다.` };
      const local = utcDate(+m[1], +m[2], +m[3], hour, minute, second);
      if (!local) return { reason: `${label}이(가) 실제 달력에 없는 날짜입니다.` };
      const date = new Date(local.getTime() - offset * 60000);
      return inRange(date) ? { kind: "time", date } : { reason: `${label}이(가) 지원 범위(0001~9999년)를 벗어납니다.` };
    }
    if (NO_ZONE.test(value)) return { reason: `${label}에 시간대(Z 또는 +09:00 같은 오프셋)가 없어 시각을 확정할 수 없습니다.` };
    return { reason: `${label} 형식을 알 수 없습니다. YYYY-MM-DD 또는 시간대가 있는 YYYY-MM-DDThh:mm[:ss]±hh:mm 형식이 필요합니다.` };
  }

  function hash64(str) {
    let a = 0x811c9dc5;
    let b = 0x01000193 ^ 0x9e3779b9;
    for (const byte of new TextEncoder().encode(str)) {
      a = Math.imul(a ^ byte, 0x01000193) >>> 0;
      b = Math.imul(b ^ byte, 0x85ebca6b) >>> 0;
      b = (b ^ (b >>> 13)) >>> 0;
    }
    return pad(a.toString(16), 8) + pad(b.toString(16), 8);
  }

  // The first present key of a field of a draft kind (shared by the calendar and the mail export).
  const presentValue = (data, label, kind) => {
    const keys = KINDS[kind || "calendar-event-draft"].fields.find((x) => x.label === label).keys;
    const key = keys.find((k) => data[k] !== undefined && data[k] !== null && data[k] !== "");
    return key === undefined ? undefined : data[key];
  };

  const FILE_RESERVED = /^(?:con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i;
  const fileName = (title, stamp) => `${safeBase(title, "일정")} ${stamp}.ics`;
  function safeBase(title, fallback) {
    let base = title.replace(/[\p{C}\u2028\u2029]/gu, " ").replace(/[\\/:*?"<>|]/g, " ").replace(/\s+/g, " ").trim();
    base = Array.from(base).slice(0, 60).join("").replace(/[. ]+$/, "").trim();
    return !base || FILE_RESERVED.test(base) ? fallback : base;
  }

  // calendarEvent(data) -> { ok: true, event } | { ok: false, reason }. Pure; no clock, no DOM.
  function calendarEvent(data) {
    if (!isObj(data)) return { ok: false, reason: "일정 데이터가 객체가 아닙니다." };
    const titleRaw = presentValue(data, "제목");
    const title = titleRaw === undefined ? null : text(titleRaw);
    if (title === null) return { ok: false, reason: "제목이 없습니다." };
    const startRaw = presentValue(data, "시작");
    if (startRaw === undefined) return { ok: false, reason: "시작 날짜·시각이 없습니다." };
    const start = parseMoment(startRaw, "시작");
    if (start.reason || !start.date) return { ok: false, reason: start.reason || "시작 날짜 오류" };
    const endRaw = presentValue(data, "종료");
    let end = null;
    if (endRaw !== undefined) {
      end = parseMoment(endRaw, "종료");
      if (end.reason || !end.date) return { ok: false, reason: end.reason || "종료 날짜 오류" };
      if (end.kind !== start.kind) return { ok: false, reason: "시작과 종료의 형식(날짜만 / 날짜와 시각)이 서로 다릅니다." };
    }
    let dtstart;
    let dtend = null;
    if (start.kind === "date") {
      // An all-day event: DTEND is exclusive, so the last day given (an end date counts as included) plus one day.
      const last = end ? end.date : start.date;
      if (last.getTime() < start.date.getTime()) return { ok: false, reason: "종료 날짜가 시작 날짜보다 앞섭니다." };
      const exclusive = new Date(last.getTime() + 86400000);
      if (!inRange(exclusive)) return { ok: false, reason: "종료 날짜가 지원 범위(0001~9999년)를 벗어납니다." };
      dtstart = `;VALUE=DATE:${dateValue(start.date)}`;
      dtend = `;VALUE=DATE:${dateValue(exclusive)}`;
    } else {
      if (end && end.date.getTime() <= start.date.getTime()) return { ok: false, reason: "종료 시각이 시작 시각보다 늦지 않습니다." };
      dtstart = `:${stampValue(start.date)}`;
      if (end) dtend = `:${stampValue(end.date)}`;
    }
    const place = presentValue(data, "장소");
    const location = place === undefined ? null : text(place);
    const people = presentValue(data, "참석자");
    const attendees = people === undefined ? null : text(people);
    const notes = presentValue(data, "설명");
    const description = notes === undefined ? null : text(notes);
    const parts = [];
    if (description) parts.push(description);
    if (attendees) parts.push(`참석자: ${attendees}`);
    const uid = `naru-draft-${hash64(JSON.stringify([title, dtstart, dtend, location, description, attendees]))}@naru.local`;
    return {
      ok: true,
      event: { uid, title, dtstart, dtend, location, description: parts.length ? parts.join("\n\n") : null,
        fileName: fileName(title, `${dateValue(start.date).replace(/^(\d{4})(\d{2})(\d{2})$/, "$1-$2-$3")}`) },
    };
  }

  // The .ics text (CRLF line ends, folded by octets) of a calendarEvent() event; `now` is the DTSTAMP moment.
  function toIcs(event, now) {
    const lines = [
      "BEGIN:VCALENDAR", "VERSION:2.0", `PRODID:${CAL_PRODID}`, "CALSCALE:GREGORIAN",
      "BEGIN:VEVENT", `UID:${event.uid}`, `DTSTAMP:${stampValue(now)}`, `DTSTART${event.dtstart}`,
    ];
    if (event.dtend) lines.push(`DTEND${event.dtend}`);
    lines.push(`SUMMARY:${icsEscape(event.title)}`);
    if (event.location) lines.push(`LOCATION:${icsEscape(event.location)}`);
    if (event.description) lines.push(`DESCRIPTION:${icsEscape(event.description)}`);
    lines.push("END:VEVENT", "END:VCALENDAR");
    return lines.map(icsFold).join("\r\n") + "\r\n";
  }

  // Download one local file through a temporary Blob link on the user’s click.
  function saveFile(doc, content, name, mime) {
    const win = doc.defaultView || globalThis;
    const urls = win.URL;
    const BlobCtor = win.Blob;
    if (typeof BlobCtor !== "function" || !urls || typeof urls.createObjectURL !== "function" || !doc.body) return false;
    let href;
    try { href = urls.createObjectURL(new BlobCtor([content], { type: mime })); } catch { return false; }
    try {
      const link = doc.createElement("a");
      link.href = href;
      link.download = name;
      link.rel = "noopener";
      link.hidden = true;
      doc.body.appendChild(link);
      link.click();
      doc.body.removeChild(link);
    } catch { try { urls.revokeObjectURL(href); } catch { /* nothing */ } return false; }
    const later = typeof win.setTimeout === "function" ? win.setTimeout.bind(win) : setTimeout;
    later(() => { try { urls.revokeObjectURL(href); } catch { /* nothing */ } }, 30000);
    return true;
  }

  // ---- Local mail draft file (.eml) of a gmail-draft: built only when the user clicks. An unsent plain-text message
  // (X-Unsent: 1) with the recognised recipient, cc, bcc, subject and body only: no From, Sender, Date or Message-ID,
  // and nothing is sent. A recipient or header that is not clearly safe makes the whole export unavailable.
  const MAIL_MAX_ADDRESSES = 100;
  const MAIL_SUBJECT_MAX = 300;
  const MAIL_CONTROL = /[\u0000-\u001f\u007f-\u009f\u2028\u2029\u202a-\u202e\u2066-\u2069]/;
  const MAIL_ATOM = /^[A-Za-z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[A-Za-z0-9!#$%&'*+/=?^_`{|}~-]+)*$/;
  const MAIL_LABEL = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?$/;
  const MAIL_NAME = /^[\p{L}\p{M}\p{N}][\p{L}\p{M}\p{N} .'_-]*$/u;
  const MAIL_FIELDS = [["to", "수신자"], ["cc", "참조"], ["bcc", "숨은 참조"]];
  const hasLoneSurrogate = (s) => { LONE_SURROGATE.lastIndex = 0; return LONE_SURROGATE.test(s); };

  function safeAddress(addr) {
    const at = addr.split("@");
    if (addr.length > 254 || at.length !== 2 || !at[0] || at[0].length > 64 || !MAIL_ATOM.test(at[0]) || at[1].length > 253) return false;
    const labels = at[1].split(".");
    return labels.length >= 2 && labels.every((l) => MAIL_LABEL.test(l));
  }

  // -> { list: [{ name, addr }] } (empty = field not given) or { reason }. Mailboxes: `a@b.test` or `이름 <a@b.test>`.
  function parseMailboxes(value, label) {
    const items = typeof value === "string" ? [value] : Array.isArray(value) ? value : null;
    if (!items) return { reason: `${label} 값이 문자열 또는 문자열 배열이 아닙니다.` };
    const list = [];
    for (const item of items) {
      if (typeof item !== "string") return { reason: `${label}에 문자열이 아닌 값이 있습니다.` };
      if (MAIL_CONTROL.test(item) || hasLoneSurrogate(item)) return { reason: `${label}에 줄바꿈 또는 제어 문자가 있습니다.` };
      if (!item.trim() && typeof value === "string") continue;
      for (const part of item.split(/[,;]/)) {
        const text = part.trim();
        const m = /^([^<>]*)<([^<>]*)>$/.exec(text);
        const name = m ? m[1].trim() : "";
        const addr = m ? m[2].trim() : text;
        if (!safeAddress(addr)) return { reason: `${label}의 '${Array.from(text).slice(0, 40).join("")}'은(는) 안전하게 해석할 수 있는 메일 주소가 아닙니다.` };
        if (name && (!MAIL_NAME.test(name) || Array.from(name).length > 100)) return { reason: `${label}의 표시 이름이 안전한 형식이 아닙니다.` };
        list.push({ name, addr });
        if (list.length > MAIL_MAX_ADDRESSES) return { reason: `${label}의 주소가 ${MAIL_MAX_ADDRESSES}개를 넘습니다.` };
      }
    }
    return { list };
  }

  const b64 = (bytes) => {
    let bin = "";
    for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return btoa(bin);
  };

  // RFC 2047 encoded words (UTF-8, B), at most 36 octets each so every line stays well under 76; never splits a character.
  function encodedWords(value) {
    const enc = new TextEncoder();
    const words = [];
    let chunk = "";
    let size = 0;
    for (const ch of value) {
      const n = u8len(ch);
      if (size + n > 36) { words.push(chunk); chunk = ""; size = 0; }
      chunk += ch;
      size += n;
    }
    if (chunk) words.push(chunk);
    return words.map((w) => `=?UTF-8?B?${b64(enc.encode(w))}?=`).join("\r\n ");
  }

  const formatMailbox = ({ name, addr }) => {
    if (!name) return addr;
    return /^[\x20-\x7e]+$/.test(name) ? `"${name}" <${addr}>` : `${encodedWords(name)}\r\n <${addr}>`;
  };

  // mailDraft(data) -> { ok: true, draft } | { ok: false, reason }. Pure; no clock, no DOM.
  function mailDraft(data) {
    if (!isObj(data)) return { ok: false, reason: "메일 데이터가 객체가 아닙니다." };
    /** @type {{ recipients: Record<string, any[]>, subject: string | null, body: string | null, fileName: string, hasBcc: boolean }} */
    const draft = { recipients: {}, subject: null, body: null, fileName: "", hasBcc: false };
    let count = 0;
    for (const [key, label] of MAIL_FIELDS) {
      const raw = presentValue(data, label, "gmail-draft");
      if (raw === undefined) continue;
      const parsed = parseMailboxes(raw, label);
      if (parsed.reason || !parsed.list) return { ok: false, reason: parsed.reason || "주소 오류" };
      if (!parsed.list.length) continue;
      count += parsed.list.length;
      if (count > MAIL_MAX_ADDRESSES * 2) return { ok: false, reason: "주소가 너무 많습니다." };
      draft.recipients[key] = parsed.list;
    }
    draft.hasBcc = !!draft.recipients.bcc;
    const rawSubject = presentValue(data, "제목", "gmail-draft");
    if (rawSubject !== undefined) {
      if (typeof rawSubject !== "string") return { ok: false, reason: "제목이 문자열이 아닙니다." };
      if (MAIL_CONTROL.test(rawSubject) || hasLoneSurrogate(rawSubject)) return { ok: false, reason: "제목에 줄바꿈 또는 제어 문자가 있습니다." };
      const subject = rawSubject.trim();
      if (Array.from(subject).length > MAIL_SUBJECT_MAX) return { ok: false, reason: `제목이 ${MAIL_SUBJECT_MAX}자를 넘습니다.` };
      if (subject) draft.subject = subject;
    }
    const rawBody = presentValue(data, "본문", "gmail-draft");
    if (rawBody !== undefined) {
      if (typeof rawBody !== "string" && !(typeof rawBody === "number" && Number.isFinite(rawBody))) return { ok: false, reason: "본문이 문자열이 아닙니다." };
      const body = String(rawBody).replace(LONE_SURROGATE, "�").replace(/\u0000/g, "")
        .replace(/\r\n|[\r\n\u2028\u2029\u0085]/g, "\r\n");
      if (new TextEncoder().encode(body).length > MAX_BYTES) return { ok: false, reason: "본문이 너무 깁니다." };
      if (body.trim()) draft.body = body;
    }
    if (!count && draft.subject === null && draft.body === null) return { ok: false, reason: "저장할 수신자, 제목, 본문이 없습니다." };
    draft.fileName = `${safeBase(draft.subject || "", "메일 초안")}.eml`;
    return { ok: true, draft };
  }

  // The .eml text of a mailDraft() draft: CRLF everywhere, headers pure ASCII, body base64 in 76-character lines.
  function toEml(draft) {
    const lines = ["X-Unsent: 1"];
    for (const [key, label] of [["to", "To"], ["cc", "Cc"], ["bcc", "Bcc"]]) {
      const list = draft.recipients[key];
      if (list && list.length) lines.push(`${label}: ${list.map(formatMailbox).join(",\r\n ")}`);
    }
    if (draft.subject !== null) {
      const plain = /^[\x20-\x7e]+$/.test(draft.subject) && draft.subject.length <= 60 && !draft.subject.includes("=?");
      lines.push(`Subject: ${plain ? draft.subject : encodedWords(draft.subject)}`);
    }
    lines.push("MIME-Version: 1.0", "Content-Type: text/plain; charset=UTF-8", "Content-Transfer-Encoding: base64", "");
    const body = draft.body === null ? "" : (b64(new TextEncoder().encode(draft.body)).match(/.{1,76}/g) || []).join("\r\n");
    return lines.join("\r\n") + "\r\n" + (body ? body + "\r\n" : "");
  }

  // The action box under a card: a button that downloads only on its click, plus an optional copy button and a status line.
  // spec: { prefix, fileLabel, hint, noteOf(event), copyText? }, verdict: { ok, reason, <item> }, make(verdict) -> { text, name, mime }.
  function fileActions(doc, spec, verdict, make) {
    const box = el(doc, "div", "confirm-draft-actions", undefined, `${spec.prefix}-actions`);
    if (!verdict.ok) {
      box.appendChild(el(doc, "p", "confirm-draft-note", `이 초안은 ${spec.fileLabel}로 저장할 수 없습니다. ${verdict.reason}`, `${spec.prefix}-download-unavailable`));
      return box;
    }
    const button = el(doc, "button", "confirm-draft-action", `${spec.fileLabel} 저장`, `${spec.prefix}-download`);
    button.setAttribute("type", "button");
    const status = el(doc, "p", "confirm-draft-note", spec.noteOf(verdict) + spec.hint, `${spec.prefix}-download-status`);
    status.setAttribute("aria-live", "polite");
    button.addEventListener("click", (event) => {
      if (event && typeof event.preventDefault === "function") event.preventDefault();
      const file = make(verdict);
      const ok = saveFile(doc, file.text, file.name, file.mime);
      status.textContent = ok ? `${file.name} 다운로드를 요청했습니다.` : "이 화면에서는 파일을 저장할 수 없습니다.";
    });
    box.appendChild(button);
    if (typeof spec.copyText === "string") {
      const copyBtn = el(doc, "button", "confirm-draft-action", "본문 복사", `${spec.prefix}-copy`);
      copyBtn.setAttribute("type", "button");
      copyBtn.addEventListener("click", async (event) => {
        if (event && typeof event.preventDefault === "function") event.preventDefault();
        const win = doc.defaultView || globalThis;
        const clip = win && win.navigator && win.navigator.clipboard;
        if (!clip || typeof clip.writeText !== "function") {
          status.textContent = "이 화면에서는 클립보드에 복사할 수 없습니다.";
          return;
        }
        try {
          await clip.writeText(spec.copyText);
          status.textContent = "본문을 클립보드에 복사했습니다.";
        } catch {
          status.textContent = "이 화면에서는 클립보드에 복사할 수 없습니다.";
        }
      });
      box.appendChild(copyBtn);
    }
    box.appendChild(status);
    return box;
  }

  function calendarActions(doc, data) {
    return fileActions(doc, {
      prefix: "calendar", fileLabel: "캘린더 파일(.ics)", hint: "저장한 파일을 캘린더 앱에서 열 수 있습니다.",
      noteOf: (v) => (v.event.dtstart.startsWith(";VALUE=DATE") ? "종일 일정은 끝 날짜까지 포함합니다. " : ""),
    }, calendarEvent(data), (v) => ({ text: toIcs(v.event, new Date()), name: v.event.fileName, mime: "text/calendar;charset=utf-8" }));
  }

  function mailActions(doc, data) {
    return fileActions(doc, {
      prefix: "mail", fileLabel: "메일 초안 파일(.eml)", hint: "파일을 메일 앱에서 열어 검토할 수 있습니다.",
      noteOf: (v) => (v.draft.hasBcc ? "숨은 참조 주소가 파일에 포함됩니다. " : ""),
    }, mailDraft(data), (v) => ({ text: toEml(v.draft), name: v.draft.fileName, mime: "message/rfc822" }));
  }

  // create(doc, { type, data, raw }) -> element | null. `raw` is the text behind the "원자료 전체 보기" toggle.
  // A field of an unexpected shape makes the whole draft unrecognised; a draft with nothing to show is too.
  // The confirmation card uses this: it never gets an action.
  function create(doc, args) { return build(doc, args, false); }

  function build(doc, { type, data, raw }, withActions) {
    if (!known(type) || !isObj(data)) return null;
    const spec = KINDS[type];
    const rows = [];
    for (const f of spec.fields) {
      const key = f.keys.find((k) => data[k] !== undefined && data[k] !== null);
      if (key === undefined) continue;
      const value = text(data[key]);
      if (value === null) { if (data[key] === "") continue; return null; }
      rows.push({ label: f.label, value, long: f.long });
    }
    if (!rows.length) return null;
    const list = el(doc, "dl", "confirm-fields");
    for (const row of rows) {
      const item = el(doc, "div", `confirm-field${row.long ? " is-long" : ""}`, undefined, "confirm-field");
      item.appendChild(el(doc, "dt", "confirm-field-label", row.label));
      const dd = el(doc, "dd", "confirm-field-value", row.value, "confirm-field-value");
      dd.setAttribute("dir", "auto");
      item.appendChild(dd);
      list.appendChild(item);
    }
    const rawBox = el(doc, "details", "confirm-raw", undefined, "confirm-raw");
    rawBox.appendChild(el(doc, "summary", "", "원자료 전체 보기", "confirm-raw-toggle"));
    const pre = el(doc, "pre", "confirm-json", String(raw), "confirm-raw-json");
    pre.setAttribute("tabindex", "0");
    rawBox.appendChild(pre);
    const box = el(doc, "div", "confirm-artifact confirm-draft", undefined, "confirm-artifact");
    box.setAttribute("data-type", type);
    box.appendChild(el(doc, "p", "confirm-draft-kind", `${spec.label} · 읽기 전용 미리보기`, "confirm-draft-kind"));
    box.appendChild(list);
    if (withActions === true && type === "calendar-event-draft") box.appendChild(calendarActions(doc, data));
    if (withActions === true && type === "gmail-draft") box.appendChild(mailActions(doc, data));
    if (withActions && spec.bodyExport) {
      const body = rows.find(row => row.long);
      if (body) box.appendChild(fileActions(doc, {
        prefix: "body", fileLabel: "본문 텍스트(.txt)", hint: "화면에 표시된 본문만 저장합니다.", noteOf: () => "", copyText: body.value,
      }, { ok: true }, () => ({ text: body.value, name: spec.label + ".txt", mime: "text/plain;charset=utf-8" })));
    }
    box.appendChild(rawBox);
    return box;
  }

  // The preview of a fenced answer block, or null (the caller keeps the code block): a registered language,
  // a fence that was closed, JSON that is an object, and a size within the limit of the confirmation artifact.
  function fromFence(doc, lang, source, closed, opts) {
    if (closed !== true || !known(lang) || typeof source !== "string") return null;
    if (source.length > MAX_BYTES || new TextEncoder().encode(source).length > MAX_BYTES) return null;
    let data;
    try { data = JSON.parse(source); } catch { return null; }
    const withActions = !opts || opts.withActions !== false;
    return build(doc, { type: lang, data, raw: source }, withActions);
  }

  return { KINDS, MAX_BYTES, create, fromFence, calendarEvent, toIcs, mailDraft, toEml };
});
