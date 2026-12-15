import { button, h, option, reconcile, setText } from "./dom.js";
import { iconsApi } from "./legacy.js";
import { LIMITS, arr, chars, str } from "./shared.js";
import { canEdit } from "./state.js";

// ---- projects (settings) -------------------------------------------------------------

// The projects a new conversation, or a move, may go to: those not put away (`ai_archive_project`), and
// `keepId` even when it is put away, so a conversation already in such a project still shows where it is.
function offeredProjects(w, keepId) {
  return arr(w && w.projects).filter((p) => p.archived !== true || (!!keepId && p.id === keepId));
}
// The name of a project in a list that holds put-away ones too.
function projectLabel(p) {
  const name = str(p.name) || "이름 없는 프로젝트";
  return p.archived === true ? name + " (보관됨)" : name;
}

// The look a user may give a project: keys of the core's allowlist (ai_set_project_appearance), drawn from the
// icons of ui-icons.js; nothing is loaded. Anything else a state carries counts as the default look.
const PROJECT_ICONS = { project: "기본 아이콘", folder: "폴더", file: "문서", globe: "지구", terminal: "터미널", clock: "시계", sparkle: "반짝임", shield: "방패", list: "목록", branch: "분기" };
const PROJECT_COLORS = { blue: ["파랑", "#2563eb"], green: ["초록", "#16a34a"], amber: ["호박", "#b45309"], red: ["빨강", "#dc2626"], violet: ["보라", "#7c3aed"], teal: ["청록", "#0f766e"], slate: ["회색", "#475569"] };
const has = (table, key) => typeof key === "string" && Object.prototype.hasOwnProperty.call(table, key);
// { icon, color } (each "" for the default), or null when the project has no look.
function projectLook(p) {
  if (!p || typeof p !== "object") return null;
  const icon = has(PROJECT_ICONS, p.icon) ? p.icon : "";
  const color = has(PROJECT_COLORS, p.color) ? p.color : "";
  return icon || color ? { icon, color } : null;
}
// Fills `slot` (a span) with the icon of the project in its colour; hidden for the default look. Decorative:
// the name next to it, and the settings, say the same in words.
function paintProjectMark(doc, slot, p) {
  const look = projectLook(p);
  const key = look ? look.icon + "/" + look.color : "";
  if (slot.getAttribute("data-look") === key) return;
  slot.setAttribute("data-look", key);
  while (slot.firstChild) slot.removeChild(slot.firstChild);
  slot.hidden = !look;
  slot.setAttribute("aria-hidden", "true");
  if (!look) { slot.removeAttribute("style"); return; }
  if (look.color) slot.setAttribute("style", "color:" + PROJECT_COLORS[look.color][1]); else slot.removeAttribute("style");
  const icons = iconsApi();
  if (icons) slot.appendChild(icons.icon(doc, look.icon || "project", { size: 14 }));
}

