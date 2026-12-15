// The floating menu of the Naru UI (docs/CEF_UI_OVERHAUL.md 5.3).
//
// A menu is a panel (role=menu) that opens next to a trigger button. Where the browser has the
// popover API it is a `popover="manual"` element in the top layer placed with CSS anchor
// positioning; where it has not (the node tests, older engines) the panel is just shown and hidden.
// Dismissal (outside press, Escape, Tab) is handled here in both cases so they behave the same.
//
//   const menu = NaruMenu.create(document, { trigger, items, onSelect, placement: "top-start" });
//   trigger.addEventListener("click", () => menu.toggle());
//   const panel = NaruMenu.render(document, items, { openSubmenu: "permission" }); // drawn open, for the kit
//
// Item specs (type defaults to "item"):
//   { id, label, icon, meta, hint, checked, role: "radio"|"checkbox", group, submenu: [items],
//     external, danger, disabled, keepOpen, onSelect,
//     dataRole (data-role of the item instead of "menu-item"), attrs ({name: value} set on the item),
//     submenuRole (data-role of its submenu panel instead of "menu-sub") }
//   { type: "separator" }  { type: "heading", label }  { type: "search", placeholder, label }
//   { type: "switch", id, label, icon, checked, onChange }
// Works as a classic script (global NaruMenu) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  let counter = 0;
  // How many menus are open in a document: a view asks before it takes a key for itself.
  const openMenus = new WeakMap();
  const countOpen = (doc, delta) => { if (doc && typeof doc === "object") openMenus.set(doc, Math.max(0, (openMenus.get(doc) || 0) + delta)); };
  const anyOpen = (doc) => (openMenus.get(doc) || 0) > 0;
  // The fake DOM of the node tests names the parent `parent`.
  const parentOf = (el) => (el && (el.parentNode || el.parent)) || null;
  const icons = () => r.NaruIcons || (typeof require === "function" ? require("./ui-icons.js") : null);

  function h(doc, tag, cls, attrs, kids) {
    const el = doc.createElement(tag);
    if (cls) el.className = cls;
    for (const [name, value] of Object.entries(attrs || {})) el.setAttribute(name, value);
    for (const kid of kids || []) el.appendChild(kid);
    return el;
  }
  function span(doc, cls, text) { const el = h(doc, "span", cls); if (text !== undefined) el.textContent = text; return el; }
  function icon(doc, name, size) { const lib = icons(); return lib ? lib.icon(doc, name, { size: size || 16 }) : span(doc, "ui-icon"); }
  const stop = (event) => { if (event && typeof event.preventDefault === "function") event.preventDefault(); };

  function roleOf(item) {
    if (item.type === "switch" || item.role === "checkbox") return "menuitemcheckbox";
    if (item.role === "radio" || (item.checked !== undefined && item.role === undefined)) return "menuitemradio";
    return "menuitem";
  }

  // One panel (the root menu or a submenu). Returns { panel, entries, search, ... }.
  function buildLevel(doc, ctx, items, depth, parentEntry, label, dataRole) {
    const panel = h(doc, "div", "ui-menu" + (depth ? " ui-menu-sub" : ""), { role: ctx.listbox ? "listbox" : "menu", tabindex: "-1", "data-role": dataRole || (depth ? "menu-sub" : "menu") });
    if (label) panel.setAttribute("aria-label", label);
    if (depth) panel.hidden = true;
    /** @type {any} */
    const level = { panel, depth, parentEntry, entries: [], search: null, input: null, deco: [], empty: null, openEntry: null };
    const hasIcons = items.some((item) => item.icon);
    let list = panel;
    // With a search field, everything after the last separator is a footer that stays outside the scrolling list and is never filtered.
    const searchAt = items.findIndex((item) => item.type === "search");
    const lastSep = items.map((item) => item.type).lastIndexOf("separator");
    const footerFrom = searchAt >= 0 && lastSep > searchAt ? lastSep : -1;

    for (const [index, item] of items.entries()) {
      const type = item.type || "item";
      const pinned = footerFrom >= 0 && index >= footerFrom;
      const target = () => (pinned ? panel : list);
      if (type === "separator") { const el = h(doc, "div", "ui-menu-separator", { role: "separator" }); if (!pinned) level.deco.push(el); target().appendChild(el); continue; }
      if (type === "heading") { const el = h(doc, "div", "ui-menu-heading", { role: "presentation" }); el.textContent = item.label; level.deco.push(el); list.appendChild(el); continue; }
      if (type === "search") {
        const input = h(doc, "input", "ui-menu-search-input", { type: "search", placeholder: item.placeholder || "검색", "aria-label": item.label || item.placeholder || "검색", autocomplete: "off", "data-role": "menu-search" });
        const wrap = h(doc, "div", "ui-menu-search", { role: "presentation" }, [icon(doc, "search", 16), input]);
        panel.appendChild(wrap);
        list = h(doc, "div", "ui-menu-list", { role: "presentation" });
        panel.appendChild(list);
        level.search = wrap; level.input = input;
        input.addEventListener("input", () => filter(level));
        input.addEventListener("keydown", (event) => onKey(ctx, level, null, event));
        continue;
      }

      const role = ctx.listbox ? "option" : roleOf(item);
      const button = h(doc, "button", "ui-menu-item" + (item.danger ? " is-danger" : ""), { type: "button", role, tabindex: "-1", "data-role": item.dataRole || "menu-item" });
      if (item.id !== undefined) button.setAttribute("data-id", String(item.id));
      for (const [name, value] of Object.entries(item.attrs || {})) button.setAttribute(name, String(value));
      const isSwitch = type === "switch";
      if (hasIcons) button.appendChild(item.icon ? icon(doc, item.icon, 16) : span(doc, "ui-menu-icon-space"));
      button.appendChild(span(doc, "ui-menu-label", item.label));
      if (item.meta) button.appendChild(span(doc, "ui-menu-meta", item.meta));
      if (item.hint) button.appendChild(span(doc, "ui-kbd", item.hint));
      if (isSwitch) {
        button.appendChild(span(doc, "ui-switch" + (item.checked ? " is-on" : "")));
      } else if (role !== "menuitem") {
        const mark = span(doc, "ui-menu-check"); mark.appendChild(icon(doc, "check", 16)); button.appendChild(mark);
      }
      if (item.submenu) button.appendChild(span(doc, "ui-menu-trail", undefined)).appendChild(icon(doc, "chevron-right", 16));
      else if (item.external) button.appendChild(span(doc, "ui-menu-trail", undefined)).appendChild(icon(doc, "external", 16));
      if (role !== "menuitem") button.setAttribute(ctx.listbox ? "aria-selected" : "aria-checked", item.checked ? "true" : "false");
      if (item.disabled) { button.setAttribute("aria-disabled", "true"); }
      if (item.submenu) { button.setAttribute("aria-haspopup", "menu"); button.setAttribute("aria-expanded", "false"); }

      const cell = h(doc, "div", "ui-menu-cell", { role: "presentation" }, [button]);
      /** @type {any} */
      const entry = { item, button, cell, level, sub: null, checked: !!item.checked, pinned };
      if (item.submenu) {
        entry.sub = buildLevel(doc, ctx, item.submenu, depth + 1, entry, item.label, item.submenuRole);
        if (entry.sub) cell.appendChild(entry.sub.panel);
      }
      button.addEventListener("click", (event) => { stop(event); choose(ctx, entry); });
      button.addEventListener("keydown", (event) => onKey(ctx, level, entry, event));
      cell.addEventListener("pointerenter", () => {
        if (level.openEntry && level.openEntry !== entry) closeSub(level);
        if (entry.sub && !item.disabled) openSub(entry, false);
      });
      level.entries.push(entry);
      target().appendChild(cell);
    }
    if (level.input) {
      level.empty = h(doc, "div", "ui-menu-empty", { role: "presentation" });
      level.empty.textContent = "맞는 항목이 없습니다";
      level.empty.hidden = true;
      list.appendChild(level.empty);
    }
    if (hasIcons) panel.className += " has-icons";
    return level;
  }

  function filter(level) {
    const query = level.input.value.trim().toLowerCase();
    let any = false;
    for (const entry of level.entries) {
      if (entry.pinned) continue;
      const match = !query || String(entry.item.label).toLowerCase().includes(query);
      entry.cell.hidden = !match;
      if (match) any = true;
    }
    for (const el of level.deco) el.hidden = !!query;
    if (level.empty) level.empty.hidden = any || !query;
  }

  function reachable(level) {
    const list = level.entries.filter((entry) => !entry.cell.hidden && !entry.item.disabled).map((entry) => entry.button);
    return level.input ? [level.input, ...list] : list;
  }

  // Where the focus starts in a panel that opens: the search field, else the radio entry that is chosen
  // (the mode or model of now), else the first entry.
  function startOf(level) {
    const nav = reachable(level);
    if (level.input) return nav[0];
    const chosen = level.entries.find((entry) => !entry.cell.hidden && !entry.item.disabled &&
      (entry.button.getAttribute("aria-selected") === "true" ||
        (roleOf(entry.item) === "menuitemradio" && entry.button.getAttribute("aria-checked") === "true")));
    return chosen ? chosen.button : nav[0];
  }

  function openSub(entry, focusFirst) {
    const level = entry.level;
    if (level.openEntry && level.openEntry !== entry) closeSub(level);
    entry.sub.panel.hidden = false;
    entry.button.setAttribute("aria-expanded", "true");
    level.openEntry = entry;
    flipIfNeeded(entry);
    if (focusFirst) { const first = startOf(entry.sub); if (first) first.focus(); }
  }
  function closeSub(level, focusParent) {
    const entry = level.openEntry;
    if (!entry) return;
    if (entry.sub.openEntry) closeSub(entry.sub);
    entry.sub.panel.hidden = true;
    entry.button.setAttribute("aria-expanded", "false");
    level.openEntry = null;
    if (focusParent) entry.button.focus();
  }
  // A submenu that would leave the window opens to the left of its parent instead; where neither side
  // has the room (a narrow side panel) it lies over the parent, below its own row.
  function flipIfNeeded(entry) {
    const win = entry.level.ctx_win;
    const panel = entry.sub.panel;
    if (!win || typeof panel.getBoundingClientRect !== "function" || typeof entry.cell.getBoundingClientRect !== "function") return;
    panel.className = panel.className.replace(" is-flipped", "").replace(" is-stacked", "");
    const cell = entry.cell.getBoundingClientRect();
    const box = panel.getBoundingClientRect();
    if (cell.right + box.width <= win.innerWidth) return;
    panel.className += cell.left - box.width > 0 ? " is-flipped" : " is-stacked";
  }

  function choose(ctx, entry) {
    const item = entry.item;
    if (item.disabled) return;
    if (ctx.listbox) {
      for (const option of entry.level.entries) {
        option.checked = option === entry;
        option.button.setAttribute("aria-selected", String(option.checked));
      }
      ctx.close(true);
      if (ctx.onSelect) ctx.onSelect(item, true);
      return;
    }
    if (entry.sub) { openSub(entry, true); return; }
    if ((item.type || "item") === "switch") {
      entry.checked = !entry.checked;
      item.checked = entry.checked;
      entry.button.setAttribute("aria-checked", entry.checked ? "true" : "false");
      const track = Array.from(entry.button.children).find((c) => c.className.indexOf("ui-switch") === 0);
      if (track) track.className = "ui-switch" + (entry.checked ? " is-on" : "");
      if (item.onChange) item.onChange(entry.checked, item);
      if (ctx.onSelect) ctx.onSelect(item, entry.checked);
      return;
    }
    const role = roleOf(item);
    if (role === "menuitemradio") {
      const group = item.group || "";
      for (const other of entry.level.entries) {
        if (roleOf(other.item) === "menuitemradio" && (other.item.group || "") === group) {
          const on = other === entry;
          other.checked = on; other.item.checked = on;
          other.button.setAttribute("aria-checked", on ? "true" : "false");
        }
      }
    } else if (role === "menuitemcheckbox") {
      entry.checked = !entry.checked; item.checked = entry.checked;
      entry.button.setAttribute("aria-checked", entry.checked ? "true" : "false");
    }
    // The menu closes before the action runs: the action may move the focus (a dialog) and has to keep it.
    if (!item.keepOpen && ctx.close) ctx.close(true);
    if (item.onSelect) item.onSelect(item);
    if (ctx.onSelect) ctx.onSelect(item, item.checked);
  }

  function onKey(ctx, level, entry, event) {
    if (event.isComposing || event.keyCode === 229) return;
    const key = event.key;
    const nav = reachable(level);
    const here = entry ? entry.button : level.input;
    const at = nav.indexOf(here);
    const go = (target) => { if (target) target.focus(); };
    if (key === "ArrowDown") { stop(event); go(nav[(at + 1) % nav.length]); }
    else if (key === "ArrowUp") { stop(event); go(nav[(at - 1 + nav.length) % nav.length]); }
    else if (key === "Home" && entry) { stop(event); go(nav[level.input ? 1 : 0]); }
    else if (key === "End" && entry) { stop(event); go(nav[nav.length - 1]); }
    else if ((key === "Enter" || key === " ") && entry) { stop(event); choose(ctx, entry); }
    else if (key === "Enter" && !entry) { stop(event); const first = level.entries.find((e) => !e.cell.hidden && !e.item.disabled); if (first) choose(ctx, first); }
    else if (key === "ArrowRight" && entry && entry.sub && !entry.item.disabled) { stop(event); openSub(entry, true); }
    else if (key === "ArrowLeft" && level.depth > 0) { stop(event); closeSub(level.parentEntry.level, true); }
    else if (key === "Escape") {
      stop(event);
      if (level.depth > 0) closeSub(level.parentEntry.level, true);
      else if (ctx.close) ctx.close(true);
    } else if (key === "Tab" && ctx.close) {
      if (!ctx.listbox) stop(event);
      ctx.close(true);
    }
  }

  // ---- placement ------------------------------------------------------------------------------------

  function anchorSupported(win) {
    try { return !!(win && win.CSS && typeof win.CSS.supports === "function" && win.CSS.supports("anchor-name", "--a")); } catch { return false; }
  }

  function place(ctx) {
    const { trigger, panel, win } = ctx;
    if (!trigger) return;
    panel.setAttribute("data-placement", ctx.placement);
    if (anchorSupported(win)) {
      const name = ctx.anchorName;
      trigger.style.setProperty("anchor-name", name);
      panel.style.setProperty("position-anchor", name);
      panel.setAttribute("data-anchored", "true");
      return;
    }
    // No anchor positioning: fixed coordinates from the trigger's box (best effort).
    if (typeof trigger.getBoundingClientRect !== "function" || !win) return;
    const box = trigger.getBoundingClientRect();
    const top = ctx.placement.startsWith("top");
    panel.style.setProperty("position", "fixed");
    panel.style.setProperty("margin", "0");
    panel.style.setProperty(top ? "bottom" : "top", (top ? win.innerHeight - box.top + 8 : box.bottom + 8) + "px");
    if (ctx.placement.endsWith("end")) panel.style.setProperty("right", Math.max(0, win.innerWidth - box.right) + "px");
    else panel.style.setProperty("left", box.left + "px");
  }

  // ---- public API -----------------------------------------------------------------------------------

  // opts: { trigger, items, onSelect(item, checked), onClose, placement, label, win, className, dataRole, listbox }
  // A listbox contains flat options and is positioned by its wrapper's stylesheet.
  function create(doc, opts = {}) {
    const win = opts.win || (typeof window !== "undefined" ? window : null);
    /** @type {any} */
    const ctx = {
      trigger: opts.trigger || null, win, onSelect: opts.onSelect, placement: opts.placement || "top-start",
      anchorName: "--ui-menu-" + (++counter), open: false, close: null, panel: null,
      listbox: Boolean(opts.listbox),
    };
    /** @type {any} */
    let level = null;
    let usesPopover = false;
    let disposed = false;

    function build() {
      level = buildLevel(doc, ctx, opts.items || [], 0, null, opts.label, opts.dataRole);
      ctx.panel = level.panel;
      if (opts.className) level.panel.className += " " + opts.className;
      level.panel.setAttribute("data-placement", ctx.placement);
      usesPopover = !ctx.listbox && typeof level.panel.showPopover === "function";
      if (usesPopover) level.panel.setAttribute("popover", "manual");
      else level.panel.hidden = true;
      setWin(level);
      if (ctx.trigger) {
        ctx.trigger.setAttribute("aria-haspopup", ctx.listbox ? "listbox" : "menu");
        if (ctx.listbox) {
          level.panel.setAttribute("id", ctx.anchorName.slice(2));
          ctx.trigger.setAttribute("aria-controls", ctx.anchorName.slice(2));
        }
        ctx.trigger.setAttribute("aria-expanded", "false");
      }
    }
    function setWin(lv) { lv.ctx_win = win; for (const e of lv.entries) if (e.sub) setWin(e.sub); }

    function onOutside(event) {
      if (!ctx.open) return;
      const target = event && event.target;
      if (target && level.panel.contains && level.panel.contains(target)) return;
      if (target && ctx.trigger && ctx.trigger.contains && ctx.trigger.contains(target)) return;
      close(ctx.listbox);
    }

    function open(edge = "") {
      if (ctx.open || disposed) return;
      if (!ctx.listbox) place(ctx);
      if (usesPopover) { try { level.panel.showPopover(); } catch { level.panel.hidden = false; } } else level.panel.hidden = false;
      ctx.open = true;
      countOpen(doc, 1);
      if (ctx.trigger) ctx.trigger.setAttribute("aria-expanded", "true");
      if (level.input) { level.input.value = ""; filter(level); }
      const nav = reachable(level);
      const first = edge === "first" ? nav[0] : edge === "last" ? nav.at(-1) : startOf(level);
      if (first) first.focus(); else if (level.panel.focus) level.panel.focus();
    }

    function close(returnFocus) {
      if (!ctx.open) return;
      ctx.open = false;
      countOpen(doc, -1);
      closeSub(level);
      if (usesPopover) { try { level.panel.hidePopover(); } catch { /* already hidden */ } } else level.panel.hidden = true;
      if (ctx.trigger) ctx.trigger.setAttribute("aria-expanded", "false");
      if (returnFocus !== false && ctx.trigger && ctx.trigger.focus) ctx.trigger.focus();
      if (opts.onClose) opts.onClose();
    }
    ctx.close = close;

    function onTriggerKey(event) {
      if (event.isComposing || event.keyCode === 229 || ctx.trigger.disabled) return;
      if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
        stop(event);
        const edge = event.key === "ArrowUp" || event.key === "End" ? "last" : "first";
        open(edge);
      }
    }

    build();
    if (ctx.listbox) ctx.trigger?.addEventListener("keydown", onTriggerKey);
    // One document listener for the life of the menu; it ignores presses while the menu is closed.
    if (typeof doc.addEventListener === "function") doc.addEventListener("pointerdown", onOutside);

    const api = {
      panel: level.panel,
      open, close,
      toggle() { if (ctx.open) close(true); else open(); },
      isOpen: () => ctx.open,
      dispose() {
        if (disposed) return;
        disposed = true;
        close(false);
        doc.removeEventListener?.("pointerdown", onOutside);
        if (ctx.listbox) ctx.trigger?.removeEventListener?.("keydown", onTriggerKey);
        const parent = parentOf(level.panel);
        if (parent) parent.removeChild(level.panel);
      },
      // Rebuilds the entries (for example a model list that changed). The panel element is replaced.
      setItems(items) {
        const wasOpen = ctx.open;
        if (wasOpen) close(false);
        const old = level.panel;
        const home = parentOf(old);
        opts.items = items;
        build();
        if (home) home.insertBefore(level.panel, old);
        api.panel = level.panel;
        if (home) home.removeChild(old);
      },
      /** @param {string} id @param {{ checked?: boolean, disabled?: boolean }} [patch] */
      updateItem(id, patch = {}) {
        const entry = level.entries.find((e) => e.item.id === id);
        if (!entry) return false;
        if (typeof patch.checked === "boolean") {
          entry.checked = patch.checked;
          entry.item.checked = patch.checked;
          entry.button.setAttribute(ctx.listbox ? "aria-selected" : "aria-checked", patch.checked ? "true" : "false");
        }
        if (typeof patch.disabled === "boolean") {
          entry.item.disabled = patch.disabled;
          if (patch.disabled) entry.button.setAttribute("aria-disabled", "true");
          else entry.button.removeAttribute("aria-disabled");
        }
        return true;
      },
      // The panel must be in the document for the popover; place it next to the trigger.
      mount(parent) { (parent || parentOf(ctx.trigger) || doc.body).appendChild(level.panel); return api; },
    };
    return api;
  }

  // A menu drawn open in place (no trigger, no popover): for the kit page and screenshots.
  // opts: { openSubmenu: id of the item whose submenu is shown, label, className }
  function render(doc, items, opts = {}) {
    /** @type {any} */
    const ctx = { onSelect: opts.onSelect, close: null };
    /** @type {any} */
    const level = buildLevel(doc, ctx, items, 0, null, opts.label);
    level.panel.className += " ui-menu--static" + (opts.className ? " " + opts.className : "");
    if (opts.openSubmenu) {
      const entry = level.entries.find((e) => e.sub && String(e.item.id) === String(opts.openSubmenu));
      if (entry) { entry.sub.panel.hidden = false; entry.button.setAttribute("aria-expanded", "true"); level.openEntry = entry; }
    }
    return level.panel;
  }

  const api = { create, render, anyOpen };
  if (typeof module === "object" && module.exports) module.exports = api;
  else r.NaruMenu = api;
})(typeof self !== "undefined" ? self : this);
