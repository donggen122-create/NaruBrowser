import { button, h, reconcile, setText } from "./dom.js";
import { chars, str } from "./shared.js";
import { SKILL, SKILL_ORIGINS, parseSkillImport, skillNameProblem } from "./skills-state.js";

// ---- skills (settings "스킬" section) -------------------------------------------------

const skillFileName = (name) => `naru-skill-${String(name).replace(/[^A-Za-z0-9가-힣-]+/g, "_").slice(0, 40) || "skill"}.json`;
const skillExport = (skill) => ({ name: skill.name, title: skill.title, description: skill.description, instructions: skill.instructions, argument_hint: skill.argument_hint });

function skillsView(doc, ctrl, opts = {}) {
  const win = opts.win || globalThis;
  let mode = null; // null | { kind: "create" } | { kind: "edit", name }
  let importOpen = false;
  let confirming = null; // skill name awaiting delete confirmation
  let saving = false;
  let previewed = null;

  const show = (target, text) => { setText(target, text || ""); target.hidden = !text; };
  const stateError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "skills-error" } });
  const message = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "skills-message" } });
  const info = h(doc, "p", { cls: "notice", attrs: { role: "status", "data-role": "skills-info" } });
  const result = h(doc, "div", { cls: "notice", attrs: { role: "status", "data-role": "skills-import-result" } });
  const resultText = h(doc, "p", { cls: "skill-result-text", attrs: { "data-role": "skills-import-summary" } });
  const resultRefused = h(doc, "ul", { cls: "skill-refused", attrs: { "data-role": "skills-import-refused" } });
  result.appendChild(resultText);
  result.appendChild(resultRefused);
  for (const el of [stateError, message, info, result]) el.hidden = true;

  async function run(command, target = message) {
    const reply = await ctrl.send(command);
    show(target, reply.ok ? "" : str(reply.error, "처리하지 못했습니다."));
    if (reply.ok) show(message, "");
    render(ctrl.snapshot());
    return reply;
  }

  function download(name, value) {
    const BlobCtor = win.Blob || globalThis.Blob;
    const urlApi = win.URL || globalThis.URL;
    try {
      const blob = new BlobCtor([JSON.stringify(value, null, 2) + "\n"], { type: "application/json;charset=utf-8" });
      const url = urlApi.createObjectURL(blob);
      const anchor = h(doc, "a", { attrs: { href: url, download: name, rel: "noopener" } });
      anchor.click();
      const release = () => { try { urlApi.revokeObjectURL(url); } catch { /* already gone */ } };
      if (typeof win.setTimeout === "function") win.setTimeout(release, 1000); else release();
      return true;
    } catch (error) {
      show(message, `내보내지 못했습니다: ${str(error && error.message)}`);
      return false;
    }
  }

  // ---- create / edit form ----
  const counter = (role) => h(doc, "span", { cls: "muted skill-count", attrs: { "data-role": role } });
  const textInput = (role, label, max, placeholder) => h(doc, "input", { attrs: { type: "text", "aria-label": label, "data-role": role, ...(max ? { maxlength: String(max) } : {}), ...(placeholder ? { placeholder } : {}) } });
  const fName = textInput("skill-form-name", "스킬 이름", SKILL.name, "예: 번역-영어");
  const fTitle = textInput("skill-form-title", "스킬 제목", SKILL.title, "목록에 보일 이름");
  const fDescription = textInput("skill-form-description", "스킬 설명", SKILL.description, "한 줄 설명");
  const fHint = textInput("skill-form-hint", "인수 힌트", SKILL.hint, "예: [언어]");
  const fInstructions = h(doc, "textarea", { cls: "memory-input skill-instructions", attrs: { rows: "8", maxlength: String(SKILL.instructions), "aria-label": "AI에게 줄 지시", "data-role": "skill-form-instructions", placeholder: "AI에게 줄 지시를 적어 주세요" } });
  const cName = counter("skill-form-name-count");
  const cTitle = counter("skill-form-title-count");
  const cDescription = counter("skill-form-description-count");
  const cHint = counter("skill-form-hint-count");
  const cInstructions = counter("skill-form-instructions-count");
  const nameError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "skill-form-name-error" } });
  const formError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "skill-form-error" } });
  nameError.hidden = true;
  formError.hidden = true;
  const formTitle = h(doc, "h3", { cls: "skill-form-title", attrs: { "data-role": "skill-form-heading" } });
  const field = (label, control, count, extra) => h(doc, "label", { cls: "skill-field" }, [h(doc, "span", { text: label }), control, ...(extra ? [extra] : []), count]);
  const save = button(doc, "저장", () => submit(), "small-button", "skill-form-save");
  const cancel = button(doc, "취소", () => { mode = null; show(formError, ""); render(ctrl.snapshot()); }, "small-button", "skill-form-cancel");
  const form = h(doc, "div", { cls: "skill-form", attrs: { "data-role": "skill-form" } }, [
    formTitle,
    field("이름 (/로 부를 이름)", fName, cName, nameError), field("제목", fTitle, cTitle), field("설명", fDescription, cDescription),
    field("인수 힌트", fHint, cHint), field("지시", fInstructions, cInstructions),
    formError, h(doc, "div", { cls: "row-actions" }, [cancel, save]),
  ]);
  form.hidden = true;

  const values = () => ({
    name: fName.value.trim(), title: fTitle.value.trim(), description: fDescription.value.trim(),
    instructions: fInstructions.value.trim(), argument_hint: fHint.value.trim(),
  });
  function problem(v) {
    const name = skillNameProblem(v.name);
    if (name) return name;
    if (v.title === "") return "제목을 입력해 주세요.";
    if (chars(v.title) > SKILL.title) return `제목은 ${SKILL.title}자까지 쓸 수 있습니다.`;
    if (chars(v.description) > SKILL.description) return `설명은 ${SKILL.description}자까지 쓸 수 있습니다.`;
    if (chars(v.argument_hint) > SKILL.hint) return `인수 힌트는 ${SKILL.hint}자까지 쓸 수 있습니다.`;
    if (v.instructions === "") return "지시를 입력해 주세요.";
    if (chars(v.instructions) > SKILL.instructions) return `지시는 ${SKILL.instructions.toLocaleString("en-US")}자까지 쓸 수 있습니다.`;
    return "";
  }
  function syncForm() {
    const v = values();
    setText(cName, `${chars(fName.value)} / ${SKILL.name}`);
    setText(cTitle, `${chars(fTitle.value)} / ${SKILL.title}`);
    setText(cDescription, `${chars(fDescription.value)} / ${SKILL.description}`);
    setText(cHint, `${chars(fHint.value)} / ${SKILL.hint}`);
    setText(cInstructions, `${chars(fInstructions.value)} / ${SKILL.instructions.toLocaleString("en-US")}`);
    const bad = v.name === "" ? "" : skillNameProblem(v.name);
    show(nameError, bad);
    save.disabled = saving || problem(v) !== "";
  }
  for (const control of [fName, fTitle, fDescription, fHint, fInstructions]) control.addEventListener("input", () => { show(formError, ""); syncForm(); });
  async function submit() {
    if (saving || !mode) return;
    const v = values();
    const bad = problem(v);
    if (bad) { show(formError, bad); return; }
    const command = mode.kind === "create"
      ? { type: "ai_skill_create", ...v }
      : { type: "ai_skill_update", name: mode.name, ...(v.name !== mode.name ? { new_name: v.name } : {}), title: v.title, description: v.description, instructions: v.instructions, argument_hint: v.argument_hint };
    saving = true;
    syncForm();
    let reply;
    try { reply = await ctrl.send(command); } finally { saving = false; }
    if (reply && reply.ok) { mode = null; show(formError, ""); show(message, ""); show(info, "스킬을 저장했습니다."); render(ctrl.snapshot()); }
    else { show(formError, str(reply && reply.error, "처리하지 못했습니다.")); syncForm(); }
  }
  function openForm(next, skill) {
    mode = next;
    fName.value = skill ? skill.name : "";
    fTitle.value = skill ? skill.title : "";
    fDescription.value = skill ? skill.description : "";
    fHint.value = skill ? skill.argument_hint : "";
    fInstructions.value = skill ? skill.instructions : "";
    formTitle.textContent = next.kind === "create" ? "새 스킬 만들기" : `스킬 고치기: /${next.name}`;
    show(formError, "");
    show(info, "");
    importOpen = false;
    render(ctrl.snapshot());
    fName.focus();
  }

  // ---- list rows ----
  const list = h(doc, "ul", { cls: "skill-list", attrs: { "data-role": "skills-list" } });
  const empty = h(doc, "p", { cls: "muted", text: "스킬이 없습니다.", attrs: { "data-role": "skills-empty" } });
  const entries = new Map();
  function makeEntry(skill) {
    const entry = { skill };
    entry.title = h(doc, "strong", { cls: "skill-title", attrs: { "data-role": "skill-title", dir: "auto" } });
    entry.name = h(doc, "span", { cls: "skill-name", attrs: { "data-role": "skill-name", dir: "auto" } });
    entry.origin = h(doc, "span", { cls: "skill-origin", attrs: { "data-role": "skill-origin" } });
    entry.hint = h(doc, "span", { cls: "muted skill-hint", attrs: { "data-role": "skill-hint", dir: "auto" } });
    entry.description = h(doc, "p", { cls: "skill-description", attrs: { "data-role": "skill-description", dir: "auto" } });
    entry.toggle = h(doc, "input", { attrs: { type: "checkbox", "aria-label": "이 스킬 사용", "data-role": "skill-enable" } });
    entry.toggle.addEventListener("change", () => { show(info, ""); run({ type: "ai_skill_enable", name: entry.skill.name, enabled: entry.toggle.checked }); });
    entry.edit = button(doc, "고치기", () => openForm({ kind: "edit", name: entry.skill.name }, entry.skill), "small-button", "skill-edit");
    entry.duplicate = button(doc, "복제", async () => { show(info, ""); const reply = await run({ type: "ai_skill_duplicate", name: entry.skill.name }); if (reply.ok) show(info, "복제했습니다."); }, "small-button", "skill-duplicate");
    entry.export = button(doc, "내보내기", () => {
      show(message, "");
      if (download(skillFileName(entry.skill.name), skillExport(entry.skill))) show(info, `/${entry.skill.name} 스킬을 내보냈습니다.`);
    }, "small-button", "skill-export");
    entry.remove = button(doc, "지우기", () => { confirming = entry.skill.name; render(ctrl.snapshot()); }, "small-button is-danger", "skill-delete");
    entry.confirmText = h(doc, "p");
    entry.confirmNo = button(doc, "취소", () => { confirming = null; render(ctrl.snapshot()); }, "small-button", "skill-delete-cancel");
    entry.confirmYes = button(doc, "지우기", async () => { const name = entry.skill.name; confirming = null; await run({ type: "ai_skill_delete", name }); }, "small-button is-danger", "skill-delete-confirm");
    entry.confirm = h(doc, "div", { cls: "confirm", attrs: { "data-role": "skill-delete-box" } }, [entry.confirmText, h(doc, "div", { cls: "row-actions" }, [entry.confirmNo, entry.confirmYes])]);
    entry.actions = h(doc, "div", { cls: "row-actions" }, [h(doc, "label", { cls: "memory-enable-line" }, [entry.toggle, h(doc, "span", { text: "사용" })]), entry.edit, entry.duplicate, entry.export, entry.remove]);
    entry.head = h(doc, "div", { cls: "skill-head" }, [entry.title, entry.name, entry.origin, entry.hint]);
    entry.row = h(doc, "li", { cls: "skill-row" }, [entry.head, entry.description, entry.actions, entry.confirm]);
    return entry;
  }
  function paintEntry(entry, skill) {
    entry.skill = skill;
    setText(entry.title, skill.title || skill.name);
    setText(entry.name, `/${skill.name}`);
    setText(entry.origin, SKILL_ORIGINS[skill.origin]);
    setText(entry.hint, skill.argument_hint);
    entry.hint.hidden = skill.argument_hint === "";
    setText(entry.description, skill.description);
    entry.description.hidden = skill.description === "";
    entry.toggle.checked = skill.enabled;
    entry.row.setAttribute("data-name", skill.name);
    entry.row.setAttribute("data-enabled", String(skill.enabled));
    entry.row.setAttribute("data-origin", skill.origin);
    const builtin = skill.origin === "builtin";
    entry.edit.hidden = builtin;
    entry.export.hidden = builtin;
    entry.remove.hidden = builtin || confirming === skill.name;
    entry.confirm.hidden = builtin || confirming !== skill.name;
    setText(entry.confirmText, `「${skill.title || skill.name}」 스킬을 지웁니다. 되돌릴 수 없습니다.`);
  }

  // ---- import ----
  const importInput = h(doc, "textarea", { cls: "memory-input", attrs: { rows: "6", "aria-label": "가져올 스킬 JSON", placeholder: "{\"name\": \"...\", \"title\": \"...\", \"instructions\": \"...\"}", "data-role": "skills-import-text" } });
  const fileInput = h(doc, "input", { attrs: { type: "file", accept: ".json,application/json", "aria-label": "가져올 스킬 파일", "data-role": "skills-import-file", tabindex: "-1" } });
  fileInput.hidden = true;
  const filePick = button(doc, "파일 고르기", () => fileInput.click(), "small-button", "skills-import-pick");
  const importError = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert", "data-role": "skills-import-error" } });
  importError.hidden = true;
  const previewNote = h(doc, "p", { cls: "muted", attrs: { "data-role": "skills-import-preview-note" } });
  const previewList = h(doc, "ul", { cls: "skill-preview", attrs: { "data-role": "skills-import-preview" } });
  const importSend = button(doc, "가져오기 확인", async () => {
    if (!previewed || previewed.error) return;
    const raw = importInput.value;
    show(info, "");
    const reply = await ctrl.send({ type: "ai_skill_import", json: raw });
    show(importError, reply.ok ? "" : str(reply.error, "처리하지 못했습니다."));
    if (reply.ok) { importInput.value = ""; importOpen = false; syncImport(); }
    render(ctrl.snapshot());
  }, "small-button", "skills-import-send");
  const importCancel = button(doc, "취소", () => { importOpen = false; importInput.value = ""; syncImport(); show(importError, ""); render(ctrl.snapshot()); }, "small-button", "skills-import-cancel");
  const importBox = h(doc, "div", { cls: "memory-import", attrs: { "data-role": "skills-import" } }, [
    h(doc, "p", { cls: "muted", text: "스킬 JSON(하나 또는 배열)을 붙여 넣거나 파일을 고르세요. 가져온 스킬은 꺼진 상태로 들어오니 읽어 본 뒤에 켜세요." }),
    h(doc, "div", { cls: "row-actions" }, [filePick, fileInput]), importInput, previewNote, previewList, importError,
    h(doc, "div", { cls: "row-actions" }, [importCancel, importSend]),
  ]);
  importBox.hidden = true;
  function syncImport() {
    const text = importInput.value;
    previewed = text.trim() === "" ? null : parseSkillImport(text);
    if (!previewed) {
      setText(previewNote, "");
      reconcile(previewList, []);
    } else if (previewed.error) {
      setText(previewNote, previewed.error);
      reconcile(previewList, []);
    } else {
      const extra = previewed.invalid ? ` 읽을 수 없는 항목 ${previewed.invalid}개는 건너뜁니다.` : "";
      setText(previewNote, `스킬 ${previewed.entries.length}개를 가져옵니다.${extra}`);
      const rows = previewed.entries.slice(0, SKILL.previewRows).map((entry) => h(doc, "li", { attrs: { "data-role": "skills-import-preview-item" } }, [
        h(doc, "span", { cls: "skill-name", text: `/${entry.name}` }), h(doc, "span", { text: ` ${entry.title}` }),
      ]));
      if (previewed.entries.length > SKILL.previewRows) rows.push(h(doc, "li", { cls: "muted", text: `외 ${previewed.entries.length - SKILL.previewRows}개` }));
      reconcile(previewList, rows);
    }
    previewNote.hidden = previewed === null;
    previewList.hidden = !previewed || !!previewed.error;
    importSend.disabled = !previewed || !!previewed.error;
  }
  importInput.addEventListener("input", () => { show(importError, ""); syncImport(); });
  fileInput.addEventListener("change", async () => {
    const file = Array.from(fileInput.files || [])[0];
    try { fileInput.value = ""; } catch { /* some engines refuse to reset it */ }
    if (!file) return;
    if (typeof file.size === "number" && file.size > SKILL.importBytes) { importInput.value = ""; syncImport(); show(importError, `파일이 너무 큽니다. ${SKILL.importBytes / 1024}KB까지 가져올 수 있습니다.`); return; }
    try {
      importInput.value = await file.text();
      show(importError, "");
    } catch {
      importInput.value = "";
      show(importError, "파일을 읽지 못했습니다.");
    }
    syncImport();
  });
  syncImport();

  // ---- toolbar ----
  const createButton = button(doc, "새 스킬 만들기", () => openForm({ kind: "create" }, null), "small-button", "skill-create");
  const importButton = button(doc, "가져오기", () => { importOpen = !importOpen; mode = null; render(ctrl.snapshot()); }, "small-button", "skills-import-open");
  const exportAll = button(doc, "전부 내보내기", () => {
    const mine = ctrl.snapshot().ai.skills.items.filter((skill) => skill.origin !== "builtin");
    show(message, "");
    if (!mine.length) { show(info, "내보낼 개인 스킬이 없습니다. 내장 스킬은 내보내지 않습니다."); return; }
    if (download("naru-skills.json", mine.map(skillExport))) show(info, `스킬 ${mine.length}개를 naru-skills.json 파일로 내보냈습니다.`);
  }, "small-button", "skills-export-all");
  const tools = h(doc, "div", { cls: "row-actions" }, [createButton, importButton, exportAll]);

  const el = h(doc, "div", { cls: "skills-section" }, [stateError, message, tools, info, result, form, importBox, empty, list]);

  function render(snap) {
    const skills = snap.ai.skills;
    show(stateError, skills.error);
    const names = new Set(skills.items.map((item) => item.name));
    for (const name of [...entries.keys()]) if (!names.has(name)) entries.delete(name);
    if (confirming !== null && !names.has(confirming)) confirming = null;
    if (mode && mode.kind === "edit" && !names.has(mode.name)) mode = null;
    const rows = skills.items.map((skill) => {
      let entry = entries.get(skill.name);
      if (!entry) { entry = makeEntry(skill); entries.set(skill.name, entry); }
      paintEntry(entry, skill);
      return entry.row;
    });
    reconcile(list, rows);
    empty.hidden = rows.length > 0;
    form.hidden = mode === null;
    importBox.hidden = !importOpen;
    exportAll.disabled = !skills.items.some((skill) => skill.origin !== "builtin");
    const r = skills.import;
    result.hidden = !r;
    if (r) {
      setText(resultText, `가져온 스킬 ${r.imported}개, 건너뜀 ${r.skipped}개.${r.imported > 0 ? " 가져온 스킬은 꺼져 있으니 읽어 본 뒤에 켜세요." : ""}`);
      reconcile(resultRefused, r.refused.map((reason) => h(doc, "li", { text: reason, attrs: { "data-role": "skills-import-refusal" } })));
    }
    if (mode) syncForm();
  }
  return { el, render };
}

export { skillsView };
