// The skills part of the settings page for the new agent runtime (docs/CEF_R7_SKILLS.md 4, "설정 화면").
//
//   const part = NaruSkillsPage.create(doc, ctrl, { applies: (ai) => boolean });
//   part.el, part.render(snap) (compatibility view), part.setShown(bool) (the section is on screen)
//   The settings shell passes settings: true, ui, signal, own and setWide.
//
// The list comes from ai_skills_list when the section is shown, after every change and when the page becomes visible
// again. Everything that is read from a skill file (name, description, icon, keywords, files, the SKILL.md text) is
// untrusted: it reaches the DOM as text nodes, or through the Markdown renderer, never as markup, a class or an address.
// Works as a classic script (global NaruSkillsPage) and as a CommonJS module (node tests).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  const icons = () => r.NaruIcons || (typeof require === "function" ? require("./ui-icons.js") : null);
  const markdown = () => r.NaruMarkdown || (typeof require === "function" ? require("./markdown.js") : null);

  const TEXT = {
    intro: "작업 방법을 적어 둔 문서입니다. 메시지나 사이트가 맞으면 AI가 필요한 스킬을 읽고 따릅니다.",
    failed: "처리하지 못했습니다.",
    folderFailed: "폴더 고르기 창을 열지 못했습니다.",
    noneYet: "아직 만든 스킬이 없습니다.",
    singleFile: "파일 하나로 된 스킬이라 여기서는 읽기만 할 수 있습니다.",
    truncated: "파일이 많아 일부만 보입니다.",
    scopeLabel: "보기",
    account: "내 계정",
    projectNone: "이 프로젝트에는 스킬이 없습니다.",
    projectNote: "프로젝트 스킬은 여기서 읽기만 할 수 있습니다.",
    projectGone: "프로젝트를 찾을 수 없습니다.",
  };
  const GROUPS = [["user", "내 스킬"], ["builtin", "내장 스킬"], ["internal", "시스템"]];

  const str = (value, fallback = "") => (typeof value === "string" ? value : fallback);
  const isObj = (value) => !!value && typeof value === "object" && !Array.isArray(value);
  const strings = (value) => (Array.isArray(value) ? value.filter((item) => typeof item === "string" && item !== "") : []);

  function h(doc, tag, spec = {}, kids = []) {
    const el = doc.createElement(tag);
    if (spec.cls) el.className = spec.cls;
    if (spec.text !== undefined) el.textContent = spec.text;
    for (const [name, value] of Object.entries(spec.attrs || {})) el.setAttribute(name, value);
    for (const kid of kids) el.appendChild(kid);
    return el;
  }
  const role = (name, extra = {}) => ({ "data-role": name, ...extra });
  function clear(el) { while (el.children.length) el.removeChild(el.children[el.children.length - 1]); }
  const inside = (parent, node) => { for (let cur = node; cur; cur = cur.parentNode || cur.parent) if (cur === parent) return true; return false; };

  // ---- pure helpers (exported for the tests) ----

  // The icon field is text from a file anybody may have written: an emoji of at most two code points, else nothing.
  function iconText(value) {
    const text = str(value).trim();
    const count = Array.from(text).length;
    return count >= 1 && count <= 2 ? text : "";
  }

  // Keywords: split at line ends and commas. Websites: one per line.
  const dedupe = (list) => list.filter((item, index) => list.indexOf(item) === index);
  const parseKeywords = (text) => dedupe(str(text).split(/[\r\n,]+/).map((part) => part.trim()).filter(Boolean));
  const parseWebsites = (text) => dedupe(str(text).split(/\r?\n/).map((part) => part.trim()).filter(Boolean));
  const activationSummary = (keywords, websites) => (keywords.length || websites.length ? `키워드 ${keywords.length}개 · 웹사이트 ${websites.length}개` : "수동 전용");

  function normalizeSkill(raw) {
    if (!isObj(raw) || !str(raw.name) || !str(raw.path)) return null;
    return {
      name: raw.name, description: str(raw.description), icon: typeof raw.icon === "string" ? raw.icon : null,
      enabled: raw.enabled !== false, source: raw.source === "builtin" || raw.source === "project" ? raw.source : "user", internal: raw.internal === true,
      single_file: raw.single_file === true, overrides: raw.overrides === "builtin" ? "builtin" : null,
      keywords: strings(raw.keywords), websites: strings(raw.websites), path: raw.path, folder: str(raw.folder),
    };
  }
  const groupOf = (skill) => (skill.source === "project" ? "project" : skill.internal ? "internal" : skill.source === "builtin" ? "builtin" : "user");
  const normalizeProjects = (list) => (Array.isArray(list) ? list : []).filter((p) => isObj(p) && str(p.id)).map((p) => ({ id: p.id, name: str(p.name) || p.id }));
  const baseName = (path) => str(path).replace(/\\/g, "/").split("/").filter(Boolean).pop() || "";

  // Paths of the file list ("/"-separated) as a flat, indented tree: folders first at each level.
  function fileTree(files) {
    const paths = (Array.isArray(files) ? files : []).filter((f) => isObj(f) && str(f.path)).map((f) => ({ path: f.path.replace(/\\/g, "/"), bytes: typeof f.bytes === "number" ? f.bytes : null }));
    const rows = [];
    const seen = new Set();
    const split = paths.map((f) => ({ ...f, parts: f.path.split("/").filter(Boolean) })).filter((f) => f.parts.length);
    const order = (a, b) => {
      for (let i = 0; i < Math.min(a.parts.length, b.parts.length); i += 1) {
        if (a.parts[i] === b.parts[i]) continue;
        const aDir = i < a.parts.length - 1;
        const bDir = i < b.parts.length - 1;
        if (aDir !== bDir) return aDir ? -1 : 1;
        return a.parts[i] < b.parts[i] ? -1 : 1;
      }
      return a.parts.length - b.parts.length;
    };
    split.sort(order);
    for (const f of split) {
      for (let depth = 0; depth < f.parts.length - 1; depth += 1) {
        const dir = f.parts.slice(0, depth + 1).join("/");
        if (!seen.has(dir)) { seen.add(dir); rows.push({ path: dir, name: f.parts[depth], depth, dir: true, bytes: null }); }
      }
      rows.push({ path: f.path, name: f.parts[f.parts.length - 1], depth: f.parts.length - 1, dir: false, bytes: f.bytes });
    }
    return rows;
  }
  const sizeText = (bytes) => (bytes === null ? "" : bytes < 1024 ? `${bytes} B` : bytes < 1048576 ? `${(bytes / 1024).toFixed(1)} KB` : `${(bytes / 1048576).toFixed(1)} MB`);

  // ---- the view ----

  /** @param {{ applies?: (ai: any) => boolean, settings?: boolean, ui?: typeof import("./settings-ui.js"), signal?: AbortSignal, own?: (cleanup: () => void) => void, setWide?: (wide: boolean) => void }} opts */
  function create(doc, ctrl, opts = {}) {
    const settings = opts.settings === true;
    const ui = opts.ui || r.NaruSettingsUI;
    const rowTarget = (id) => settings ? { id: `settings-row-${id}`, "data-testid": `settings-${id}`, tabindex: "-1" } : {};
    const stopped = () => opts.signal?.aborted === true;
    const applies = typeof opts.applies === "function" ? opts.applies : () => true;
    let applied = settings;
    let shown = false;
    let wasActive = false;
    let busy = false;
    let skills = [];
    let loaded = false;
    let view = "list"; // "list" | "detail" | "form"
    let detail = null; // { skill, text, body, files, truncated, loading }
    let form = null; // { mode: "create" | "edit", skill, name, description, keywords, websites, instructions }
    let confirming = null; // the skill awaiting the delete confirmation
    let menu = null; // "new" or the path of the row whose menu is open
    let seq = 0;
    let scope = ""; // "" = the account's skills; else the id of a registered project (read-only)
    let projects = [];
    let controls = []; // the controls of the current drawing: disabled while a command runs
    let menuEls = [];
    let modal = null;

    const el = h(doc, "div", { cls: "skills-page", attrs: role("skills-page") });
    const intro = h(doc, "p", { cls: "muted", text: TEXT.intro, attrs: role("skills-intro") });
    const noticeEl = h(doc, "p", { cls: "notice", attrs: role("skills-notice", { role: "status" }) });
    const content = h(doc, "div", { cls: "skills-content", attrs: role("skills-content") });
    noticeEl.hidden = true;
    el.hidden = !settings;
    if (!settings) el.appendChild(intro);
    el.appendChild(noticeEl);
    el.appendChild(content);

    const query = (command) => (typeof ctrl.query === "function" ? ctrl.query(command) : ctrl.send(command));
    async function call(command) {
      if (stopped() || (settings && !shown)) return { ok: false, error: "" };
      let reply;
      try { reply = await query(command); } catch { reply = null; }
      return isObj(reply) ? reply : { ok: false, error: "" };
    }
    const refusal = (reply) => str(reply && reply.error) || TEXT.failed;

    function setNotice(text, tone = "info") {
      if (stopped()) return;
      noticeEl.textContent = text;
      noticeEl.className = "notice" + (tone === "error" ? " is-error" : "");
      noticeEl.setAttribute("data-tone", tone);
      noticeEl.setAttribute("role", tone === "error" ? "alert" : "status");
      noticeEl.hidden = !text;
    }
    function paintBusy() { for (const control of controls) control.disabled = busy || control.getAttribute("data-locked") === "1"; }
    // One command at a time: a press while another runs does nothing.
    async function run(task) {
      if (busy || stopped() || (settings && !shown)) return;
      busy = true; paintBusy();
      try { return await task(); } finally { busy = false; if (!stopped()) paintBusy(); }
    }

    function button(label, name, onClick, cls = "small-button", extra = {}) {
      const b = h(doc, "button", { cls, text: label, attrs: role(name, { type: "button", ...extra }) });
      b.addEventListener("click", (event) => {
        if (stopped() || b.disabled) return;
        if (event && event.stopPropagation) event.stopPropagation();
        onClick(event);
      });
      controls.push(b);
      return b;
    }

    // ---- the project scope ----

    // Switching drops the list and the detail at once; an answer still on its way is ignored (seq, scope).
    function applyScope(id) {
      scope = id; ++seq;
      skills = []; loaded = false; detail = null; form = null; confirming = null; menu = null; view = "list";
      setNotice("");
      draw();
      if (shown && applied) refresh();
    }
    function setScope(next) {
      if (busy || stopped() || (settings && !shown)) return;
      const id = projects.some((p) => p.id === next) ? next : "";
      if (id !== scope) applyScope(id);
    }
    function scopeEl() {
      const select = h(doc, "select", { cls: "skills-input", attrs: role("skills-scope-select", { "aria-label": TEXT.scopeLabel }) });
      for (const [id, name] of [["", TEXT.account], ...projects.map((p) => [p.id, p.name])]) select.appendChild(h(doc, "option", { text: name, attrs: { value: id } }));
      select.value = scope;
      select.addEventListener("change", () => setScope(select.value));
      controls.push(select);
      return h(doc, "label", { cls: "skills-field", attrs: role("skills-scope") }, [h(doc, "span", { cls: "skills-field-label", text: TEXT.scopeLabel }), select]);
    }

    // ---- the list ----

    async function refresh() {
      if (stopped()) return false;
      const mine = ++seq;
      const asked = scope;
      const reply = await call(asked ? { type: "ai_skills_list", project_id: asked } : { type: "ai_skills_list" });
      if (stopped() || mine !== seq || asked !== scope) return false;
      if (!reply.ok) { setNotice(refusal(reply), "error"); return false; }
      skills = (Array.isArray(reply.skills) ? reply.skills : []).map(normalizeSkill).filter(Boolean);
      loaded = true;
      // The skill of an open detail follows the list; one that is gone closes it.
      if (view === "detail" && detail) {
        const next = skills.find((s) => s.path === detail.skill.path);
        if (next) detail.skill = next; else { view = "list"; detail = null; confirming = null; }
      }
      if (view !== "form") draw(); // an open form keeps its focus and its text
      return true;
    }
    const find = (path) => skills.find((s) => s.path === path) || null;

    function iconEl(skill) {
      const text = iconText(skill.icon);
      if (text) return h(doc, "span", { cls: "skills-icon", text, attrs: role("skills-icon", { "aria-hidden": "true" }) });
      const wrap = h(doc, "span", { cls: "skills-icon is-default", attrs: role("skills-icon", { "aria-hidden": "true" }) });
      const lib = icons();
      if (lib) wrap.appendChild(lib.icon(doc, "sparkle", { size: 16 }));
      return wrap;
    }
    const badge = (text, name) => h(doc, "span", { cls: "ui-badge", text, attrs: role(name) });

    function menuButton(key, name, label, glyph) {
      const open = menu === key;
      const b = h(doc, "button", { cls: "skills-menu-button", attrs: role(name, { type: "button", "aria-haspopup": "menu", "aria-expanded": String(open), "aria-label": label }) });
      if (glyph) { const lib = icons(); if (lib) b.appendChild(lib.icon(doc, glyph, { size: 16 })); else b.textContent = "…"; }
      b.addEventListener("click", (event) => { if (event && event.stopPropagation) event.stopPropagation(); menu = menu === key ? null : key; draw(); });
      controls.push(b);
      return b;
    }
    function menuPanel(name, items) {
      const panel = h(doc, "div", { cls: "skills-menu", attrs: role(name, { role: "menu" }) }, items);
      panel.addEventListener("click", (event) => { if (event && event.stopPropagation) event.stopPropagation(); });
      return panel;
    }

    function rowEl(skill) {
      const open = h(doc, "button", { cls: "skills-open", attrs: role("skills-open", { type: "button" }) }, [
        iconEl(skill),
        h(doc, "span", { cls: "skills-text" }, [
          h(doc, "span", { cls: "skills-line" }, [
            h(doc, "span", { cls: "skills-name", text: skill.name, attrs: role("skills-name") }),
            ...(skill.enabled ? [] : [badge("꺼짐", "skills-off")]),
            ...(skill.overrides === "builtin" ? [badge("덮어씀", "skills-overrides")] : []),
          ]),
          ...(!settings || skill.description ? [h(doc, "span", { cls: "skills-desc", text: skill.description, attrs: role("skills-desc") })] : []),
        ]),
      ]);
      open.addEventListener("click", () => openDetail(skill));
      controls.push(open);
      const kids = [open];
      if (!settings && skill.source === "user" && !skill.internal && !skill.single_file) {
        const panel = menuPanel("skills-row-menu", [button("지우기", "skills-row-delete", () => { menu = null; confirming = skill; draw(); }, "skills-menu-item is-danger")]);
        panel.hidden = menu !== skill.path;
        const trigger = menuButton(skill.path, "skills-row-menu-button", `${skill.name} 메뉴`, "dots");
        menuEls.push(trigger, panel);
        kids.push(trigger, panel);
      }
      const row = h(doc, "li", { cls: "skills-row ui-row ui-row-static" + (skill.enabled ? "" : " is-off"), attrs: role("skills-row", { "data-name": skill.name, "data-path": skill.path, "data-enabled": String(skill.enabled) }) }, kids);
      return row;
    }

    function confirmEl() {
      const skill = confirming;
      return h(doc, "div", { cls: "skills-confirm", attrs: role("skills-confirm", { role: "alertdialog" }) }, [
        h(doc, "p", { cls: "skills-confirm-title", text: `${skill.name}을(를) 지울까요?`, attrs: role("skills-confirm-title") }),
        h(doc, "p", { cls: "muted", text: "스킬과 그 파일을 지웁니다.", attrs: role("skills-confirm-text") }),
        h(doc, "div", { cls: "skills-actions" }, [
          button("지우기", "skills-confirm-yes", () => removeSkill(skill), "small-button is-danger"),
          button("취소", "skills-confirm-no", () => { confirming = null; draw(); }, "text-button"),
        ]),
      ]);
    }

    function drawList() {
      if (scope) { drawProjectList(); return; }
      const importButton = button("가져오기", "skills-import-button", importSkill, "small-button");
      const actions = [importButton];
      if (settings) {
        actions.push(button("만들기", "skills-new", openCreate));
      } else {
        const trigger = menuButton("new", "skills-new-menu-button", "더 보기", "chevron-down");
        const panel = menuPanel("skills-new-menu", [button("새 스킬 만들기", "skills-new", openCreate, "skills-menu-item")]);
        panel.hidden = menu !== "new";
        menuEls.push(trigger, panel);
        actions.push(h(doc, "span", { cls: "skills-split" }, [trigger, panel]));
      }
      content.appendChild(h(doc, "div", { cls: "skills-head", attrs: role("skills-head") }, actions));
      if (confirming) content.appendChild(confirmEl());
      const groups = h(doc, "div", { cls: "skills-groups", attrs: role("skills-groups") });
      for (const [id, title] of GROUPS) {
        if (settings && id === "internal") continue;
        const members = skills.filter((s) => groupOf(s) === id);
        if (!settings && !members.length && id !== "user") continue;
        const list = h(doc, "ul", { cls: "skills-list", attrs: role("skills-group-list") }, members.map(rowEl));
        const kids = [h(doc, "h3", { text: title, attrs: role("skills-group-title") })];
        if (members.length) kids.push(list);
        else if (loaded && id === "user") kids.push(h(doc, "p", { cls: "muted", text: TEXT.noneYet, attrs: role("skills-none") }));
        const target = rowTarget(id === "user" ? "personal-skills" : "builtin-skills");
        groups.appendChild(h(doc, "div", { cls: "skills-group", attrs: role("skills-group", { "data-group": id, ...target }) }, kids));
      }
      content.appendChild(groups);
    }

    function drawProjectList() {
      const members = skills.filter((s) => s.source === "project");
      const kids = [h(doc, "h3", { text: "프로젝트 스킬", attrs: role("skills-group-title") })];
      if (members.length) kids.push(h(doc, "ul", { cls: "skills-list", attrs: role("skills-group-list") }, members.map(rowEl)));
      else if (loaded) kids.push(h(doc, "p", { cls: "muted", text: TEXT.projectNone, attrs: role("skills-none") }));
      content.appendChild(h(doc, "div", { cls: "skills-groups", attrs: role("skills-groups") }, [h(doc, "div", { cls: "skills-group", attrs: role("skills-group", { "data-group": "project" }) }, kids)]));
    }

    // ---- the detail ----

    async function openDetail(skill) {
      if (stopped() || busy || (settings && !shown)) return;
      if (settings) setNotice("");
      menu = null; confirming = null;
      detail = { skill, text: "", body: "", files: [], truncated: false, loading: true };
      view = "detail";
      draw();
      const mine = detail;
      if (skill.source === "project") {
        // Reading changes nothing, so it does not take the one-command-at-a-time lock: switching project stays possible.
        const asked = scope;
        const reply = await call({ type: "ai_skills_read", path: skill.path, project_id: asked });
        if (stopped() || detail !== mine || asked !== scope) return;
        mine.loading = false;
        if (reply.ok) { mine.text = str(reply.text); mine.body = str(reply.body); mine.files = Array.isArray(reply.files) ? reply.files : []; mine.truncated = reply.files_truncated === true; } else setNotice(refusal(reply), "error");
        draw();
        return;
      }
      await run(async () => {
        const reply = await call({ type: "ai_skills_read", path: skill.path });
        if (stopped() || detail !== mine) return;
        mine.loading = false;
        if (reply.ok) {
          mine.text = str(reply.text); mine.body = str(reply.body);
          mine.files = Array.isArray(reply.files) ? reply.files : []; mine.truncated = reply.files_truncated === true;
        } else setNotice(refusal(reply), "error");
        draw();
      });
    }

    const line = (label, value, name, attrs = {}) => h(doc, "p", { cls: "skills-fact", attrs: role(name, attrs) }, [h(doc, "span", { cls: "skills-fact-label", text: label }), h(doc, "span", { cls: "skills-fact-value", text: value, attrs: role(`${name}-value`) })]);

    function askDelete(skill, trigger) {
      if (!settings) { confirming = skill; draw(); return; }
      modal?.dispose();
      const error = h(doc, "p", { cls: "notice is-error", attrs: { role: "alert" } });
      error.hidden = true;
      modal = ui.createModal(doc, {
        title: `${skill.name}을(를) 삭제할까요?`,
        body: h(doc, "div", {}, [h(doc, "p", { text: "스킬과 그 파일을 지웁니다." }), error]),
        confirmLabel: "삭제",
        danger: true,
        onConfirm: (signal) => removeSkill(skill, (message) => {
          if (signal.aborted) return;
          error.textContent = message;
          error.hidden = false;
        }),
      });
      el.appendChild(modal.el);
      modal.open(trigger);
    }

    function drawDetail() {
      const skill = detail.skill;
      const projectSkill = skill.source === "project";
      const readOnly = skill.single_file || projectSkill;
      const builtin = skill.source === "builtin";
      const back = button("← 스킬", "skills-back", () => { view = "list"; detail = null; confirming = null; draw(); }, "text-button");
      const head = [
        back, ...(settings ? [h(doc, "span", { cls: "muted", text: "이름" })] : []),
        h(doc, "h3", { cls: "skills-detail-title", text: skill.name, attrs: role("skills-detail-title", rowTarget("skill-name")) }),
      ];
      if (skill.overrides === "builtin") head.push(badge("덮어씀", "skills-overrides"));
      if (!readOnly && !(settings && builtin)) {
        const action = skill.enabled ? "이 스킬 사용 안 함" : "이 스킬 사용";
        const sw = h(doc, "button", { cls: "ui-switch" + (skill.enabled ? " is-on" : ""), attrs: role("skills-switch", { type: "button", role: "switch", "aria-checked": String(skill.enabled), title: action, "aria-label": settings ? "사용" : action }) });
        sw.addEventListener("click", () => toggle(skill));
        controls.push(sw);
        head.push(h(doc, "span", { cls: "skills-detail-end row-actions" }, [
          ...(settings ? [h(doc, "span", { text: "사용" })] : []), sw,
        ]));
      }
      content.appendChild(h(doc, "div", { cls: "skills-detail-head", attrs: role("skills-detail-head") }, head));
      if (confirming) content.appendChild(confirmEl());
      const facts = [line("설명", skill.description, "skills-fact-description", rowTarget("skill-description")), line("키워드", skill.keywords.length ? skill.keywords.join(", ") : "없음", "skills-fact-keywords")];
      if (skill.websites.length) facts.push(line("웹사이트", skill.websites.join(", "), "skills-fact-websites"));
      content.appendChild(h(doc, "div", { cls: "skills-facts", attrs: role("skills-facts") }, facts));
      if (readOnly) content.appendChild(h(doc, "p", { cls: "muted", text: projectSkill ? TEXT.projectNote : TEXT.singleFile, attrs: role("skills-note") }));
      // The files, indented by folder.
      const tree = fileTree(detail.files);
      if (tree.length) {
        const files = h(doc, "ul", { cls: "skills-files", attrs: role("skills-files") }, tree.map((f) => {
          const prefix = f.depth ? [h(doc, "span", { text: "\u00a0\u00a0\u00a0\u00a0".repeat(f.depth), attrs: { "aria-hidden": "true" } })] : [];
          return h(doc, "li", { cls: "skills-file" + (f.dir ? " is-dir" : ""), attrs: role("skills-file", { "data-path": f.path, "data-depth": String(f.depth), "data-kind": f.dir ? "dir" : "file" }) }, [
            h(doc, "span", { cls: "skills-file-name" }, [...prefix, doc.createTextNode(f.name)]),
            ...(f.bytes === null ? [] : [h(doc, "span", { cls: "skills-file-size", text: sizeText(f.bytes) })]),
          ]);
        }));
        content.appendChild(files);
        if (detail.truncated) content.appendChild(h(doc, "p", { cls: "muted", text: TEXT.truncated, attrs: role("skills-files-note") }));
      }
      const md = markdown();
      const bodyEl = h(doc, "div", { cls: "skills-body", attrs: role("skills-body", rowTarget("skill-instructions")) });
      if (detail.loading) bodyEl.textContent = "";
      else if (md) bodyEl.appendChild(md.renderMarkdown(doc, detail.body, {}));
      else bodyEl.textContent = detail.body;
      if (settings) content.appendChild(h(doc, "h3", { text: "지침" }));
      content.appendChild(bodyEl);
      const actions = [];
      if (!readOnly && builtin) actions.push(button(settings ? "복제하여 편집" : "복제해서 고치기", "skills-duplicate", () => duplicate(skill), "small-button"));
      if (!readOnly && skill.source === "user" && !skill.internal) {
        actions.push(button(settings ? "편집" : "고치기", "skills-edit", () => openEdit(skill), "small-button"));
        actions.push(button(settings ? "삭제" : "지우기", "skills-delete", (event) => askDelete(skill, event.currentTarget), "small-button is-danger"));
      }
      if (actions.length) content.appendChild(h(doc, "div", { cls: "skills-actions", attrs: role("skills-detail-actions") }, actions));
    }

    async function toggle(skill) {
      if (scope) return;
      await run(async () => {
        setNotice("");
        const reply = await call({ type: "ai_skills_enable", path: skill.path, enabled: !skill.enabled });
        if (!reply.ok) { setNotice(refusal(reply), "error"); return; }
        await refresh();
      });
    }

    async function duplicate(skill) {
      if (scope) return;
      await run(async () => {
        setNotice("");
        const reply = await call({ type: "ai_skills_duplicate", path: skill.path });
        if (!reply.ok) { setNotice(refusal(reply), "error"); return; }
        if (!(await refresh())) return;
        setNotice(`${skill.name}을(를) 복제했습니다.`);
        const copy = find(str(reply.path));
        detail = null; view = "list";
        if (copy) await editFrom(copy); else draw();
      });
    }

    async function removeSkill(skill, onFailure = (message) => setNotice(message, "error")) {
      if (scope) return;
      return run(async () => {
        setNotice("");
        const reply = await call({ type: "ai_skills_delete", path: skill.path });
        confirming = null;
        if (stopped()) return;
        if (!reply.ok) { onFailure(refusal(reply)); if (!settings) draw(); return false; }
        view = "list"; detail = null;
        const refreshed = await refresh();
        draw();
        if (refreshed) setNotice(settings ? `${skill.name}을(를) 삭제했습니다.` : `${skill.name}을(를) 지웠습니다.`);
        return true;
      });
    }

    async function importSkill() {
      if (scope) return;
      await run(async () => {
        setNotice("");
        const picked = await call({ type: "ai_pick_folder" });
        if (stopped()) return;
        if (!picked.ok) { setNotice(str(picked.error) || TEXT.folderFailed, "error"); return; }
        const folder = isObj(picked.folder) && str(picked.folder.id) ? picked.folder : null;
        if (!folder) return; // the window was closed without a choice
        const reply = await call({ type: "ai_skills_import", folder: folder.id });
        if (!reply.ok) { setNotice(refusal(reply), "error"); return; }
        if (!(await refresh())) return;
        const added = find(str(reply.path));
        setNotice(`${added ? added.name : baseName(reply.path) || "스킬"}을(를) 가져왔습니다.`);
      });
    }

    // ---- the form ----

    function openCreate() {
      menu = null; confirming = null; setNotice("");
      form = { mode: "create", skill: null, name: "", description: "", keywords: "", websites: "", instructions: "" };
      view = "form";
      draw();
    }
    async function openEdit(skill) {
      if (scope || skill.source === "project") return;
      await run(async () => { setNotice(""); await editFrom(skill); });
    }
    // Fills the form of `skill` from its list entry and the body of its SKILL.md. Runs inside `run`.
    async function editFrom(skill) {
      const reply = await call({ type: "ai_skills_read", path: skill.path });
      if (stopped()) return;
      if (!reply.ok) { setNotice(refusal(reply), "error"); draw(); return; }
      confirming = null;
      form = { mode: "edit", skill, name: skill.name, description: skill.description, keywords: skill.keywords.join("\n"), websites: skill.websites.join("\n"), instructions: str(reply.body) };
      view = "form";
      draw();
    }

    function drawForm() {
      const edit = form.mode === "edit";
      const field = (label, tag, name, value, extra = {}) => {
        const input = h(doc, tag, { cls: tag === "textarea" ? "skills-textarea" : "skills-input", attrs: role(name, { "aria-label": label, ...(tag === "input" ? { type: "text" } : {}), ...extra }) });
        input.value = value;
        controls.push(input);
        return { input, wrap: h(doc, "label", { cls: "skills-field" }, [h(doc, "span", { cls: "skills-field-label", text: label }), input]) };
      };
      const nameF = field("이름", "input", "skills-field-name", form.name, settings ? { id: "settings-row-skill-name" } : { placeholder: "예: 주간 지표 검토" });
      const descF = field("설명", "input", "skills-field-description", form.description, settings ? { id: "settings-row-skill-description" } : { placeholder: "프로젝트가 이 스킬을 써야 하는 때" });
      const kwF = field("키워드", "textarea", "skills-field-keywords", form.keywords, { rows: "3" });
      const webF = field("웹사이트", "textarea", "skills-field-websites", form.websites, { rows: "3" });
      const insF = field("지침", "textarea", "skills-field-instructions", form.instructions, { rows: "10", ...(settings ? { id: "settings-row-skill-instructions" } : {}) });
      // The summary line stays visible when the part is folded.
      const summaryLine = h(doc, "span", { cls: "skills-activation-summary", text: "", attrs: role("skills-activation-summary") });
      const details = h(doc, "details", { cls: "skills-activation", attrs: role("skills-activation") }, [
        h(doc, "summary", { attrs: role("skills-activation-title") }, [h(doc, "span", { cls: "skills-activation-name", text: "활성화" }), summaryLine]),
        kwF.wrap, webF.wrap,
      ]);
      const save = button("저장", "skills-save", saveForm, "primary-button");
      const paint = () => {
        form.name = nameF.input.value; form.description = descF.input.value; form.keywords = kwF.input.value; form.websites = webF.input.value; form.instructions = insF.input.value;
        summaryLine.textContent = activationSummary(parseKeywords(form.keywords), parseWebsites(form.websites));
        save.setAttribute("data-locked", form.name.trim() && form.description.trim() && form.instructions.trim() ? "0" : "1");
        paintBusy();
      };
      for (const f of [nameF, descF, kwF, webF, insF]) f.input.addEventListener("input", paint);
      content.appendChild(h(doc, "div", { cls: "skills-form", attrs: role("skills-form", { "data-mode": form.mode }) }, [
        h(doc, "h3", { text: edit ? (settings ? "스킬 편집" : "스킬 고치기") : "새 스킬", attrs: role("skills-form-title") }),
        nameF.wrap, descF.wrap, ...(settings ? [insF.wrap, details] : [details, insF.wrap]),
        h(doc, "div", { cls: "skills-actions" }, [save, button("취소", "skills-cancel", cancelForm, "text-button")]),
      ]));
      paint();
    }
    function cancelForm() {
      form = null; setNotice("");
      view = detail ? "detail" : "list";
      draw();
    }

    async function saveForm() {
      if (!form || busy || scope) return;
      const name = form.name.trim();
      const description = form.description.trim();
      if (!name || !description || !form.instructions.trim()) return;
      const command = { type: form.mode === "edit" ? "ai_skills_update" : "ai_skills_create", ...(form.mode === "edit" ? { path: form.skill.path } : {}), name, description, instructions: form.instructions, keywords: parseKeywords(form.keywords), websites: parseWebsites(form.websites) };
      await run(async () => {
        setNotice("");
        const reply = await call(command);
        if (!reply.ok) { setNotice(refusal(reply), "error"); return; }
        form = null; detail = null; view = "list";
        const refreshed = await refresh();
        draw();
        if (refreshed) setNotice(`${name}을(를) 저장했습니다.`);
      });
    }

    // ---- drawing ----

    function draw() {
      if (stopped()) return;
      const active = doc.activeElement;
      const target = settings && inside(content, active) ? active?.getAttribute("id") : null;
      controls = []; menuEls = [];
      clear(content);
      if (settings) {
        const wide = view !== "list";
        opts.setWide?.(true);
        if (wide) content.setAttribute("id", "settings-section-skill-details");
        else content.removeAttribute("id");
      }
      if (projects.length && !(view === "form" && form)) content.appendChild(scopeEl());
      if (view === "detail" && detail) drawDetail();
      else if (view === "form" && form) drawForm();
      else drawList();
      paintBusy();
      const restored = target ? doc.getElementById?.(target) : null;
      if (restored && inside(content, restored)) restored.focus({ preventScroll: true });
    }

    // ---- activation ----

    function syncActive() {
      const now = shown && applied;
      if (now && !wasActive) refresh();
      wasActive = now;
    }
    function listen(name, callback) {
      if (typeof doc.addEventListener !== "function") return;
      const listener = (event) => { if (!stopped()) callback(event); };
      doc.addEventListener(name, listener);
      if (opts.own) opts.own(() => doc.removeEventListener?.(name, listener));
      else opts.signal?.addEventListener("abort", () => doc.removeEventListener?.(name, listener), { once: true });
    }
    if (opts.own) opts.own(() => modal?.dispose());
    else opts.signal?.addEventListener("abort", () => modal?.dispose(), { once: true });
    listen("visibilitychange", () => { if (shown && applied && !busy && doc.visibilityState !== "hidden") refresh(); });
    if (!settings) {
      listen("click", (event) => {
        if (menu === null || !event || !event.target) return;
        if (menuEls.some((node) => inside(node, event.target))) return;
        menu = null; draw();
      });
      listen("keydown", (event) => { if (menu !== null && event && event.key === "Escape") { menu = null; draw(); } });
    }

    draw();
    return {
      el,
      render(snap) {
        if (stopped()) return;
        const on = !!snap && !!snap.ai && applies(snap.ai);
        applied = on;
        el.hidden = !on;
        const next = on ? normalizeProjects(snap.ai.workspace && snap.ai.workspace.projects) : projects;
        const changed = JSON.stringify(next) !== JSON.stringify(projects);
        projects = next;
        if (scope && !projects.some((p) => p.id === scope)) { applyScope(""); setNotice(TEXT.projectGone, "error"); }
        else if (changed && (view === "list" || (settings && view === "detail"))) draw();
        syncActive();
      },
      setShown(on) { shown = !!on; syncActive(); },
      refresh,
    };
  }

  const api = { create, iconText, parseKeywords, parseWebsites, activationSummary, normalizeSkill, fileTree, TEXT };
  r.NaruSkillsPage = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
