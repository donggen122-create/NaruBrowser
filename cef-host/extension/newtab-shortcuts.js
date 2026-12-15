// Personal shortcuts belong to the current profile. Only an explicit open navigates.
/** @param {any} root */
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const KEY = "naru.newtab.shortcuts.v1";
  const LIMIT = 12;
  const nodeRequire = typeof require === "function" ? require : null;
  const web = r.NaruNewtabSuggestions || (nodeRequire ? nodeRequire("./newtab-suggestions.js") : null) || {};

  function linkFieldsOf(item) {
    const url = web.eligibleUrl(item?.url);
    if (!url || url.length > 2048 || typeof item.title !== "string" || !item.title.trim() || item.title.length > 80) return null;
    return { title: item.title.trim(), url };
  }

  function readLinks(value) {
    const links = [];
    const seen = new Set();
    for (const item of Array.isArray(value) ? value : []) {
      if (!item || typeof item.id !== "string" || !/^[a-z0-9-]{1,64}$/i.test(item.id) || seen.has(item.id)) continue;
      const fields = linkFieldsOf(item);
      if (!fields) continue;
      seen.add(item.id);
      links.push({ id: item.id, ...fields });
      if (links.length === LIMIT) break;
    }
    return links;
  }

  // Open new tabs can edit the same profile. Serialize changes across pages and compare the item being edited.
  async function changeLink(area, locks, original, next) {
    return locks.request(KEY, async () => {
      const links = readLinks((await area.get(KEY))[KEY]);
      const i = original ? links.findIndex(item => item.id === original.id) : -1;
      if (original && (i < 0 || links[i].title !== original.title || links[i].url !== original.url)) {
        throw new Error("다른 탭에서 이 바로가기가 바뀌었습니다. 취소한 뒤 다시 선택하세요.");
      }
      if (next && links.some(item => item.id !== original?.id && item.url === next.url)) throw new Error("같은 주소의 바로가기가 이미 있습니다.");
      if (!original && links.length === LIMIT) throw new Error("바로가기는 최대 12개까지 추가할 수 있습니다.");
      if (original) links.splice(i, 1, ...(next ? [next] : []));
      else links.push(next);
      await area.set({ [KEY]: links });
      return links;
    });
  }

  function mount({ doc, win, chrome, h, navigate }) {
    const section = h(doc, "section", { cls: "start-shortcuts", attrs: { "aria-label": "내 바로가기" } });
    section.hidden = true;
    const area = chrome?.storage?.local;
    const locks = win.navigator?.locks;
    if (!area || !locks || chrome.extension?.inIncognitoContext) return section;
    const button = (role, label, fn) => h(doc, "button", { cls: "ui-button ui-button--sm", text: label,
      attrs: { type: "button", "data-role": role }, on: { click: fn } });
    const list = h(doc, "ul", { cls: "start-shortcut-list", attrs: { "aria-label": "바로가기" } });
    const status = h(doc, "p", { cls: "start-hint", attrs: { role: "status", "data-role": "shortcut-status" } });
    const edit = button("shortcuts-manage", "바로가기 편집", () => { managing = !managing; closeForm(); paint(); });
    const add = button("shortcut-add", "바로가기 추가", () => showForm(null));
    const name = h(doc, "input", { attrs: { required: "", maxlength: "80", id: "shortcut-name", autocomplete: "off" } });
    const url = h(doc, "input", { attrs: { required: "", type: "url", maxlength: "2048", id: "shortcut-url", placeholder: "https://", autocomplete: "off" } });
    const cancel = button("shortcut-cancel", "취소", () => { closeForm(); paint(); (links.length ? edit : add).focus(); });
    const remove = button("shortcut-remove", "바로가기 삭제", () => save(true));
    const submit = h(doc, "button", { cls: "ui-button ui-button--sm", text: "저장", attrs: { type: "submit", "data-role": "shortcut-save" } });
    const form = h(doc, "form", { cls: "start-shortcut-form", on: { submit: e => { e.preventDefault(); save(false); } } }, [
      h(doc, "label", { text: "이름", attrs: { for: "shortcut-name" } }), name,
      h(doc, "label", { text: "웹 주소", attrs: { for: "shortcut-url" } }), url,
      h(doc, "div", { cls: "start-links" }, [cancel, remove, submit])
    ]);
    section.append(list, h(doc, "div", { cls: "start-links" }, [add, edit]), form, status);
    let links = [], original = null, managing = false, busy = false, revision = 0;
    closeForm();

    function closeForm() {
      form.hidden = true;
      original = null;
      status.textContent = "";
    }
    function showForm(item) {
      original = item;
      name.value = item?.title || "";
      url.value = item?.url || "";
      remove.hidden = !item;
      status.textContent = "";
      form.hidden = false;
      paint();
      name.focus();
    }
    function paint() {
      list.replaceChildren();
      for (const item of links) {
        const action = button(managing ? "shortcut-edit" : "shortcut-open", item.title, async () => {
          if (managing) { showForm(item); return; }
          if (action.disabled) return;
          action.disabled = true;
          status.textContent = "";
          try {
            const target = await navigate(item.url);
            if (target?.kind !== "url") throw new Error();
          } catch {
            status.textContent = "바로가기를 열지 못했습니다.";
          } finally {
            action.disabled = !form.hidden;
          }
        });
        const ch = Array.from(String(item.title || "").trim())[0];
        if (ch) action.setAttribute("data-initial", ch.toUpperCase());
        action.title = item.url;
        action.disabled = !form.hidden;
        if (managing) action.setAttribute("aria-label", item.title + " 편집");
        list.appendChild(h(doc, "li", {}, [action]));
      }
      add.hidden = !form.hidden || links.length === LIMIT || (links.length > 0 && !managing);
      edit.hidden = !links.length || !form.hidden;
      edit.textContent = managing ? "편집 마치기" : "바로가기 편집";
      edit.setAttribute("aria-pressed", String(managing));
    }
    async function save(deleting) {
      if (busy || form.hidden) return;
      const href = web.eligibleUrl(url.value.trim());
      const title = name.value.trim();
      if (!deleting && href && href.length > 2048) {
        status.textContent = "웹 주소를 변환한 결과가 2048자를 넘습니다.";
        url.focus();
        return;
      }
      if (!deleting && (!href || !title || title.length > 80)) {
        status.textContent = "이름과 로그인 정보가 없는 http 또는 https 주소를 입력하세요.";
        (!title ? name : url).focus();
        return;
      }
      busy = true;
      for (const control of [name, url, submit, cancel, remove]) control.disabled = true;
      try {
        const next = deleting ? null : { id: original?.id || win.crypto.randomUUID(), title, url: href };
        await changeLink(area, locks, original, next);
        await refresh();
        if (!links.length) managing = false;
        closeForm();
        paint();
        status.textContent = deleting ? "바로가기를 삭제했습니다." : "바로가기를 저장했습니다.";
        (links.length ? edit : add).focus();
      } catch (error) { status.textContent = error.message || "바로가기를 저장하지 못했습니다."; }
      finally {
        busy = false;
        for (const control of [name, url, submit, cancel, remove]) control.disabled = false;
      }
    }
    async function refresh() {
      const ticket = ++revision;
      const result = await area.get(KEY);
      if (revision === ticket) { links = readLinks(result[KEY]); paint(); }
    }
    function changed(changes, scope) {
      if (scope !== "local" || !(KEY in changes)) return;
      revision++;
      links = readLinks(changes[KEY].newValue);
      paint();
    }
    (async () => {
      const tab = await chrome.tabs.getCurrent();
      if (!tab || tab.incognito) return;
      chrome.storage.onChanged.addListener(changed);
      win.addEventListener("pagehide", e => { if (!e.persisted) chrome.storage.onChanged.removeListener(changed); });
      await refresh();
      section.hidden = false;
    })().catch(() => {});
    return section;
  }

  const api = { mount, readLinks, linkFieldsOf, changeLink, KEY, LIMIT };
  r.NaruNewtabShortcuts = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
