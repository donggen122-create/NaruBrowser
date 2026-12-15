// The profile page (profiles.html): lists the default and the named Naru profiles, creates one by name and opens
// one in a new window. It talks only to POST /v1/profiles, which the host answers for this page alone
// (cef-host/src/api.rs, src/profile_family.rs). Profiles are named by id; no path ever reaches this page.
(() => {
  "use strict";

  const MAX_NAME_CHARS = 40;
  const DEFAULT_NAME = "기본 프로필";
  // Control characters and the invisible marks the host refuses as well (profile_family::clean_name).
  const INVISIBLE = /[\u0000-\u001f\u007f-\u009f​-‏‪-‮⁠-⁯﻿]/;

  function validName(name) {
    const text = typeof name === "string" ? name.trim() : "";
    return text.length > 0 && Array.from(text).length <= MAX_NAME_CHARS && !INVISIBLE.test(text) ? text : null;
  }

  function profileOf(entry) {
    if (!entry || typeof entry !== "object" || typeof entry.id !== "string" || typeof entry.name !== "string"
      || typeof entry.default !== "boolean" || typeof entry.current !== "boolean") return null;
    if (entry.default ? entry.id !== "default" : !/^p[0-9a-f]{14}$/.test(entry.id)) return null;
    return { id: entry.id, name: entry.name, default: entry.default, current: entry.current };
  }

  const WINDOWS_STATES = ["default", "chosen", "fallback"];

  function windowsOpenOf(value) {
    if (!value || typeof value !== "object" || typeof value.id !== "string" || typeof value.applies !== "boolean"
      || !WINDOWS_STATES.includes(value.state)) return null;
    return { id: value.id, state: value.state, applies: value.applies };
  }

  // What the "Windows에서 여는 프로필" section says: the state line and whether the reset button is useful.
  function windowsOpenModel(windowsOpen, profiles) {
    if (!windowsOpen) return { visible: false };
    const name = (profiles.find((profile) => profile.id === windowsOpen.id) || { name: "기본 프로필" }).name;
    if (!windowsOpen.applies) {
      return { visible: true, editable: false, failed: false,
        text: "이 프로필 폴더는 Windows가 링크를 여는 나루 설치의 기본 폴더와 별개입니다. Windows에서 나루 브라우저를 연 뒤 그 창에서 설정해 주세요." };
    }
    if (windowsOpen.state === "fallback") {
      return { visible: true, editable: true, failed: true, canReset: true,
        text: "선택한 프로필을 지금 쓸 수 없어 Windows 링크는 기본 프로필에서 열립니다. 다시 고르거나 되돌려 주세요." };
    }
    return { visible: true, editable: true, failed: false, canReset: windowsOpen.state === "chosen",
      text: windowsOpen.state === "chosen" ? `지금 Windows 링크와 문서는 ‘${name}’ 프로필에서 열립니다.`
        : "지금 Windows 링크와 문서는 기본 프로필에서 열립니다(선택 없음)." };
  }

  // Sends {action:"list"}, "create", "rename", "open", "set_windows_open" or "reset_windows_open" and keeps only the known fields of the answer.
  function createRequest(api) {
    return async (request) => {
      const body = request.action === "create" ? { action: "create", name: request.name }
        : request.action === "rename" ? { action: "rename", id: request.id, name: request.name }
        : request.action === "set_windows_open" ? { action: "set_windows_open", id: request.id }
        : request.action === "reset_windows_open" ? { action: "reset_windows_open" }
        : request.action === "open" ? { action: "open", id: request.id } : { action: "list" };
      let reply;
      try {
        reply = await api("POST", "/v1/profiles", body);
      } catch {
        throw new Error("나루 호스트에 연결하지 못했습니다.");
      }
      const json = reply && reply.json;
      if (!json || Object.getPrototypeOf(json) !== Object.prototype) throw new Error("프로필 목록에 연결하지 못했습니다.");
      if (json.ok !== true) throw new Error(typeof json.error === "string" ? json.error : "프로필 요청에 실패했습니다.");
      const profiles = Array.isArray(json.profiles) ? json.profiles.map(profileOf) : null;
      if (!profiles || profiles.includes(null)) throw new Error("프로필 목록을 읽지 못했습니다.");
      const windowsOpen = windowsOpenOf(json.windows_open);
      if (json.windows_open !== undefined && !windowsOpen) throw new Error("Windows에서 여는 프로필 상태를 읽지 못했습니다.");
      return {
        profiles,
        windowsOpen,
        windowsOpenSaved: json.windows_open_saved === true,
        created: typeof json.created === "string" ? json.created : null,
        renamed: typeof json.renamed === "string" ? json.renamed : null,
        opened: typeof json.opened === "string" ? json.opened : null,
        alreadyCurrent: json.already_current === true,
      };
    };
  }

  function explicitAction(event, activation) {
    return event.isTrusted === true && activation?.isActive === true;
  }

  // What one row shows: the name, its marks and the label of its button.
  function rowModel(profile) {
    const marks = [];
    if (profile.default) marks.push("기본");
    if (profile.current) marks.push("지금 창");
    return {
      name: profile.name,
      marks,
      action: profile.current ? "사용 중" : "새 창에서 열기",
      disabled: profile.current,
      renamable: !profile.default,
    };
  }

  function start(win) {
    if (win.top !== win || typeof win.naruApi !== "function") return;
    const doc = win.document;
    const request = createRequest(win.naruApi);
    const form = doc.getElementById("profiles-add");
    const input = doc.getElementById("profiles-name");
    const status = doc.getElementById("profiles-status");
    const copyStatus = doc.getElementById("profiles-copy-status");
    const list = doc.getElementById("profiles-items");
    const retry = doc.getElementById("profiles-retry");
    const windowsBox = doc.getElementById("profiles-windows");
    const windowsState = doc.getElementById("profiles-windows-state");
    const windowsSelect = doc.getElementById("profiles-windows-select");
    const windowsApply = doc.getElementById("profiles-windows-apply");
    const windowsReset = doc.getElementById("profiles-windows-reset");
    let busy = false;
    let profiles = [];
    let windowsOpen = null;
    // The id of the row whose name is being edited, and the control to focus after the next render.
    let editing = null;
    let focusAfter = null;
    const rowControls = new Map();
    const manualCopy = new Set();

    function announce(text, failed = false) {
      status.textContent = text;
      status.classList.toggle("profiles-error", failed);
    }

    // The one chosen destination: the select shows what is in effect until the user picks another entry.
    function renderWindows(keepPick = false) {
      const model = windowsOpenModel(windowsOpen, profiles);
      windowsBox.hidden = !model.visible;
      if (!model.visible) return;
      const pick = keepPick ? windowsSelect.value : windowsOpen.id;
      windowsSelect.replaceChildren();
      for (const profile of profiles) {
        const option = doc.createElement("option");
        option.value = profile.id;
        option.textContent = profile.name;
        windowsSelect.append(option);
      }
      windowsSelect.value = profiles.some((profile) => profile.id === pick) ? pick : windowsOpen.id;
      windowsState.textContent = model.text;
      windowsState.classList.toggle("profiles-error", model.failed);
      windowsSelect.disabled = !model.editable;
      windowsApply.disabled = !model.editable;
      windowsReset.disabled = !model.editable || !model.canReset;
    }

    function rowFocus() {
      const active = doc.activeElement;
      for (const [id, controls] of rowControls) {
        const kind = Object.keys(controls).find((key) => controls[key] === active);
        if (kind) return { id, kind, start: active.selectionStart, end: active.selectionEnd, direction: active.selectionDirection };
      }
      return null;
    }

    function copyIdButton(profile, controls) {
      const button = doc.createElement("button");
      button.type = "button";
      button.className = "ui-button ui-button--outline profiles-copy-id";
      button.textContent = "프로필 ID 복사";
      button.setAttribute("aria-label", `${profile.name} 프로필 ID 복사`);
      const value = doc.createElement("input");
      value.className = "ui-input profiles-copy-value";
      value.readOnly = true;
      value.value = profile.id;
      value.hidden = !manualCopy.has(profile.id);
      value.setAttribute("aria-label", `${profile.name} 프로필 ID`);
      value.addEventListener("focus", () => value.select());
      controls.copy = button;
      controls.copyValue = value;
      button.addEventListener("click", async (event) => {
        if (!explicitAction(event, win.navigator.userActivation)) return;
        try {
          await win.navigator.clipboard.writeText(profile.id);
          copyStatus.textContent = "프로필 ID를 복사했습니다.";
        } catch {
          const current = rowControls.get(profile.id);
          if (!current) return;
          manualCopy.add(profile.id);
          current.copyValue.hidden = false;
          copyStatus.textContent = "자동으로 복사하지 못했습니다. 표시된 프로필 ID를 선택하고 Ctrl+C를 누르세요.";
          if (doc.activeElement === current.copy) current.copyValue.focus();
        }
      });
    }

    /** @param {any} [previousFocus] */
    function render(previousFocus = null) {
      const focus = focusAfter || rowFocus() || previousFocus;
      const draft = rowControls.get(editing)?.field?.value;
      focusAfter = null;
      renderWindows(true);
      rowControls.clear();
      list.replaceChildren();
      for (const profile of profiles) {
        const model = rowModel(profile);
        const row = doc.createElement("li");
        row.className = "profiles-row" + (profile.current ? " is-current" : "");
        const label = doc.createElement("div");
        label.className = "profiles-row-label";
        const name = doc.createElement("strong");
        name.textContent = model.name;
        label.append(name);
        for (const mark of model.marks) {
          const badge = doc.createElement("span");
          badge.className = mark === "지금 창" ? "ui-badge ui-badge--ok" : "ui-badge";
          badge.textContent = mark;
          label.append(badge);
        }
        const controls = {};
        rowControls.set(profile.id, controls);
        copyIdButton(profile, controls);
        const actions = doc.createElement("div");
        actions.className = "profiles-row-actions";
        actions.append(controls.copy, controls.copyValue);
        if (model.renamable && editing === profile.id) {
          row.append(label, actions, renameForm(profile, draft, controls));
          list.append(row);
          continue;
        }
        const open = doc.createElement("button");
        open.type = "button";
        open.className = "ui-button ui-button--outline";
        open.textContent = model.action;
        open.disabled = model.disabled;
        open.setAttribute("aria-label", model.name + " " + model.action);
        open.addEventListener("click", (event) => {
          if (busy || profile.current || !explicitAction(event, win.navigator.userActivation)) return;
          run({ action: "open", id: profile.id }, profile.name);
        });
        controls.open = open;
        if (model.renamable) {
          const rename = doc.createElement("button");
          rename.type = "button";
          rename.className = "ui-button ui-button--outline profiles-rename";
          rename.dataset.profileId = profile.id;
          rename.textContent = "이름 바꾸기";
          rename.setAttribute("aria-label", model.name + " 이름 바꾸기");
          rename.addEventListener("click", (event) => {
            if (busy || !explicitAction(event, win.navigator.userActivation)) return;
            editing = profile.id;
            focusAfter = { id: profile.id, kind: "field" };
            render();
          });
          actions.append(rename);
          controls.rename = rename;
        }
        actions.append(open);
        row.append(label, actions);
        list.append(row);
      }
      const target = focus && rowControls.get(focus.id)?.[focus.kind];
      if (target && !target.disabled && !target.hidden) {
        target.focus();
        if (typeof focus.start === "number") target.setSelectionRange(focus.start, focus.end, focus.direction);
      }
    }

    // The inline form of one row: a name field, "저장" (the confirmation) and "취소" (Escape does the same).
    function renameForm(profile, draft, controls) {
      const formEl = doc.createElement("form");
      formEl.className = "profiles-rename-form";
      formEl.setAttribute("aria-label", `${profile.name} 이름 바꾸기`);
      const field = doc.createElement("input");
      field.className = "ui-input profiles-rename-input";
      field.value = draft ?? profile.name;
      field.maxLength = 80;
      field.autocomplete = "off";
      field.spellcheck = false;
      field.required = true;
      field.setAttribute("aria-label", `‘${profile.name}’ 새 이름`);
      const save = doc.createElement("button");
      save.type = "submit";
      save.className = "ui-button ui-button--solid";
      save.textContent = "저장";
      const cancel = doc.createElement("button");
      cancel.type = "button";
      cancel.className = "ui-button ui-button--outline profiles-rename-cancel";
      cancel.textContent = "취소";
      Object.assign(controls, { field, save, cancel });
      const leave = () => {
        editing = null;
        focusAfter = { id: profile.id, kind: "rename" };
        announce("이름 바꾸기를 취소했습니다.");
        render();
      };
      cancel.addEventListener("click", () => { if (!busy) leave(); });
      field.addEventListener("keydown", (event) => {
        if (event.key === "Escape" && !busy) { event.preventDefault(); leave(); }
      });
      formEl.addEventListener("submit", (event) => {
        event.preventDefault();
        if (busy || !explicitAction(event, win.navigator.userActivation)) return;
        const name = validName(field.value);
        if (!name) {
          announce(`프로필 이름은 제어 문자 없이 1~${MAX_NAME_CHARS}자로 적어 주세요.`, true);
          field.focus();
          return;
        }
        if (name === profile.name) { leave(); return; }
        run({ action: "rename", id: profile.id, name }, name);
      });
      formEl.append(field, save, cancel);
      return formEl;
    }

    async function run(command, name) {
      if (busy) return;
      busy = true;
      const active = doc.activeElement;
      const previousFocus = rowFocus();
      const renameField = command.action === "rename" && rowControls.get(command.id)?.field;
      const controls = [...form.querySelectorAll("button"), retry, windowsSelect, windowsApply, windowsReset,
        ...Array.from(rowControls.values()).flatMap(({ open, rename, save, cancel }) => [open, rename, save, cancel].filter(Boolean))];
      if (command.action === "create") controls.push(input);
      if (renameField) controls.push(renameField);
      for (const control of controls) control.disabled = true;
      announce(command.action === "list" ? "목록을 불러오는 중입니다."
        : command.action === "set_windows_open" ? "Windows 링크를 여는 프로필을 저장하는 중입니다."
        : command.action === "reset_windows_open" ? "Windows 링크를 여는 프로필을 되돌리는 중입니다."
        : command.action === "open" ? `‘${name}’ 프로필을 새 창에서 여는 중입니다.`
        : command.action === "rename" ? "이름을 바꾸는 중입니다." : "");
      try {
        const reply = await request(command);
        profiles = reply.profiles;
        windowsOpen = reply.windowsOpen;
        if (windowsOpen && ["list", "set_windows_open", "reset_windows_open"].includes(command.action)) {
          renderWindows();
        }
        retry.hidden = true;
        if (command.action === "create") input.value = "";
        if (command.action === "create") announce(`‘${name}’ 프로필을 만들었습니다. ‘새 창에서 열기’를 누르면 시작합니다.`);
        else if (command.action === "rename") {
          editing = null;
          const focus = !doc.activeElement || doc.activeElement === doc.body ? previousFocus : rowFocus();
          if (focus && focus.id === command.id && ["field", "save", "cancel"].includes(focus.kind)) {
            focusAfter = { id: command.id, kind: "rename" };
          }
          announce(`프로필 이름을 ‘${name}’(으)로 바꿨습니다. 폴더와 데이터는 그대로입니다.`);
        } else if (command.action === "set_windows_open") {
          announce(`Windows 링크와 문서를 ‘${name}’ 프로필에서 열도록 저장했습니다. 이 설치에만 적용됩니다.`);
        } else if (command.action === "reset_windows_open") {
          announce("Windows 링크와 문서를 기본 프로필에서 열도록 되돌렸습니다.");
        } else if (command.action === "open") announce(reply.alreadyCurrent ? "이미 이 창에서 쓰고 있는 프로필입니다." : `‘${name}’ 프로필을 새 창으로 열었습니다.`);
        else announce("");
      } catch (error) {
        if (command.action === "list") retry.hidden = false;
        announce(error instanceof Error ? error.message : "프로필 요청에 실패했습니다.", true);
      } finally {
        for (const control of controls) control.disabled = false;
        busy = false;
        // The rows are drawn again from the last list: the current profile's button stays disabled.
        const focusLost = !doc.activeElement || doc.activeElement === doc.body;
        render(focusLost ? previousFocus : null);
        if (focusLost && active === input) input.focus();
      }
    }

    form.addEventListener("submit", (event) => {
      event.preventDefault();
      if (busy || !explicitAction(event, win.navigator.userActivation)) return;
      const name = validName(input.value);
      if (!name) {
        announce(`프로필 이름은 제어 문자 없이 1~${MAX_NAME_CHARS}자로 적어 주세요.`, true);
        input.focus();
        return;
      }
      run({ action: "create", name }, name);
    });
    windowsApply.addEventListener("click", (event) => {
      if (busy || !explicitAction(event, win.navigator.userActivation)) return;
      const chosen = profiles.find((profile) => profile.id === windowsSelect.value);
      if (!chosen) return;
      run({ action: "set_windows_open", id: chosen.id }, chosen.name);
    });
    windowsReset.addEventListener("click", (event) => {
      if (busy || !explicitAction(event, win.navigator.userActivation)) return;
      run({ action: "reset_windows_open" }, DEFAULT_NAME);
    });
    retry.addEventListener("click", () => run({ action: "list" }));
    run({ action: "list" });
  }

  if (typeof module === "object" && module.exports) module.exports = { createRequest, explicitAction, validName, rowModel, windowsOpenModel, MAX_NAME_CHARS };
  else start(window);
})();