// ---- text files linked to a project (ai_project_file_add / ai_project_file_remove) ----------------
// Limits of the core (ai_workspace::MAX_PROJECT_FILE*): checked here before the bytes are read, and again by the core.
const PROJECT_FILE = { count: 4, bytes: 8192, total: 16384, name: 80, preview: 600, reviewBytes: 256 * 1024 };
// Control characters other than tab and line breaks, and invisible direction / separator marks.
const PROJECT_FILE_BAD = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F-\u009F\u2028\u2029\u202A-\u202E\u2066-\u2069\uFEFF]/;
const PROJECT_FILE_NAME_BAD = /[\u0000-\u001F\u007F-\u009F<>:"|?*\u2028\u2029\u202A-\u202E\u2066-\u2069\uFEFF]/;
const projectFilesOf = (project) => arr(project && project.files).filter((f) => f && typeof f.id === "string" && typeof f.name === "string" && Number.isInteger(f.bytes) && f.bytes >= 0);
const sameIds = (a, b) => a.length === b.length && a.every((id, i) => id === b[i]);

// `selected()` is the project chosen in the form. A file is read, shown (name, size, the start of its text) and only
// linked by a click on "이 파일 연결"; choosing another project, cancelling, putting the project away or a change of the
// list from another window drops what was read, and a read that finishes late is dropped by its number.
function projectFilesPanel(doc, ctrl, selected, inSettings = false) {
  const note = h(doc, "p", { cls: "muted", attrs: { "data-role": "project-files-note" }, text: inSettings
    ? "연결한 텍스트는 이 프로젝트에서 질문을 보낼 때 AI에 전달됩니다."
    : "선택한 파일의 텍스트 사본을 저장합니다. 이후 이 프로젝트에서 질문을 보낼 때마다 본문을 AI에 전달합니다. 글·Markdown과 Word·PowerPoint·Excel·한글 문서에서 필요한 본문을 선택할 수 있습니다. 한 개당 8 KiB, 프로젝트당 최대 4개와 합계 16 KiB까지 연결할 수 있습니다." });
  const list = h(doc, "ul", { cls: "project-files-list", attrs: { "data-role": "project-files" } });
  const empty = h(doc, "p", { cls: "muted", attrs: { "data-role": "project-files-empty" }, text: "연결된 파일이 없습니다." });
  const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "project-files-error" } });
  error.hidden = true;
  const fail = (text) => { setText(error, text || ""); error.hidden = !text; };
  const input = h(doc, "input", { attrs: { type: "file", accept: ".txt,.md,.docx,.pptx,.xlsx,.hwpx,text/plain,text/markdown", "aria-label": "연결할 파일", "data-role": "project-file-input", tabindex: "-1" } });
  input.hidden = true;
  const pick = button(doc, "파일 선택", () => pickFile(null), "small-button", "project-file-pick");
  const previewName = h(doc, "strong", { attrs: { "data-role": "project-file-preview-name" } });
  const previewText = h(doc, "pre", { cls: "project-file-preview-text", attrs: { "data-role": "project-file-preview-text" } });
  const sourceBox = h(doc, "textarea", { cls: "memory-input", attrs: { rows: "8", readonly: "", "aria-label": "발췌할 원문", "data-role": "project-file-source" } });
  const chooseRange = button(doc, "선택한 부분 사용", () => {
    const c = candidate;
    if (!c || linking) return;
    const excerpt = c.original.slice(sourceBox.selectionStart, sourceBox.selectionEnd);
    if (!excerpt.trim()) { fail("원문에서 연결할 부분을 선택해 주세요."); return; }
    const bytes = new TextEncoder().encode(excerpt).length;
    if (bytes > c.limit) { fail(`선택한 부분은 ${bytes.toLocaleString("ko-KR")}바이트입니다. ${c.limit.toLocaleString("ko-KR")}바이트 이내로 선택해 주세요.`); return; }
    c.text = excerpt;
    c.bytes = bytes;
    c.choosing = false;
    fail("");
    render(ctrl.snapshot(), current(), lastEditable);
    confirm.focus();
  }, "small-button", "project-file-use-excerpt");
  const rangeBox = h(doc, "div", {}, [sourceBox, chooseRange]);
  const showRange = button(doc, "본문에서 발췌", () => {
    if (!candidate || linking) return;
    candidate.choosing = true;
    render(ctrl.snapshot(), current(), lastEditable);
    sourceBox.focus();
  }, "small-button", "project-file-choose-excerpt");
  const confirm = button(doc, "이 파일 연결", () => link(), "small-button", "project-file-confirm");
  const viewName = h(doc, "strong", { attrs: { "data-role": "project-file-view-name" } });
  const viewText = h(doc, "pre", { cls: "project-file-preview-text", attrs: { "data-role": "project-file-view-text" } });
  const viewClose = button(doc, "닫기", () => closeView(), "small-button", "project-file-view-close");
  const viewer = h(doc, "div", { cls: "confirm", attrs: { "data-role": "project-file-view" } }, [
    h(doc, "p", { text: "저장된 사본의 전체 내용입니다. 원본 파일이 아니라 이 프로젝트에 저장한 사본이며, 질문마다 AI에 전달됩니다." }),
    viewName, viewText, h(doc, "div", { cls: "row-actions" }, [viewClose]),
  ]);
  viewer.hidden = true;
  const cancel = button(doc, "취소", () => { drop(""); render(ctrl.snapshot(), current(), lastEditable); }, "small-button", "project-file-cancel");
  const preview = h(doc, "div", { cls: "confirm", attrs: { "data-role": "project-file-preview" } }, [
    h(doc, "p", { text: "아래 내용을 이 프로젝트에 연결할까요? 연결하기 전에는 아무것도 저장하거나 AI에 보내지 않습니다." }),
    previewName, previewText, rangeBox, h(doc, "div", { cls: "row-actions" }, [showRange, cancel, confirm]),
  ]);
  preview.hidden = true;
  const el = h(doc, "div", { cls: "project-files", attrs: { "data-role": "project-files-section" } }, [
    ...(inSettings ? [] : [h(doc, "h4", { text: "연결된 파일" })]),
    note, empty, list, h(doc, "div", { cls: "row-actions" }, [pick, input]), error, viewer, preview,
  ]);

  let pendingRead = null;
  const readStatus = h(doc, "span", { attrs: { role: "status" }, text: "본문을 읽는 중…" });
  const stopRead = button(doc, "읽기 취소", () => { drop(""); render(ctrl.snapshot(), current(), lastEditable); }, "small-button", "project-file-read-cancel");
  const reading = h(doc, "div", { cls: "row-actions", attrs: { "data-role": "project-file-reading" } }, [readStatus, stopRead]);
  reading.hidden = true;
  el.appendChild(reading);
  let reads = 0;       // numbers the reads: a switch, a cancel or a newer pick bumps it
  let candidate = null; // { project, name, text, bytes, known, replace }  (replace = id of the copy to replace, or null)
  let picker = null;
  let viewing = null;   // Current request and its private reply in this settings view.
  let views = 0;
  function closeView() {
    views += 1;
    viewing = null;
    render(ctrl.snapshot(), current(), lastEditable);
  }
  async function openView(project, file) {
    const mine = ++views;
    viewing = { project, file, copy: null };
    render(ctrl.snapshot(), current(), lastEditable);
    const reply = await ctrl.query({ type: "ai_project_file_view", project_id: project, file_id: file });
    if (mine !== views || selected() !== project) return;
    const copy = reply && reply.ok && reply.project_file;
    if (copy && copy.project_id === project && copy.file_id === file && typeof copy.name === "string" && typeof copy.text === "string") {
      viewing.copy = copy;
      fail("");
    } else {
      viewing = null;
      fail(str(reply && reply.error, "파일 내용을 불러오지 못했습니다."));
    }
    render(ctrl.snapshot(), current(), lastEditable);
  }
  let linking = false;
  let key = null;
  let lastEditable = true;
  const current = () => { const id = selected(); return id ? ctrl.snapshot().ai.workspace.projects.find((p) => p.id === id) || null : null; };
  function drop(message) { reads += 1; pendingRead = null; candidate = null; fail(message); }
  function pickFile(replace) {
    const project = current();
    if (!project || project.archived || !lastEditable || linking) return;
    picker = { project: project.id, replace, generation: reads };
    input.click();
  }

  input.addEventListener("cancel", () => { picker = null; });
  input.addEventListener("change", async () => {
    const file = Array.from(input.files || [])[0];
    try { input.value = ""; } catch { /* some engines refuse to reset it */ }
    const picked = picker;
    picker = null;
    if (!file || (inSettings && !picked) || !lastEditable ||
        (picked && (picked.generation !== reads || picked.project !== selected()))) return;
    const replace = picked?.replace ?? null;
    const mine = ++reads;
    pendingRead = null;
    candidate = null;
    fail("");
    const project = current();
    const files = projectFilesOf(project);
    const old = replace === null ? null : files.find((f) => f.id === replace) || null;
    const originalName = (str(file.name).split(/[\\/]/).pop() || "").trim();
    const documentFile = /.+\.(docx|pptx|xlsx|hwpx)$/i.test(originalName);
    const name = documentFile ? originalName + ".txt" : originalName;
    const refuse = (text) => { pendingRead = null; fail(text); render(ctrl.snapshot(), current(), lastEditable); };
    if (!project) return refuse("프로젝트를 먼저 선택하세요.");
    if (project.archived === true) return refuse("보관한 프로젝트에는 파일을 연결할 수 없습니다. 먼저 다시 꺼내세요.");
    if (replace !== null && !old) return refuse("이미 연결이 해제되었거나 교체된 파일입니다.");
    if (!old && files.length >= PROJECT_FILE.count) return refuse(`파일은 프로젝트당 ${PROJECT_FILE.count}개까지 연결할 수 있습니다.`);
    if (/\.hwp$/i.test(originalName)) return refuse("한글에서 .hwpx 형식으로 저장한 뒤 선택해 주세요.");
    if (!documentFile && !/^.+\.(txt|md)$/i.test(originalName)) return refuse(".txt, .md, .docx, .pptx, .xlsx, .hwpx 파일을 선택해 주세요.");
    if (chars(name) > PROJECT_FILE.name || PROJECT_FILE_NAME_BAD.test(name)) return refuse("파일 이름이 너무 길거나 쓸 수 없는 문자가 있습니다.");
    if (files.some((f) => f !== old && f.name.toLowerCase() === name.toLowerCase())) return refuse("같은 이름의 파일이 이미 연결되어 있습니다.");
    // Before a byte is read.
    const maxRead = documentFile ? 32 * 1024 * 1024 : PROJECT_FILE.reviewBytes + 3;
    if (typeof file.size !== "number" || file.size > maxRead) return refuse(documentFile ? "미리 볼 수 있는 문서는 32 MiB까지입니다." : "미리 볼 수 있는 글은 256 KiB까지입니다.");
    const target = project.id;
    const known = files.map((f) => f.id);
    pendingRead = { project: target, known };
    render(ctrl.snapshot(), project, lastEditable);
    let text;
    try {
      if (documentFile) {
        const reply = await ctrl.previewProjectDocument(file, originalName);
        if (mine !== reads || selected() !== target) return;
        if (!reply?.ok || typeof reply.text !== "string") return refuse(str(reply?.error, "문서에서 본문을 추출하지 못했습니다."));
        text = reply.text;
      } else {
        const bytes = await file.arrayBuffer();
        if (mine !== reads || selected() !== target) return;
        text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
      }
    } catch (e) {
      if (mine !== reads || selected() !== target) return;
      return refuse(e instanceof TypeError ? "UTF-8 글이 아니어서 읽지 못했습니다. UTF-8로 저장한 파일을 고르세요." : "파일을 읽지 못했습니다.");
    }
    text = text.replace(/\r\n?/g, "\n");
    const size = new TextEncoder().encode(text).length;
    if (text.trim() === "") return refuse("비어 있는 파일은 연결할 수 없습니다.");
    if (PROJECT_FILE_BAD.test(text)) return refuse("제어 문자가 들어 있는 파일은 연결할 수 없습니다.");
    if (size > PROJECT_FILE.reviewBytes) return refuse("미리 볼 수 있는 글은 256 KiB까지입니다.");
    const remaining = PROJECT_FILE.total - files.reduce((sum, f) => sum + (f === old ? 0 : f.bytes), 0);
    const limit = Math.min(PROJECT_FILE.bytes, remaining);
    if (limit <= 0) return refuse("프로젝트 파일 용량이 가득 찼습니다. 기존 사본을 교체하거나 연결을 해제해 주세요.");
    const fits = size <= limit;
    pendingRead = null;
    candidate = { project: target, name, original: text, text: fits ? text : "", bytes: fits ? size : 0, known, replace, limit, choosing: !fits };
    render(ctrl.snapshot(), current(), lastEditable);
  });

  async function link() {
    const c = candidate;
    if (!c || linking || !lastEditable || !canEdit(ctrl.snapshot()) || c.choosing || !c.text || c.bytes > c.limit) return;
    const project = current();
    if (!project || project.id !== c.project || project.archived === true) { drop("프로젝트가 바뀌어 연결하지 않았습니다."); render(ctrl.snapshot(), project, lastEditable); return; }
    if (!sameIds(projectFilesOf(project).map((f) => f.id), c.known)) { drop("다른 창에서 파일 목록이 바뀌었습니다. 파일을 다시 선택하세요."); render(ctrl.snapshot(), project, lastEditable); return; }
    linking = true;
    render(ctrl.snapshot(), project, lastEditable);
    let reply;
    try {
      reply = await ctrl.send(c.replace === null
        ? { type: "ai_project_file_add", project_id: c.project, known: c.known, name: c.name, text: c.text }
        : { type: "ai_project_file_replace", project_id: c.project, file_id: c.replace, known: c.known, name: c.name, text: c.text });
    } finally { linking = false; }
    if (selected() === c.project) {
      if (reply && reply.ok) { if (candidate === c) candidate = null; fail(""); }
      else fail(str(reply && reply.error, "파일을 연결하지 못했습니다."));
    }
    render(ctrl.snapshot(), current(), lastEditable);
  }

  function render(snap, project, editable) {
    lastEditable = editable;
    el.hidden = !project;
    const files = projectFilesOf(project);
    const putAway = !!project && project.archived === true;
    const review = candidate || pendingRead;
    if (review && (!project || project.id !== review.project || putAway || !sameIds(files.map((f) => f.id), review.known))) {
      drop(project && project.id === review.project ? "프로젝트의 파일 목록이 바뀌어 선택을 취소했습니다. 다시 선택하세요." : "");
    }
    // The opened copy goes away with its project or file (switch, unlink, replace in any window).
    if (viewing && (!project || project.id !== viewing.project || !files.some((f) => f.id === viewing.file))) {
      views += 1;
      viewing = null;
    }
    const showing = viewing && viewing.copy;
    viewer.hidden = !showing;
    setText(viewName, showing ? showing.name : "");
    setText(viewText, showing ? showing.text : "");
    const k = JSON.stringify([project && project.id, files.map((f) => [f.id, f.name, f.bytes]), editable, putAway, linking]);
    if (k !== key) {
      key = k;
      const rows = files.map((f) => {
        const remove = button(doc, "연결 해제", async () => {
          if (selected() !== project.id || !canEdit(ctrl.snapshot())) return;
          const reply = await ctrl.send({ type: "ai_project_file_remove", project_id: project.id, file_id: f.id });
          if (selected() === project.id) fail(reply && reply.ok ? "" : str(reply && reply.error, "연결을 해제하지 못했습니다."));
        }, "small-button", "project-file-remove");
        remove.setAttribute("aria-label", `${f.name} 연결 해제`);
        remove.disabled = !editable;
        const view = button(doc, "내용 보기", () => {
          if (selected() === project.id) return openView(project.id, f.id);
        }, "small-button", "project-file-view-open");
        view.setAttribute("aria-label", `${f.name} 내용 보기`);
        const swap = button(doc, "사본 교체", () => { if (selected() === project.id) pickFile(f.id); }, "small-button", "project-file-replace");
        swap.setAttribute("aria-label", `${f.name} 사본 교체`);
        swap.disabled = !editable || putAway || linking;
        return h(doc, "li", { attrs: { "data-id": f.id, "data-role": "project-file" } }, [h(doc, "span", { text: f.name }), h(doc, "span", { cls: "muted", text: ` ${Number(f.bytes).toLocaleString("en-US")}바이트 ` }), view, swap, remove]);
      });
      reconcile(list, rows);
    }
    empty.hidden = files.length > 0;
    list.hidden = files.length === 0;
    pick.disabled = !editable || putAway || linking || files.length >= PROJECT_FILE.count;
    reading.hidden = !pendingRead;
    preview.hidden = !candidate;
    rangeBox.hidden = !candidate?.choosing;
    showRange.hidden = !candidate || candidate.choosing;
    previewText.hidden = !candidate || candidate.choosing;
    const source = candidate?.choosing ? candidate.original : "";
    if (sourceBox.value !== source) sourceBox.value = source;
    if (candidate) {
      setText(previewName, candidate.choosing ? `${candidate.name} · 연결할 부분을 ${candidate.limit.toLocaleString("ko-KR")}바이트 이내로 선택하세요.` : `${candidate.name} (${candidate.bytes.toLocaleString("en-US")}바이트)`);
      const shown = Array.from(candidate.text);
      setText(previewText, shown.slice(0, PROJECT_FILE.preview).join("") + (shown.length > PROJECT_FILE.preview ? "\n…" : ""));
    } else {
      setText(previewName, "");
      setText(previewText, "");
    }
    setText(confirm, candidate && candidate.replace !== null ? "이 파일로 교체" : "이 파일 연결");
    confirm.disabled = !editable || linking || !candidate?.text || candidate.choosing;
    cancel.disabled = linking;
  }
  return { el, render, reset() { drop(""); closeView(); } };
}

