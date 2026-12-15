(() => {
  "use strict";
  /** @type {(id: string) => any} */
  const el = id => document.getElementById(id);
  const mode = el("mode"), list = el("pages"), preset = el("preset"), status = el("status");
  const labels = new Map(Array.from(preset?.options || [], (/** @type {any} */ option) => [chrome.runtime.getURL(option.value), option.text]));
  /** @type {any} */
  let saved = null;
  /** @type {string[]} */
  let base = [], draft = [];
  let busy = false;
  const equal = (a, b) => a.length === b.length && a.every((value, i) => value === b[i]);

  function render() {
    const editable = saved?.can_set_pages && !busy;
    const dirty = !equal(base, draft);
    const stale = saved && !equal(base, saved.pages);
    mode.disabled = busy || !saved?.can_set_mode;
    if (saved) {
      if (!Array.from(mode.options).some((/** @type {any} */ option) => option.value === String(saved.mode))) {
        mode.add(new Option("기존 시작 설정 (" + saved.mode + ")", String(saved.mode)));
      }
      mode.value = String(saved.mode);
    }
    el("policy").textContent = [
      saved && !saved.can_set_mode ? "관리자가 시작 동작을 지정했습니다." : "",
      saved && !saved.can_set_pages ? "관리자가 시작 페이지 목록을 지정했습니다." : "",
    ].filter(Boolean).join(" ");
    for (const id of ["address", "add-address", "preset", "add-preset", "pick-tabs"]) el(id).disabled = !editable;
    renderPicker(editable);
    el("save").disabled = !editable || !dirty || stale;
    el("reload").disabled = busy;
    el("empty").hidden = !saved || draft.length > 0;
    list.replaceChildren();
    draft.forEach((url, index) => {
      const item = document.createElement("li"), name = document.createElement("span");
      name.textContent = (index + 1) + ". " + (labels.get(url) || url);
      item.appendChild(name);
      const actions = document.createElement("div");
      actions.className = "sync-actions";
      const actionItems = /** @type {[string, string, boolean][]} */ ([["up", "위로", index === 0], ["down", "아래로", index + 1 === draft.length], ["remove", "삭제", false]]);
      for (const [action, text, boundary] of actionItems) {
        const button = document.createElement("button");
        button.type = "button";
        button.className = "sync-button";
        button.textContent = text;
        button.setAttribute("aria-label", name.textContent + " " + text);
        button.disabled = !editable || boundary;
        button.onclick = () => {
          draft.splice(index, 1);
          const next = action === "up" ? index - 1 : index + 1;
          if (action !== "remove") draft.splice(next, 0, url);
          changed();
          const row = action === "remove" ? Math.min(index, draft.length - 1) : next;
          (list.children[row]?.querySelector("button:not(:disabled)") || el("address")).focus();
        };
        actions.appendChild(button);
      }
      item.appendChild(actions);
      list.appendChild(item);
    });
  }

  function changed() {
    render();
    status.textContent = !equal(base, saved.pages) ? "다른 창에서 목록을 바꿨습니다. 저장된 값을 다시 불러오세요."
      : equal(base, draft) ? "" : "목록에 저장할 변경이 있습니다.";
  }

  async function read(body) {
    const {json} = await window.naruApi("POST", "/v1/startup-settings", body);
    if (!json?.ok) throw new Error(json?.error || "시작 설정을 읽거나 저장하지 못했습니다.");
    return json;
  }

  async function update(body, discard = false) {
    if (busy) return;
    busy = true;
    render();
    try {
      saved = await read(body);
      if (discard || body.op === "set_pages" || equal(base, draft)) {
        base = saved.pages.slice();
        draft = base.slice();
      }
      status.textContent = !equal(base, saved.pages) ? "다른 창에서 목록을 바꿨습니다. 저장된 값을 다시 불러오세요."
        : body.op === "set_pages" ? "시작 페이지 목록을 저장했습니다."
        : body.op === "set_mode" ? "시작 동작을 저장했습니다." : "";
    } catch (error) {
      status.textContent = error.message;
      if (body.op !== "view") {
        try {
          saved = await read({op:"view"});
          if (equal(base, draft)) {
            base = saved.pages.slice();
            draft = base.slice();
          }
          if (!equal(base, saved.pages)) status.textContent += " 저장된 값을 다시 불러오세요.";
        } catch { /* Keep the draft available after a connection failure. */ }
      }
    } finally {
      busy = false;
      render();
    }
  }

  const picker = el("tab-picker"), options = el("tab-options"), pickAll = el("pick-all");
  function renderPicker(editable) {
    if (picker.hidden) return;
    const inputs = Array.from(options.querySelectorAll("input"));
    const count = inputs.filter(input => input.checked).length;
    pickAll.checked = count > 0 && count === inputs.length;
    pickAll.indeterminate = count > 0 && count < inputs.length;
    pickAll.disabled = !editable || !inputs.length;
    for (const input of inputs) input.disabled = !editable;
    el("add-tabs").disabled = !editable || !count;
    el("add-tabs").textContent = count ? "선택한 탭 " + count + "개 추가" : "선택한 탭 추가";
  }

  function closePicker() {
    picker.hidden = true;
    options.replaceChildren();
    el("pick-tabs").setAttribute("aria-expanded", "false");
    el("pick-tabs").focus();
  }

  async function openPicker() {
    if (!picker.hidden) { closePicker(); return; }
    if (busy || !saved?.can_set_pages) return;
    busy = true;
    render();
    try {
      const self = await chrome.tabs.getCurrent();
      if (!self || self.incognito) throw new Error("일반 창에서 열린 탭을 선택할 수 있습니다.");
      const tabs = (await chrome.tabs.query({windowId:self.windowId, windowType:"normal"}))
        .filter(tab => tab.windowId === self.windowId && tab.id !== self.id && !tab.incognito
          && /^(https?|file|chrome|chrome-extension|about):/i.test(tab.url || ""))
        .sort((a, b) => a.index - b.index);
      const filtered = await read({op:"filter_pages", pages:tabs.map(tab => tab.url)});
      options.replaceChildren();
      tabs.forEach((tab, index) => {
        const url = filtered.urls[index];
        if (!url) return;
        const row = document.createElement("li"), label = document.createElement("label");
        const input = document.createElement("input"), caption = document.createElement("span");
        input.type = "checkbox";
        input.value = url;
        label.className = "sync-check";
        caption.textContent = labels.get(url) || tab.title || url;
        label.append(input, caption);
        row.appendChild(label);
        if (caption.textContent !== url) {
          const address = document.createElement("span");
          address.className = "sync-muted sync-address";
          address.textContent = url;
          row.appendChild(address);
        }
        options.appendChild(row);
      });
      if (options.childElementCount) {
        picker.hidden = false;
        el("pick-tabs").setAttribute("aria-expanded", "true");
        status.textContent = "";
      } else {
        status.textContent = "현재 창에 시작 페이지로 추가할 다른 탭이 없습니다.";
      }
    } catch (error) {
      status.textContent = error.message || "현재 창의 탭을 가져오지 못했습니다.";
    } finally {
      busy = false;
      render();
      if (!picker.hidden) pickAll.focus();
    }
  }

  el("pick-tabs").onclick = openPicker;
  el("cancel-tabs").onclick = closePicker;
  picker.onkeydown = event => { if (event.key === "Escape") { event.preventDefault(); closePicker(); } };
  pickAll.onchange = () => {
    for (const input of options.querySelectorAll("input")) input.checked = pickAll.checked;
    renderPicker(saved?.can_set_pages && !busy);
  };
  options.onchange = () => renderPicker(saved?.can_set_pages && !busy);
  el("add-tabs").onclick = () => {
    for (const input of options.querySelectorAll("input:checked")) draft.push(input.value);
    closePicker();
    changed();
  };

  mode.onchange = () => update({op:"set_mode", expected:saved.mode, mode:Number(mode.value)});
  el("add-preset").onclick = () => {
    draft.push(chrome.runtime.getURL(preset.value));
    changed();
  };
  el("address-form").onsubmit = event => {
    event.preventDefault();
    const address = el("address");
    let url;
    try { url = new URL(address.value.trim()); }
    catch { status.textContent = "https:// 등으로 시작하는 전체 주소를 입력하세요."; address.focus(); return; }
    draft.push(url.href);
    address.value = "";
    changed();
    address.focus();
  };
  el("save").onclick = () => update({op:"set_pages", expected:base.slice(), pages:draft.slice()});
  el("reload").onclick = () => update({op:"view"}, true);
  el("chromium").onclick = () => chrome.tabs.create({url:"chrome://settings/onStartup"});
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") update({op:"view"});
  });
  update({op:"view"});
})();
