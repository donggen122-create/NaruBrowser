// Pieces shared by the composer's tool row and its cards (docs/CEF_UI_OVERHAUL.md 6.1, 6.5):
// the tool button (icon, label, chevron), a button whose menu follows the state, and the
// shortened target of a request line. DOM is built with createElement only.
// Works as a classic script (global NaruComposerTools) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const nodeRequire = typeof require === "function" ? require : null;
  const iconsApi = () => r.NaruIcons || (nodeRequire ? nodeRequire("./ui-icons.js") : null);
  const menuApi = () => r.NaruMenu || (nodeRequire ? nodeRequire("./ui-menu.js") : null);

  function h(doc, tag, cls, attrs, kids) {
    const el = doc.createElement(tag);
    if (cls) el.className = cls;
    for (const [name, value] of Object.entries(attrs || {})) el.setAttribute(name, value);
    for (const kid of kids || []) el.appendChild(kid);
    return el;
  }
  function setText(el, text) { if (el.textContent !== text) el.textContent = text; }
  function icon(doc, name, size) {
    const lib = iconsApi();
    return lib ? lib.icon(doc, name, { size: size || 16 }) : h(doc, "span", "ui-icon");
  }
  // A place for one icon that can be swapped (`set(name)` keeps the node when the name is the same).
  function iconSlot(doc, name, size) {
    const el = h(doc, "span", "ui-icon-slot", { "aria-hidden": "true" });
    let shown = null;
    const set = (next) => {
      if (next === shown) return;
      shown = next;
      while (el.children.length) el.removeChild(el.children[el.children.length - 1]);
      if (next) el.appendChild(icon(doc, next, size));
    };
    set(name || null);
    return { el, set, name: () => shown };
  }

  // A button of the tool row. opts: { icon, label, ariaLabel, role (data-role), cls, chevron (default true) }.
  // The label collapses in a narrow composer (ui.css, container query): `ariaLabel` and `title` still name it.
  function toolButton(doc, opts = {}) {
    const slot = iconSlot(doc, opts.icon || null, 16);
    const label = h(doc, "span", "ui-tool-label");
    label.textContent = opts.label || "";
    const kids = [slot.el, label];
    if (opts.chevron !== false) kids.push(h(doc, "span", "ui-tool-chev", { "aria-hidden": "true" }, [icon(doc, "chevron-down", 12)]));
    const attrs = { type: "button" };
    if (opts.role) attrs["data-role"] = opts.role;
    if (opts.ariaLabel) attrs["aria-label"] = opts.ariaLabel;
    const el = h(doc, "button", "ui-tool" + (opts.cls ? " " + opts.cls : ""), attrs, kids);
    return {
      el,
      setLabel(text) { setText(label, text); },
      setIcon(name) { slot.set(name); },
      // What a screen reader says (the name of the control and its value of now) and the tooltip (`tip`, or the same).
      setName(name, value, tip) {
        const full = value ? name + ": " + value : name;
        if (el.getAttribute("aria-label") !== full) el.setAttribute("aria-label", full);
        if (el.getAttribute("title") !== (tip || full)) el.setAttribute("title", tip || full);
      },
    };
  }

  // A menu (ui-menu.js) on a button, with items that follow the state.
  // opts: { button, placement, label, dataRole, items() -> item specs, key() -> string of what the items show, parent }
  // `refresh()` rebuilds the items when the key changed; a menu that closes is rebuilt too (a radio mark
  // the menu moved by itself goes back to what the state says).
  function menuButton(doc, opts) {
    const Menu = menuApi();
    const button = opts.button;
    if (!Menu) return { menu: null, refresh() {}, isOpen: () => false, close() {}, open() {}, panel: () => null };
    let lastKey = null;
    let building = false;
    const menu = Menu.create(doc, {
      trigger: button, placement: opts.placement || "top-start", label: opts.label, dataRole: opts.dataRole, win: opts.win,
      items: [], onClose: () => refresh(true),
    });
    (opts.parent || button.parentNode || button.parent || doc.body).appendChild(menu.panel);
    function refresh(force) {
      if (building) return;
      const key = opts.key ? opts.key() : "";
      if (!force && key === lastKey) return;
      building = true;
      lastKey = key;
      try { menu.setItems(opts.items()); } finally { building = false; }
    }
    const open = () => { if (button.disabled || menu.isOpen()) return; refresh(false); menu.open(); };
    button.addEventListener("click", () => { if (menu.isOpen()) menu.close(true); else open(); });
    button.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      if (typeof event.preventDefault === "function") event.preventDefault();
      open();
    });
    refresh(true);
    return { menu, refresh, open, isOpen: () => menu.isOpen(), close: () => menu.close(false), panel: () => menu.panel };
  }

  // ---- the target of a request line --------------------------------------------------------------

  const length = (text) => Array.from(text).length;

  // "D:\a\b\c\자료\outside.txt" -> "D:\…\자료\outside.txt": the root and the last two parts stay.
  // A path that is short enough, or has nothing in the middle to leave out, comes back as it is.
  function shortenPath(path, max = 40) {
    const text = String(path);
    if (length(text) <= max) return text;
    const sep = text.includes("\\") ? "\\" : "/";
    const parts = text.split(sep);
    const lead = text.startsWith(sep + sep) ? 3 : 1; // "\\server" keeps its name
    if (parts.length <= lead + 2) return text;
    const head = parts.slice(0, lead).join(sep);
    let out = [head, "…", ...parts.slice(-2)].join(sep);
    if (length(out) > max && parts.length > lead + 1) out = [head, "…", parts[parts.length - 1]].join(sep);
    return length(out) < length(text) ? out : text;
  }

  // "https://host/a/b/c/page.html?x=1" -> "https://host/…/page.html": the origin and the last part of the path.
  function shortenUrl(url, max = 56) {
    const text = String(url);
    if (length(text) <= max) return text;
    const found = /^([a-z][a-z0-9+.-]*:\/\/[^/?#]+)([^?#]*)(.*)$/i.exec(text);
    if (!found) return text;
    const parts = found[2].split("/").filter(Boolean);
    const cut = found[3] ? "…" : "";
    const out = parts.length > 1 ? found[1] + "/…/" + parts[parts.length - 1] + cut : found[1] + found[2] + cut;
    return length(out) < length(text) ? out : text;
  }

  const api = { toolButton, menuButton, iconSlot, icon, shortenPath, shortenUrl };
  r.NaruComposerTools = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