/**
 * @typedef {object} ProjectEditorOptions
 * @property {(id: string, children: HTMLElement[]) => HTMLElement} field
 * @property {(message: string) => void} onError
 * @property {(trigger: HTMLElement, project: import("../types/naru-api.d.ts").ProjectItem,
 *   commit: () => Promise<import("../types/naru-api.d.ts").CommandReply | false>) => void} confirmDelete
 */

/** @param {ProjectEditorOptions | null} [settings] */
function projects(doc, ctrl, settings = null) {
  const select = h(doc, "select", { attrs: { "aria-label": "프로젝트", "data-role": "project-select" } });
  // 아이콘 / 색: sent as soon as they are picked, for a project that exists; "기본값" resets.
  const iconSelect = h(doc, "select", { attrs: { "aria-label": "프로젝트 아이콘", "data-role": "project-icon" } },
    [option(doc, "", "기본"), ...Object.entries(PROJECT_ICONS).filter(([key]) => key !== "project").map(([key, label]) => option(doc, key, label))]);
  const colorSelect = h(doc, "select", { attrs: { "aria-label": "프로젝트 색", "data-role": "project-color" } },
    [option(doc, "", "기본"), ...Object.entries(PROJECT_COLORS).map(([key, [label]]) => option(doc, key, label))]);
  const lookIssue = h(doc, "span", { cls: "settings-row-error", attrs: { role: "alert" }, props: { hidden: true } });
  const lookReset = button(doc, "모양 기본값", () => setLook({ icon: null, color: null }), "small-button", "project-look-reset");
  const lookMark = h(doc, "span", { cls: "project-mark", attrs: { "data-role": "project-look-mark" } });
  lookMark.hidden = true;
  async function setLook(patch) {
    const id = selected;
    const version = selection;
    if (!id || disposed || !canEdit(ctrl.snapshot())) return;
    setText(lookIssue, "");
    lookIssue.hidden = true;
    const reply = await ctrl.send({ type: "ai_set_project_appearance", id, ...patch });
    if (!disposed && version === selection && !reply?.ok) {
      setText(lookIssue, reply?.error || "개인 설정을 저장하지 못했습니다.");
      lookIssue.hidden = false;
    }
  }
  iconSelect.addEventListener("change", () => setLook({ icon: iconSelect.value }));
  colorSelect.addEventListener("change", () => setLook({ color: colorSelect.value }));
  const lookRow = h(doc, "div", { cls: "row-actions", attrs: { "data-role": "project-look" } }, [lookMark,
    h(doc, "label", {}, [h(doc, "span", { text: "아이콘" }), iconSelect]),
    h(doc, "label", {}, [h(doc, "span", { text: "색상" }), colorSelect]), lookReset, lookIssue]);
  const name = h(doc, "input", { attrs: { type: "text", "aria-label": "프로젝트 이름", maxlength: String(LIMITS.project), placeholder: "프로젝트 이름", "data-role": "project-name" } });
  const instructions = h(doc, "textarea", { attrs: { rows: "5", "aria-label": "프로젝트 지침", maxlength: String(LIMITS.instructions), placeholder: "이 프로젝트의 대화에 항상 적용할 지침", "data-role": "project-instructions" } });
  const save = h(doc, "button", { cls: "primary-button", attrs: { type: "submit", "data-role": "project-save" } });
  const remove = button(doc, settings ? "삭제" : "프로젝트 삭제", (event) => {
    const id = selected;
    if (!id || !canEdit(ctrl.snapshot())) return;
    if (settings) {
      const project = ctrl.snapshot().ai.workspace.projects.find((p) => p.id === id);
      if (!project) return;
      return settings.confirmDelete(event.currentTarget || remove, project, async () => {
        if (disposed || !canEdit(ctrl.snapshot())) return false;
        const reply = await ctrl.send({ type: "ai_delete_project", id });
        if (reply?.ok && selected === id && !disposed) close();
        return reply;
      });
    }
    confirming = true;
    render(ctrl.snapshot());
  }, "small-button is-danger", "project-delete");
  const confirmText = h(doc, "p", { text: "프로젝트를 삭제할까요? 대화는 남지만 프로젝트 연결과 지침은 복구할 수 없습니다." });
  const confirmYes = button(doc, "프로젝트 삭제", () => {
    if (selected) ctrl.send({ type: "ai_delete_project", id: selected });
    selected = null; confirming = false; fill(null); render(ctrl.snapshot());
  }, "small-button is-danger", "project-delete-confirm");
  const confirmNo = button(doc, "취소", () => { confirming = false; render(ctrl.snapshot()); }, "small-button", "project-delete-cancel");
  const confirmBox = h(doc, "div", { cls: "confirm", attrs: { "data-role": "project-confirm" } }, [confirmText, h(doc, "div", { cls: "row-actions" }, [confirmNo, confirmYes])]);
  // 보관 / 다시 꺼내기: reversible, so it asks nothing. It sends the state wanted, not a toggle, so a second
  // press before the state arrives changes nothing more.
  const archive = button(doc, "", () => {
    const project = ctrl.snapshot().ai.workspace.projects.find((p) => p.id === selected) || null;
    if (project) ctrl.send({ type: "ai_archive_project", id: project.id, archived: project.archived !== true });
  }, "small-button", "project-archive");
  const archivedNote = h(doc, "p", { cls: "muted", attrs: { "data-role": "project-archived-note" }, text: "기존 대화와 지침이 보관되어 있습니다. 새 대화에 이 프로젝트를 쓰려면 다시 꺼내세요." });
  const files = projectFilesPanel(doc, ctrl, () => selected, Boolean(settings));

  // 지침 파일 가져오기: a UTF-8 file the user picks is read, previewed, and only on "지침에 반영" put into the
  // unsaved draft. Nothing is saved or sent by it, the path is never kept, and a cancel or refusal leaves the draft.
  const importInput = h(doc, "input", { attrs: { type: "file", accept: ".md,.txt,text/plain,text/markdown", "aria-label": "지침 파일", "data-role": "project-instructions-file", tabindex: "-1" } });
  importInput.hidden = true;
  const importPick = button(doc, "지침 파일 불러오기", () => importInput.click(), "small-button", "project-instructions-import");
  const importError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "project-instructions-import-error" } });
  importError.hidden = true;
  const importName = h(doc, "strong", { attrs: { "data-role": "project-instructions-preview-name" } });
  const importText = h(doc, "pre", { cls: "project-file-preview-text", attrs: { "data-role": "project-instructions-preview-text" } });
  const importApply = button(doc, "지침에 반영", () => applyImport(), "small-button", "project-instructions-apply");
  const importCancel = button(doc, "취소", () => dropImport(""), "small-button", "project-instructions-cancel");
  const importPreview = h(doc, "div", { cls: "confirm", attrs: { "data-role": "project-instructions-preview" } }, [
    h(doc, "p", { text: "아래 내용으로 현재 입력 중인 지침을 바꿀까요? 반영해도 '변경 저장'을 누르기 전에는 저장하지 않습니다." }),
    importName, importText, h(doc, "div", { cls: "row-actions" }, [importCancel, importApply]),
  ]);
  importPreview.hidden = true;
  const importRow = h(doc, "div", { cls: "row-actions" }, [importPick, importInput]);

  // A failed save leaves the draft in place. Reloading is an explicit choice.
  const conflictNote = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "project-conflict" }, text: "" });
  const conflictReload = button(doc, "작성 중인 내용 대신 최신 프로젝트 불러오기", () => reloadLatest(), "small-button", "project-reload");
  const conflictBox = h(doc, "div", { attrs: { "data-role": "project-conflict-box" } }, [conflictNote, h(doc, "div", { cls: "row-actions" }, [conflictReload])]);
  conflictBox.hidden = true;

  const folderName = h(doc, "span", { attrs: { "data-role": "project-folder-name" } });
  const folderMessage = h(doc, "p", { cls: "muted", attrs: { role: "status", "data-role": "project-folder-message" } });
  const chooseFolder = button(doc, "폴더 선택", () => changeFolder(false), "small-button", "project-folder-pick");
  const openFolder = button(doc, "탐색기에서 열기", async () => {
    const project = ctrl.snapshot().ai.workspace.projects.find(p => p.id === selected);
    if (!project?.working_folder?.name || project.archived) return;
    const view = folderViewVersion;
    const reply = await ctrl.query({ type: "ai_open_project_folder", project_id: project.id, expected: project.working_folder.revision });
    if (view === folderViewVersion) setText(folderMessage, reply?.ok ? "" : str(reply?.error, "작업 폴더를 열지 못했습니다."));
  }, "small-button", "project-folder-open");
  const clearFolder = button(doc, "연결 해제", () => changeFolder(true), "small-button", "project-folder-clear");
  const folderBox = h(doc, "div", { attrs: { "data-role": "project-folder-section" } }, [
    ...(settings ? [] : [h(doc, "h4", { text: "작업 폴더" })]), folderName,
    ...(settings ? [] : [h(doc, "p", { cls: "muted", text: "이 프로젝트의 대화에서 추가 메뉴로 폴더를 첨부할 수 있습니다." })]),
    h(doc, "div", { cls: "row-actions" }, [chooseFolder, openFolder, clearFolder]), folderMessage,
  ]);
  let choosingFolder = false;
  let folderView = null;
  let folderViewVersion = 0;
  async function changeFolder(clear) {
    const project = ctrl.snapshot().ai.workspace.projects.find(p => p.id === selected);
    if (!project || project.archived || choosingFolder) return;
    const view = folderViewVersion;
    const expected = project.working_folder?.revision || null;
    choosingFolder = true;
    setText(folderMessage, "");
    render(ctrl.snapshot());
    try {
      let folderId = null;
      if (!clear) {
        const reply = await ctrl.query({ type: "ai_pick_folder" });
        const snap = ctrl.snapshot();
        if (disposed || view !== folderViewVersion || selected !== project.id || !canEdit(snap) ||
            !offeredProjects(snap.ai.workspace).some((p) => p.id === project.id)) return;
        if (!reply?.ok) { setText(folderMessage, str(reply?.error, "폴더를 선택하지 못했습니다.")); return; }
        if (!reply.folder?.id) return;
        folderId = reply.folder.id;
      }
      const result = await ctrl.send({ type: "ai_set_project_folder", project_id: project.id, expected, folder_id: folderId });
      if (view === folderViewVersion) setText(folderMessage, result?.ok ? (clear ? "연결을 해제했습니다." : "작업 폴더를 지정했습니다.") : str(result?.error, "작업 폴더를 저장하지 못했습니다."));
    } finally {
      choosingFolder = false;
      render(ctrl.snapshot());
    }
  }

  const actions = h(doc, "div", { cls: "row-actions" }, [save, archive, remove]);
  const instructionFields = [instructions, importRow, importError, importPreview];
  const settingsFields = settings && {
    appearance: settings.field("project-appearance", [lookRow]),
    folder: settings.field("project-folder", [folderBox]),
    files: settings.field("project-files", [files.el]),
  };
  const form = h(doc, "form", { cls: "project-form", attrs: { "data-role": "project-form" } }, settings && settingsFields
    ? [h(doc, "label", {}, [h(doc, "span", { text: "이름" }), name]),
      settingsFields.appearance, settingsFields.folder, settings.field("project-instructions", instructionFields), settingsFields.files, actions, conflictBox]
    : [archivedNote, name, ...instructionFields, lookRow, actions, conflictBox, confirmBox, folderBox, files.el]);
  const el = h(doc, "div", { cls: "projects" }, settings ? [form] : [select, form]);

  let disposed = false;
  let open = !settings;
  let saving = false;
  let selection = 0;
  let selected = null; // null = new project
  let dirty = false;
  let confirming = false;
  let pending = null;
  let key = null;
  let shown = undefined;
  let base = { name: "", instructions: "" }; // what the form showed when editing began: the values a save expects
  let conflict = null;     // project whose save failed; its draft can be retried or reloaded
  let imports = 0;         // numbers the file reads: a switch, a cancel, a newer pick or a vanished project bumps it
  let imported = null;     // { project, name, text, bytes } read and waiting for "지침에 반영"
  const IMPORT = { bytes: LIMITS.instructions * 4, preview: 600 }; // 4 bytes is the most one counted character takes in UTF-8

  function importFail(text) { setText(importError, text || ""); importError.hidden = !text; }
  function dropImport(message) { imports += 1; imported = null; importFail(message); paintImport(); }
  function paintImport() {
    importPreview.hidden = !imported;
    if (imported) {
      setText(importName, `${imported.name} (${imported.bytes.toLocaleString("en-US")}바이트, ${chars(imported.text).toLocaleString("en-US")}자)`);
      const shownChars = Array.from(imported.text);
      setText(importText, shownChars.slice(0, IMPORT.preview).join("") + (shownChars.length > IMPORT.preview ? "\n…" : ""));
    }
  }
  function applyImport() {
    const c = imported;
    if (!c) return;
    if (selected !== c.project) return dropImport("프로젝트가 바뀌어 파일을 반영하지 않았습니다.");
    instructions.value = c.text;
    dirty = true;
    imports += 1;
    imported = null;
    importFail("");
    paintImport();
  }
  function reloadLatest() {
    const project = ctrl.snapshot().ai.workspace.projects.find((p) => p.id === selected) || null;
    if (!project) return;
    dropImport("");
    fill(project);
    render(ctrl.snapshot());
  }
  importInput.addEventListener("cancel", () => { imports += 1; });
  importInput.addEventListener("change", async () => {
    const file = Array.from(importInput.files || [])[0];
    try { importInput.value = ""; } catch { /* some engines refuse to reset it */ }
    if (!file) return;
    const mine = ++imports;
    const target = selected;
    imported = null;
    importFail("");
    paintImport();
    const refuse = (text) => { if (mine === imports) importFail(text); };
    const fileName = (str(file.name).split(/[\\/]/).pop() || "").trim();
    if (!canEdit(ctrl.snapshot())) return refuse("지금은 지침을 바꿀 수 없습니다.");
    if (!/\.(md|txt)$/i.test(fileName) || /^\.(md|txt)$/i.test(fileName)) return refuse(".md 또는 .txt 파일만 불러올 수 있습니다.");
    // Before a byte is read (3 bytes of room for a BOM).
    if (typeof file.size !== "number" || file.size > IMPORT.bytes + 3) return refuse(`파일이 너무 큽니다. 지침은 ${LIMITS.instructions.toLocaleString("en-US")}자까지 입력할 수 있습니다.`);
    let text;
    try {
      const bytes = await file.arrayBuffer();
      if (mine !== imports || selected !== target) return;
      text = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
    } catch (e) {
      return refuse(e instanceof TypeError ? "UTF-8 글이 아니어서 읽지 못했습니다. UTF-8로 저장한 파일을 고르세요." : "파일을 읽지 못했습니다.");
    }
    if (mine !== imports || selected !== target) return;
    text = text.replace(/\r\n?/g, "\n");
    if (text.trim() === "") return refuse("비어 있는 파일입니다.");
    if (PROJECT_FILE_BAD.test(text)) return refuse("제어 문자가 들어 있는 파일은 불러올 수 없습니다.");
    const size = new TextEncoder().encode(text).length;
    if (size > IMPORT.bytes || chars(text) > LIMITS.instructions) return refuse(`파일이 너무 큽니다. 지침은 ${LIMITS.instructions.toLocaleString("en-US")}자까지 입력할 수 있습니다.`);
    imported = { project: target, name: fileName, text, bytes: size };
    paintImport();
  });

  function fill(project) {
    name.value = project ? str(project.name) : "";
    instructions.value = project ? str(project.instructions) : "";
    base = { name: name.value, instructions: instructions.value };
    dirty = false;
    conflict = null;
    shown = project ? project.id : null;
  }
  function choose(id) {
    if (disposed) return;
    selection++;
    lookIssue.hidden = true;
    selected = id;
    open = true;
    pending = null;
    folderViewVersion++;
    confirming = false;
    dropImport("");
    files.reset();
    const project = ctrl.snapshot().ai.workspace.projects.find((p) => p.id === selected) || null;
    fill(project);
    render(ctrl.snapshot());
  }
  function close() {
    choose(null);
    open = false;
    render(ctrl.snapshot());
  }
  select.addEventListener("change", () => choose(select.value || null));
  name.addEventListener("input", () => { dirty = true; sync(); });
  instructions.addEventListener("input", () => { dirty = true; });
  function sync() { save.disabled = saving || !canEdit(ctrl.snapshot()) || name.value.trim() === ""; }
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (disposed || saving || !open || !canEdit(ctrl.snapshot())) return;
    const trimmed = name.value.trim();
    const body = instructions.value;
    if (!trimmed || chars(trimmed) > LIMITS.project || chars(body) > LIMITS.instructions) return;
    const version = selection;
    saving = true;
    sync();
    try {
      if (selected) {
        const target = selected;
        const reply = await ctrl.send({ type: "ai_update_project", id: target, name: trimmed, instructions: body, expected_name: base.name, expected_instructions: base.instructions });
        if (selected !== target || version !== selection) return;
        if (reply?.ok) {
          base = { name: trimmed, instructions: body };
          conflict = null;
          conflictBox.hidden = true;
          if (name.value.trim() === trimmed && instructions.value === body) dirty = false;
        } else {
          setText(conflictNote, reply?.error || "프로젝트를 저장하지 못했습니다. 다시 시도해 주세요.");
          conflict = target;
          render(ctrl.snapshot());
        }
      } else {
        if (!settings) {
          const ids = new Set(ctrl.snapshot().ai.workspace.projects.map((p) => p.id));
          pending = { ids, name: trimmed, instructions: body };
        }
        const creation = pending;
        const reply = await ctrl.send({ type: "ai_create_project", name: trimmed, instructions: body });
        if (disposed || version !== selection) return;
        if (reply?.ok && settings) close();
        if (!reply?.ok && pending === creation) {
          pending = null;
          settings?.onError(reply?.error || "프로젝트를 저장하지 못했습니다.");
        }
      }
    } finally {
      saving = false;
      if (!disposed) sync();
    }
  });

  function render(snap) {
    if (disposed) return;
    const w = snap.ai.workspace;
    if (pending) {
      const added = w.projects.find((p) => !pending.ids.has(p.id) && p.name === pending.name && p.instructions === pending.instructions);
      if (added) { selected = added.id; fill(added); pending = null; }
    }
    if (selected && !w.projects.some((p) => p.id === selected)) {
      selected = null;
      open = !settings;
      fill(null);
      files.reset();
    }
    if (imported && imported.project !== selected) dropImport("");
    conflictBox.hidden = !(conflict && conflict === selected);
    // Put-away projects stay here, after the others and marked, so they can be taken back out.
    const listed = [...w.projects.filter((p) => p.archived !== true), ...w.projects.filter((p) => p.archived === true)];
    const k = JSON.stringify(listed.map((p) => [p.id, str(p.name), p.archived === true]));
    if (k !== key) {
      reconcile(select, [option(doc, "", "새 프로젝트"), ...listed.map((p) => option(doc, p.id, projectLabel(p)))]);
      key = k;
    }
    select.value = selected || "";
    select.disabled = !w.ready;
    const project = w.projects.find((p) => p.id === selected) || null;
    if (project && !dirty && (name.value !== project.name || instructions.value !== project.instructions)) fill(project);
    if (settingsFields) {
      el.hidden = !open;
      settingsFields.appearance.hidden = settingsFields.folder.hidden = settingsFields.files.hidden = !project;
    }
    const editable = canEdit(snap);
    name.disabled = !editable;
    instructions.disabled = !editable;
    importPick.disabled = !editable;
    importApply.disabled = !editable;
    // The look is of a project that exists; the selects always show what the core holds.
    const look = projectLook(project) || { icon: "", color: "" };
    if (iconSelect.value !== look.icon) iconSelect.value = look.icon;
    if (colorSelect.value !== look.color) colorSelect.value = look.color;
    iconSelect.disabled = colorSelect.disabled = lookReset.disabled = !editable || !project;
    lookRow.hidden = !project;
    paintProjectMark(doc, lookMark, project);
    setText(save, selected ? "변경 저장" : "프로젝트 만들기");
    sync();
    remove.hidden = !selected;
    remove.disabled = !editable;
    const putAway = !!project && project.archived === true;
    archive.hidden = !project;
    archive.disabled = !w.ready;
    setText(archive, putAway ? (settings ? "복원" : "다시 꺼내기") : "보관");
    archivedNote.hidden = !putAway;
    if (folderView !== selected) { folderView = selected; folderViewVersion++; setText(folderMessage, ""); }
    folderBox.hidden = !project;
    setText(folderName, project?.working_folder?.name || "지정한 폴더가 없습니다.");
    chooseFolder.disabled = clearFolder.disabled = !editable || putAway || choosingFolder;
    openFolder.disabled = putAway || choosingFolder;
    openFolder.hidden = clearFolder.hidden = !project?.working_folder?.name;
    files.render(snap, project, editable);
    if (!selected) confirming = false;
    confirmBox.hidden = !confirming;
    confirmYes.disabled = !editable;
  }
  return { el, render, choose, focusName: () => name.focus(), get selected() { return selected; }, dispose() {
    disposed = true;
    folderViewVersion++;
    selected = null;
    files.reset();
    dropImport("");
  } };
}

export { PROJECT_COLORS, PROJECT_ICONS, offeredProjects, paintProjectMark, projectLabel, projectLook, projects };
