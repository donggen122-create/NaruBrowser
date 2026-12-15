// Shared settings UI. Each document supplies its own page renderer and host operations.
(function (root) {
  "use strict";

  const globals = /** @type {any} */ (root);
  const library = (name, file) => globals[name] || (typeof require === "function" ? require(file) : null);
  const catalog = () => library("NaruSettingsCatalog", "./settings-catalog.js");
  const icons = () => library("NaruIcons", "./ui-icons.js");
  const composing = (event) => event.isComposing || event.keyCode === 229;
  const recordingRequests = new WeakMap();
  let sequence = 0;

  /** @template {keyof HTMLElementTagNameMap} K @param {Document} doc @param {K} tag @returns {HTMLElementTagNameMap[K]} */
  function element(doc, tag, cls = "", attrs = {}, text = "") {
    const node = doc.createElement(tag);
    node.className = cls;
    for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, String(value));
    if (text) node.textContent = text;
    return node;
  }

  function replace(parent, ...nodes) {
    while (parent.firstChild || parent.children[0]) parent.removeChild(parent.firstChild || parent.children[0]);
    for (const node of nodes) parent.appendChild(node);
  }

  function cleanupFrom(result) {
    if (typeof result === "function") return result;
    if (typeof result?.dispose === "function") return () => result.dispose();
    return null;
  }

  function lifetime() {
    const controller = new AbortController();
    const callbacks = [];
    const { signal } = controller;
    function own(cleanup) {
      if (typeof cleanup !== "function") return;
      if (signal.aborted) cleanup();
      else callbacks.push(cleanup);
    }
    function listen(target, name, listener, options) {
      const handler = (event) => { if (!signal.aborted) return listener(event); };
      target.addEventListener(name, handler, options);
      own(() => target.removeEventListener?.(name, handler, options));
    }
    return { signal, own, listen, dispose() {
      if (signal.aborted) return;
      try { controller.abort(); } finally {
        let failure;
        for (const cleanup of callbacks.reverse()) {
          try { cleanup(); } catch (error) { failure ||= error; }
        }
        callbacks.length = 0;
        if (failure) throw failure;
      }
    } };
  }

  function svg(doc, name) {
    return icons().icon(doc, name);
  }

  function button(doc, label, cls = "ui-button", attrs = {}) {
    return element(doc, "button", cls, { type: "button", ...attrs }, label);
  }

  /** @typedef {{status: "supported" | "unsupported"} | {status: "managed" | "no-dictionary", reason: string}} RowSupport */

  // The page supplies support after reading the host; no-dictionary applies to spellcheck.
  // A control factory receives the disabled state and is only called for inline controls.
  /** @param {Document} doc @param {{description?: string|null, support?: RowSupport, control?: HTMLElement | ((disabled: boolean) => HTMLElement)}} [options] */
  function createRow(doc, entry, options = {}) {
    const el = element(doc, "div", "ui-settings-row settings-control-row", {
      id: entry.mountTarget, "data-testid": entry.testId, "data-settings-row": entry.id, tabindex: "-1",
    });
    const label = element(doc, "div", "ui-settings-row-info");
    label.appendChild(element(doc, "span", "ui-settings-row-title", { id: `${entry.mountTarget}-label` }, entry.label));
    const support = options.support;
    el.hidden = support?.status === "unsupported";
    const blocked = support?.status === "managed" || support?.status === "no-dictionary" ? support : null;
    const reason = blocked?.reason ? element(doc, "span", "ui-settings-row-desc settings-row-reason", {}, blocked.reason) : null;
    const initial = entry.descriptionSlot ? options.description || "" : entry.description;
    /** @type {HTMLElement|null} */
    let description = null;
    /** @type {HTMLElement|null} */
    let error = null;
    el.appendChild(label);
    if (reason) label.appendChild(reason);
    const supplied = el.hidden ? undefined : options.control;
    const widget = typeof supplied === "function" ? supplied(Boolean(blocked)) : supplied;
    if (widget) {
      const control = element(doc, "div", "ui-settings-row-ctrl");
      control.inert = Boolean(blocked);
      control.appendChild(widget);
      el.appendChild(control);
    }
    function setDescription(text) {
      if (!text) {
        if (description) label.removeChild(description);
        description = null;
        return;
      }
      if (!description) {
        description = element(doc, "span", "ui-settings-row-desc");
        label.insertBefore(description, reason || error);
      }
      description.textContent = text;
    }
    setDescription(initial);
    function setError(message) {
      if (!message) {
        if (error) label.removeChild(error);
        error = null;
        return;
      }
      if (!error) {
        error = element(doc, "span", "settings-row-error", { role: "alert" });
        label.appendChild(error);
      }
      error.textContent = message instanceof Error ? message.message : String(message);
    }
    return { el, setError, setDescription: (text) => { if (entry.descriptionSlot) setDescription(text); } };
  }

  /** Uses the committed value returned by the owner. Rejection restores the previous control state. */
  function createSwitch(doc, { label, value = false, disabled = false, onChange = /** @type {any} */ (null), onError = /** @type {any} */ (null) }) {
    const scope = lifetime();
    const el = button(doc, "", "settings-toggle", { role: "switch", "aria-label": label });
    el.appendChild(element(doc, "span", "settings-toggle-thumb", { "aria-hidden": "true" }));
    let checked = Boolean(value);
    let pending = false;
    let revision = 0;
    let suppressClick = false;
    /** @type {{id: number, start: number, dragged: boolean}|null} */
    let pointer = null;

    function paint(next = checked) {
      el.setAttribute("aria-checked", String(next));
      el.disabled = disabled || pending;
      if (pointer?.dragged) el.setAttribute("data-dragging", "true");
      else el.removeAttribute("data-dragging");
    }
    function resetPointer() {
      const previous = pointer;
      pointer = null;
      if (previous && el.hasPointerCapture?.(previous.id)) el.releasePointerCapture(previous.id);
    }
    async function commit(next) {
      if (disabled || pending || next === checked) return;
      const current = revision;
      pending = true;
      paint(next);
      try {
        onError?.(null);
        const committed = onChange ? await onChange(next, scope.signal) : next;
        if (scope.signal.aborted) return;
        if (typeof committed !== "boolean") throw new TypeError("Expected the committed switch value");
        if (current === revision) checked = committed;
      } catch (error) {
        if (!scope.signal.aborted && current === revision) onError?.(error);
      } finally {
        pending = false;
        if (!scope.signal.aborted) paint();
      }
    }
    function position(event) {
      const box = el.getBoundingClientRect();
      return event.clientX > box.left + box.width / 2;
    }
    scope.listen(el, "pointerdown", (event) => {
      if (el.disabled || pointer || event.button !== 0 || event.isPrimary === false) return;
      suppressClick = false;
      pointer = { id: event.pointerId, start: event.clientX, dragged: false };
      el.setPointerCapture?.(event.pointerId);
    });
    scope.listen(el, "pointermove", (event) => {
      if (!pointer || pointer.id !== event.pointerId) return;
      pointer.dragged ||= Math.abs(event.clientX - pointer.start) > 3;
      if (pointer.dragged) paint(position(event));
    });
    scope.listen(el, "pointerup", (event) => {
      if (!pointer || pointer.id !== event.pointerId) return;
      const dragged = pointer.dragged || Math.abs(event.clientX - pointer.start) > 3;
      resetPointer();
      if (dragged) {
        suppressClick = true;
        paint();
        return commit(position(event));
      }
    });
    const cancelPointer = (event) => {
      if (!pointer || pointer.id !== event.pointerId) return;
      suppressClick = true;
      resetPointer();
      paint();
    };
    scope.listen(el, "pointercancel", cancelPointer);
    scope.listen(el, "lostpointercapture", cancelPointer);
    // A button delivers one native click for Space, with detail 0 for keyboard activation.
    scope.listen(el, "click", (event) => {
      if (suppressClick && event.detail !== 0) { suppressClick = false; return; }
      suppressClick = false;
      return commit(!checked);
    });
    paint();
    scope.own(resetPointer);
    return { el, dispose: scope.dispose, setValue(next) { revision++; checked = Boolean(next); resetPointer(); paint(); },
      setDisabled(next) { disabled = Boolean(next); if (disabled) resetPointer(); paint(); } };
  }

  function createSelect(doc, { label, choices, value, onChange, small = false, disabled = false }) {
    const scope = lifetime();
    const el = element(doc, "div", "settings-select");
    const trigger = button(doc, "", `ui-button ui-button--outline${small ? " ui-button--sm" : ""}`);
    const text = element(doc, "span");
    trigger.appendChild(text);
    trigger.appendChild(svg(doc, "chevron-down"));
    trigger.disabled = disabled;
    el.appendChild(trigger);
    const items = () => choices.map((choice) => ({ ...choice, checked: choice.id === value }));
    function paint() {
      text.textContent = choices.find((choice) => choice.id === value)?.label || "";
      trigger.setAttribute("aria-label", text.textContent ? `${label}, ${text.textContent}` : label);
    }
    const menu = library("NaruMenu", "./ui-menu.js").create(doc, {
      trigger, items: items(), label, listbox: true, placement: "bottom-end",
      onSelect(item) {
        menu.setItems(items());
        if (item.id !== value) onChange?.(item.id);
      },
    });
    menu.mount(el);
    scope.listen(trigger, "click", () => { if (!trigger.disabled) menu.toggle(); });
    scope.own(menu.dispose);
    paint();
    return { el, trigger, dispose: scope.dispose, setValue(next) { value = next; paint(); menu.setItems(items()); } };
  }

  function createSegment(doc, { label, choices, value, onChange }) {
    const scope = lifetime();
    const el = element(doc, "div", "settings-segment", { role: "radiogroup", "aria-label": label });
    const entries = choices.map((choice) => {
      const control = button(doc, choice.label, "ui-button", { role: "radio" });
      control.disabled = Boolean(choice.disabled);
      el.appendChild(control);
      return { choice, control };
    });
    const enabled = entries.filter(({ control }) => !control.disabled);
    function paint() {
      const tabStop = enabled.find(({ choice }) => choice.id === value) || enabled[0];
      for (const entry of entries) {
        entry.control.setAttribute("aria-checked", String(entry.choice.id === value));
        entry.control.setAttribute("tabindex", entry === tabStop ? "0" : "-1");
      }
    }
    function choose(next) { if (value !== next) onChange?.(next); }
    for (const [index, { choice, control }] of enabled.entries()) {
      scope.listen(control, "click", () => choose(choice.id));
      scope.listen(control, "keydown", (event) => {
        if (composing(event)) return;
        const offset = { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[event.key];
        if (!offset) return;
        event.preventDefault();
        const next = enabled[(index + offset + enabled.length) % enabled.length];
        next.control.focus();
        choose(next.choice.id);
      });
    }
    paint();
    return { el, dispose: scope.dispose, setValue(next) { value = next; paint(); } };
  }

  function tabbable(node) {
    const nodes = [];
    for (const child of Array.from(node.children)) {
      if (child.hidden || child.disabled || child.getAttribute("aria-disabled") === "true") continue;
      const index = child.getAttribute("tabindex");
      if (index !== "-1" && (index !== null || child.hasAttribute?.("href") || /^(BUTTON|INPUT|SELECT|TEXTAREA|SUMMARY)$/.test(child.tagName))) nodes.push(child);
      if (child.tagName !== "DETAILS" || child.open) nodes.push(...tabbable(child));
      else if (child.children[0]?.tagName === "SUMMARY") nodes.push(child.children[0]);
    }
    return nodes;
  }

  /** Native dialog provides inert background. Keyboard handling also covers a DOM without dialog support. */
  function createModal(doc, options) {
    const scope = lifetime();
    const id = `settings-dialog-title-${++sequence}`;
    const el = /** @type {HTMLDialogElement} */ (element(doc, "dialog", "settings-dialog", {
      role: "dialog", "aria-modal": "true", "aria-labelledby": id, tabindex: "-1",
    }));
    const title = element(doc, "h2", "settings-dialog-title", { id }, options.title);
    el.appendChild(title);
    if (options.body) el.appendChild(options.body);
    const actions = element(doc, "div", "settings-dialog-actions");
    const cancel = button(doc, options.cancelLabel || "취소");
    const confirm = options.confirmLabel ? button(doc, options.confirmLabel, options.danger ? "ui-button ui-button--danger" : "ui-button ui-button--solid") : null;
    actions.appendChild(cancel);
    if (confirm) actions.appendChild(confirm);
    el.appendChild(actions);
    let trigger = options.trigger || doc.activeElement;
    let open = false;
    let busy = false;
    let operation = new AbortController();
    el.hidden = true;
    function close(restore = true) {
      if (!open) return;
      open = false;
      operation.abort();
      busy = false;
      if (confirm) confirm.disabled = false;
      if (el.open && typeof el.close === "function") el.close();
      el.hidden = true;
      if (restore && trigger?.isConnected !== false) trigger?.focus();
    }
    scope.listen(cancel, "click", () => close());
    if (confirm) scope.listen(confirm, "click", async () => {
      if (busy || !open) return;
      busy = true;
      confirm.disabled = true;
      const { signal } = operation;
      try {
        const outcome = await options.onConfirm?.(signal);
        if (!signal.aborted && outcome !== false) close();
      } catch (error) {
        if (!signal.aborted) options.onError?.(error);
      } finally {
        if (!signal.aborted) { busy = false; confirm.disabled = false; }
      }
    });
    scope.listen(el, "cancel", (event) => { event.preventDefault(); close(); });
    scope.listen(el, "close", () => { if (!el.open) close(); });
    scope.listen(el, "keydown", (event) => {
      if (composing(event)) return;
      if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(); }
      if (event.key !== "Tab") return;
      const nodes = tabbable(el);
      const first = nodes[0];
      const last = nodes.at(-1);
      if (!nodes.includes(doc.activeElement) || doc.activeElement === (event.shiftKey ? first : last)) {
        event.preventDefault();
        ((event.shiftKey ? last : first) || el).focus();
      }
    });
    scope.own(() => { close(); el.parentNode?.removeChild(el); });
    return { el, confirm, cancel, close, dispose: scope.dispose, open(from = options.trigger || doc.activeElement) {
      if (open || scope.signal.aborted) return;
      trigger = from;
      operation = new AbortController();
      open = true;
      el.hidden = false;
      el.showModal?.();
      (options.danger ? cancel : options.initialFocus || tabbable(el)[0] || el).focus();
    } };
  }

  function createFaq(doc, question, answer) {
    const el = element(doc, "details", "settings-faq");
    const summary = element(doc, "summary", "settings-faq-question");
    summary.appendChild(element(doc, "span", "", {}, question));
    summary.appendChild(svg(doc, "chevron-down"));
    el.appendChild(summary);
    const content = element(doc, "div", "settings-faq-answer");
    if (typeof answer === "string") content.textContent = answer;
    else content.appendChild(answer);
    el.appendChild(content);
    return { el, summary };
  }

  function createCopy(doc, { win, text, writeText = (value) => win.navigator.clipboard.writeText(value), label = "복사", onError = /** @type {any} */ (null) }) {
    const scope = lifetime();
    const el = element(doc, "div", "settings-copy");
    const trigger = button(doc, label);
    const feedback = element(doc, "span", "settings-copy-feedback", { role: "status" });
    let timer;
    let busy = false;
    el.appendChild(trigger);
    scope.listen(trigger, "click", async () => {
      if (busy) return;
      win.clearTimeout(timer);
      feedback.textContent = "";
      busy = true;
      try {
        onError?.(null);
        await writeText(typeof text === "function" ? text() : text);
        if (scope.signal.aborted) return;
        if (!feedback.parentNode) el.appendChild(feedback);
        feedback.textContent = "복사했습니다";
        timer = win.setTimeout(() => { feedback.textContent = ""; }, 2250);
      } catch (error) {
        if (!scope.signal.aborted) onError?.(error);
      } finally { busy = false; }
    });
    scope.own(() => win.clearTimeout(timer));
    return { el, trigger, dispose: scope.dispose };
  }

  /** setRecording(true/false) switches host acceleration for this document. setBinding returns the saved chord. */
  function createShortcutCapture(doc, { win, label, value, setRecording, setBinding, onError, shortcuts }) {
    const scope = lifetime();
    const helper = shortcuts || library("NaruShortcutsSettings", "./shortcuts-settings.js");
    const el = button(doc, "", "ui-button ui-button--outline settings-shortcut", { "aria-label": label, "aria-pressed": "false" });
    let capture = 0;
    let active = false;
    let busy = false;
    let enabledRequest = Promise.resolve();
    function paint() {
      el.textContent = helper.formatChord(value);
      el.setAttribute("aria-pressed", String(active));
    }
    function requestRecording(enabled) {
      const request = (recordingRequests.get(doc) || Promise.resolve()).then(() => setRecording(enabled));
      recordingRequests.set(doc, request.catch(() => {}));
      return request;
    }
    function stop() {
      if (!active) return recordingRequests.get(doc);
      capture++;
      active = false;
      paint();
      return requestRecording(false).catch((error) => { if (!scope.signal.aborted) onError?.(error); });
    }
    function start() {
      if (active || busy || doc.hidden) return;
      const session = ++capture;
      active = true;
      paint();
      onError?.(null);
      enabledRequest = requestRecording(true);
      return enabledRequest.catch((error) => {
        if (session !== capture || scope.signal.aborted) return;
        onError?.(error);
        return stop();
      });
    }
    scope.listen(el, "focus", start);
    scope.listen(el, "click", start);
    scope.listen(el, "blur", stop);
    scope.listen(win, "blur", stop);
    scope.listen(doc, "visibilitychange", () => { if (doc.hidden) return stop(); });
    scope.listen(el, "keydown", async (event) => {
      if (!active || composing(event)) return;
      if (event.key === "Tab" || event.key === "Escape") {
        if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); }
        await stop();
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      const chord = helper.eventToChord(event);
      if (!chord || busy || event.repeat) return;
      const session = capture;
      busy = true;
      try {
        await enabledRequest;
        if (scope.signal.aborted || session !== capture) return;
        const saved = await setBinding(chord, scope.signal);
        if (!scope.signal.aborted && session === capture) value = saved;
      } catch (error) {
        if (!scope.signal.aborted && session === capture) onError?.(error);
      } finally {
        busy = false;
        if (session === capture) await stop();
      }
    });
    scope.own(() => { void stop(); });
    paint();
    return { el, dispose: scope.dispose, stop, setValue(next) { value = next; paint(); } };
  }

  function createSearch(doc, { isAvailable, onChoose }) {
    const scope = lifetime();
    const listId = `settings-results-${++sequence}`;
    const el = element(doc, "div", "settings-combobox", { role: "search" });
    const field = element(doc, "div", "settings-search-field");
    const input = /** @type {HTMLInputElement} */ (element(doc, "input", "ui-input", {
      type: "search", role: "combobox", placeholder: "설정 검색", "aria-label": "설정 검색",
      "aria-autocomplete": "list", "aria-expanded": "false", "aria-controls": listId, autocomplete: "off", spellcheck: "false",
    }));
    field.appendChild(svg(doc, "search"));
    field.appendChild(input);
    const panel = element(doc, "div", "settings-search-panel");
    const list = element(doc, "ul", "settings-search-list", { role: "listbox", id: listId, "aria-label": "설정 검색 결과" });
    const empty = element(doc, "div", "settings-search-empty", { role: "status" }, "설정을 찾을 수 없습니다");
    panel.appendChild(list);
    panel.appendChild(empty);
    el.appendChild(field);
    el.appendChild(panel);
    let entries = [];
    let active = -1;
    function close() {
      panel.hidden = true;
      input.setAttribute("aria-expanded", "false");
      input.removeAttribute("aria-activedescendant");
      active = -1;
      replace(list);
    }
    function highlight(index, scroll = true) {
      active = index;
      for (const [at, option] of Array.from(list.children).entries()) option.setAttribute("aria-selected", String(at === active));
      const option = list.children[active];
      input.setAttribute("aria-activedescendant", option.getAttribute("id") || "");
      if (scroll) option.scrollIntoView?.({ block: "nearest" });
    }
    function choose(index) {
      if (!entries[index] || panel.hidden) return;
      const entry = entries[index];
      input.value = "";
      close();
      return onChoose(entry);
    }
    function render() {
      if (!input.value.trim()) { close(); return; }
      entries = catalog().search(input.value, isAvailable);
      const options = entries.map((entry, index) => {
        const option = element(doc, "li", "settings-search-option", { role: "option", id: `${listId}-${index}`, "data-result": index });
        option.appendChild(element(doc, "span", "settings-search-label", {}, entry.title));
        option.appendChild(element(doc, "span", "settings-search-path", {}, entry.path));
        return option;
      });
      replace(list, ...options);
      empty.hidden = entries.length > 0;
      panel.hidden = false;
      input.setAttribute("aria-expanded", "true");
      if (entries.length) highlight(0, false);
      else { active = -1; input.removeAttribute("aria-activedescendant"); }
    }
    scope.listen(input, "focus", render);
    scope.listen(input, "input", render);
    scope.listen(input, "compositionend", render);
    scope.listen(el, "focusout", (event) => { if (!event.relatedTarget || !el.contains(event.relatedTarget)) close(); });
    // Keep the composer's input focused while interacting with the results.
    scope.listen(list, "pointerdown", (event) => { if (event.button === 0) event.preventDefault(); });
    scope.listen(list, "click", (event) => {
      const option = event.target.closest?.("[data-result]");
      if (option && list.contains(option)) return choose(Number(option.getAttribute("data-result")));
    });
    scope.listen(input, "keydown", (event) => {
      if (composing(event)) return;
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation?.();
        if (input.value) { input.value = ""; close(); }
        else input.blur?.();
      } else if (!panel.hidden && entries.length && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
        event.preventDefault();
        const step = event.key === "ArrowDown" ? 1 : -1;
        highlight((active + step + entries.length) % entries.length);
      } else if (!panel.hidden && active >= 0 && event.key === "Enter") {
        event.preventDefault();
        return choose(active);
      }
    });
    close();
    return { el, input, list, close, dispose: scope.dispose, refresh() { if (doc.activeElement === input) render(); } };
  }

  function routeFor(input) {
    const { resolveRoute, ROW_BY_ID } = catalog();
    if (!input || typeof input === "string") return resolveRoute(input);
    if (input.kind === "compat") return resolveRoute(input.id);
    const path = [input.pageId, input.tabId, input.sectionId].filter(Boolean).join("/");
    const query = input.pageId === "site-permissions" && input.origin ? `?origin=${encodeURIComponent(input.origin)}` : "";
    const route = resolveRoute(path + query);
    const row = Object.hasOwn(ROW_BY_ID, input.rowId) ? ROW_BY_ID[input.rowId] : null;
    if (route.kind === "page" && row?.pageId === route.pageId && row?.tabId === route.tabId && !row.detail) route.rowId = row.id;
    return route;
  }

  function historyState(route) {
    return { naruSettings: { pageId: route.pageId, tabId: route.tabId, sectionId: route.sectionId, rowId: route.rowId } };
  }

  // The topic bar, compact page links and full directory share a single route table.
  function attachRail(doc, scope, shell, navigate, env, route) {
    const { EXTENSIONS_LINK, GROUPS, MEMORY_PAGES, PAGES, resolveRoute } = catalog();
    const rail = element(doc, "header", "settings-rail");
    const bar = element(doc, "div", "settings-bar");
    const brand = element(doc, "div", "settings-brand");
    brand.appendChild(icons().brandMark(doc, { size: 26 }));
    brand.appendChild(element(doc, "span", "", {}, "나루 설정"));
    const topics = element(doc, "nav", "settings-topics", { "aria-label": "설정 주제" });
    const search = createSearch(doc, { isAvailable: env.isAvailable, onChoose: navigate });
    const navId = `settings-directory-${++sequence}`;
    const toggle = button(doc, "", "ui-button settings-directory-toggle", {
      "aria-controls": navId, "aria-label": "전체 항목", title: "전체 항목",
    });
    toggle.appendChild(svg(doc, "list"));
    toggle.appendChild(element(doc, "span", "", {}, "전체 항목"));
    const subnav = element(doc, "div", "settings-subnav");
    const nav = element(doc, "nav", "settings-rail-nav", { id: navId, "aria-label": "설정 항목" });
    for (const child of [brand, topics, search.el, toggle]) bar.appendChild(child);
    rail.appendChild(bar);
    subnav.appendChild(nav);
    rail.appendChild(subnav);
    shell.appendChild(rail);
    scope.own(search.dispose);

    const groups = [];
    const links = [];
    let current = route;
    let directoryOpen = false;
    function routeLink(item, cls, attrs) {
      const destination = resolveRoute(item.id);
      const node = element(doc, "a", cls, { href: destination.href, target: "_top", ...attrs });
      scope.listen(node, "click", (event) => {
        if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey || event.button > 0) return;
        event.preventDefault();
        closeDirectory();
        return navigate(destination);
      });
      return node;
    }
    function link(item, cls, parent = false) {
      const node = routeLink(item, `ui-row ${cls}`, { "data-page": item.id });
      node.appendChild(svg(doc, item.icon));
      node.appendChild(element(doc, "span", "settings-rail-label", {}, item.label));
      links.push({ node, id: item.id, parent });
      return node;
    }
    let memoryTree;
    let memoryParent;
    let contextPromoted;
    const extensions = button(doc, "", "ui-row settings-rail-link settings-rail-extension");
    extensions.appendChild(svg(doc, EXTENSIONS_LINK.icon));
    extensions.appendChild(element(doc, "span", "settings-rail-label", {}, EXTENSIONS_LINK.label));
    scope.listen(extensions, "click", (event) => {
      if (!event.isTrusted) return;
      closeDirectory();
      return navigate(resolveRoute("extensions"));
    });
    for (const group of GROUPS) {
      const topic = routeLink(group.pages[0], "settings-topic", { "data-topic": group.id });
      topic.textContent = group.label;
      topics.appendChild(topic);
      const section = element(doc, "div", "settings-rail-group", { "data-group": group.id });
      groups.push({ group, section, topic });
      section.appendChild(element(doc, "h2", "settings-rail-heading", {}, group.label));
      for (const item of group.pages) {
        const childPages = item.children;
        const top = link(item, "settings-rail-link", Boolean(childPages));
        section.appendChild(top);
        if (!childPages) continue;
        memoryParent = top;
        memoryTree = element(doc, "div", "settings-memory-tree", { id: `settings-memory-${++sequence}` });
        const children = element(doc, "div", "settings-memory-children");
        for (const child of childPages) children.appendChild(link(child, "settings-rail-link"));
        memoryTree.appendChild(children);
        section.appendChild(memoryTree);
        memoryParent.setAttribute("aria-controls", /** @type {string} */ (memoryTree.getAttribute("id")));
        contextPromoted = element(doc, "div", "settings-memory-promoted");
        const context = childPages.find((child) => child.id === "context-awareness");
        contextPromoted.appendChild(link(context, "settings-rail-link"));
        section.appendChild(contextPromoted);
      }
      if (group.id === "tools") section.appendChild(extensions);
      nav.appendChild(section);
    }
    function showDirectory(open) {
      directoryOpen = open;
      toggle.setAttribute("aria-expanded", String(open));
      nav.setAttribute("data-expanded", String(open));
      const memorySelected = MEMORY_PAGES.includes(current.pageId);
      const extensionsSelected = current.id === "extensions" || current.id === "devices-extensions";
      const parentId = memorySelected ? "memory" : PAGES[current.pageId]?.parent || current.pageId || current.legacySection;
      const active = extensionsSelected ? "tools" : groups.find(({ group }) =>
        group.pages.some((item) => item.id === parentId))?.group.id || "browser";
      for (const { group, section, topic } of groups) {
        section.hidden = !open && group.id !== active;
        if (group.id === active) topic.setAttribute("aria-current", "location");
        else topic.removeAttribute("aria-current");
      }
      const expanded = open || memorySelected;
      memoryParent.setAttribute("aria-expanded", String(expanded));
      for (const [node, shown] of [[memoryTree, expanded], [contextPromoted, !expanded]]) {
        node.setAttribute("aria-hidden", String(!shown));
        node.inert = !shown;
      }
      extensions.className = "ui-row settings-rail-link settings-rail-extension" + (extensionsSelected ? " is-selected" : "");
      if (extensionsSelected) extensions.setAttribute("aria-current", "page");
      else extensions.removeAttribute("aria-current");
      for (const { node, id, parent } of links) {
        const selected = parent ? memorySelected : current.pageId === id || PAGES[current.pageId]?.parent === id;
        node.className = node.className.replace(/ is-selected\b/g, "") + (selected ? " is-selected" : "");
        if (!parent && current.pageId === id) node.setAttribute("aria-current", "page");
        else node.removeAttribute("aria-current");
      }
    }
    function closeDirectory() {
      if (directoryOpen) showDirectory(false);
    }
    function dismissOutside(event) {
      if (directoryOpen && !nav.contains(event.target) && !toggle.contains(event.target)) closeDirectory();
    }
    scope.listen(toggle, "click", () => {
      search.close();
      showDirectory(!directoryOpen);
    });
    scope.listen(doc, "pointerdown", dismissOutside);
    scope.listen(doc, "focusin", dismissOutside);
    scope.listen(doc, "keydown", (event) => {
      if (!directoryOpen || event.key !== "Escape" || composing(event)) return;
      event.preventDefault();
      closeDirectory();
      toggle.focus();
    });
    function update(next) {
      current = next;
      showDirectory(false);
    }
    update(route);
    return { search, update };
  }

  /**
   * env.mountPage(route, context) renders the current page into context.main and may return a disposer.
   * context.signal is aborted before the old page is removed. Register subscriptions and controls with context.own.
   * Optional env.navigate and env.mountLegacy provide the integration's history and management surfaces.
   */
  function mount(rootNode, env, inputRoute = env.win.location.hash) {
    const { win } = env;
    const doc = env.doc || rootNode.ownerDocument;
    const { PAGES, PROTECTED_PATHS, ROW_BY_ID, SECTIONS, resolveRoute } = catalog();
    const scope = lifetime();
    const shell = element(doc, "div", "settings-workspace");
    const frame = element(doc, "div", "settings-frame");
    const jumps = element(doc, "nav", "settings-jumps", { "aria-label": "이 페이지에서" });
    const scroller = element(doc, "div", "settings-scroller");
    frame.appendChild(jumps);
    frame.appendChild(scroller);
    let route = routeFor(inputRoute);
    let currentKey = "";
    let pageScope = lifetime();
    let main;
    let currentHighlight = () => {};
    const reduceMotion = () => Boolean(win.matchMedia?.("(prefers-reduced-motion: reduce)").matches);
    const isDocument = (destination) => {
      if (win.top !== win) return false;
      const path = win.location.pathname?.split("/").at(-1) || "settings.html";
      if (destination.kind === "compat") return path === "settings.html";
      const protectedPath = Object.hasOwn(PROTECTED_PATHS, destination.pageId) ? PROTECTED_PATHS[destination.pageId] : null;
      return protectedPath ? path === protectedPath.split("#")[0] : path === "settings.html";
    };
    const rail = attachRail(doc, scope, shell, navigate, env, route);
    shell.appendChild(frame);
    rootNode.appendChild(shell);

    function findDescendant(node, id) {
      for (const child of Array.from(/** @type {HTMLCollectionOf<HTMLElement>} */ (node.children))) {
        if (child.getAttribute("id") === id) return child;
        const match = findDescendant(child, id);
        if (match) return match;
      }
      return null;
    }

    function scrollTo(node, block) {
      for (let parent = /** @type {HTMLElement | null} */ (node.parentNode); parent && parent !== frame; parent = /** @type {HTMLElement | null} */ (parent.parentNode)) {
        if (parent.tagName === "DETAILS") /** @type {HTMLDetailsElement} */ (parent).open = true;
      }
      node.scrollIntoView?.({ block, behavior: reduceMotion() ? "instant" : "smooth" });
    }

    function focusDestination(destination) {
      currentHighlight();
      const id = destination.rowId ? ROW_BY_ID[destination.rowId].mountTarget : destination.sectionId ? `settings-section-${destination.sectionId}` : null;
      if (!id) return;
      const { signal } = pageScope;
      let timer;
      let highlighted;
      const clear = () => {
        win.clearTimeout(timer);
        highlighted?.removeAttribute("data-highlighted");
      };
      currentHighlight = clear;
      function find(remaining) {
        if (signal.aborted) return;
        const targetEntry = destination.rowId ? ROW_BY_ID[destination.rowId] : null;
        if (targetEntry?.featureCondition && env.isAvailable && !env.isAvailable(targetEntry.featureCondition)) return;
        highlighted = findDescendant(main, id);
        if (highlighted?.hidden) return;
        if (highlighted) {
          scrollTo(highlighted, "center");
          if (destination.rowId) highlighted.focus({ preventScroll: true });
          highlighted.setAttribute("data-highlighted", "true");
          timer = win.setTimeout(clear, 2250);
        } else if (remaining > 1) timer = win.setTimeout(() => find(remaining - 1), 50);
      }
      find(40);
    }

    function render(current) {
      if (scope.signal.aborted || !isDocument(current)) return;
      const key = current.kind === "compat" ? `legacy/${current.id}` : `${current.pageId}/${current.tabId || ""}/${current.origin || ""}`;
      route = current;
      if (key === currentKey) { focusDestination(current); return; }
      currentKey = key;
      currentHighlight();
      pageScope.dispose();
      const rendering = pageScope = lifetime();
      rail.update(route);
      const entry = route.kind === "page" ? PAGES[route.pageId] : null;
      main = element(doc, "main", `settings-content${entry?.detail ? " settings-content-wide" : ""}`);
      replace(scroller, main);
      scroller.scrollTop = 0;
      replace(jumps);
      jumps.hidden = true;
      if (entry) {
        const title = element(doc, "h1", "settings-content-title", {}, entry.title || entry.label);
        if (entry.parent) {
          const parent = resolveRoute(entry.parent);
          const back = element(doc, "a", "", { href: parent.href }, PAGES[entry.parent].label);
          const breadcrumb = element(doc, "nav", "settings-breadcrumb", { "aria-label": "상위 설정" });
          breadcrumb.appendChild(element(doc, "span", "", { "aria-hidden": "true" }, "‹ "));
          breadcrumb.appendChild(back);
          rendering.listen(back, "click", (event) => {
            if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.button > 0) return;
            event.preventDefault();
            return navigate(parent);
          });
          main.appendChild(breadcrumb);
        }
        main.appendChild(title);
        if (entry.tabs) {
          const tabs = element(doc, "nav", "settings-tabs", { "aria-label": entry.label });
          for (const tab of entry.tabs) {
            const target = resolveRoute(`${entry.id}/${tab.id}`);
            const link = element(doc, "a", "settings-tab", { href: target.href }, tab.label);
            if (tab.id === current.tabId) link.setAttribute("aria-current", "page");
            rendering.listen(link, "click", (event) => {
              if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.button > 0) return;
              event.preventDefault();
              return navigate(target);
            });
            tabs.appendChild(link);
          }
          main.appendChild(tabs);
        }
      }

      const named = new Map();
      const jumpButtons = new Map();
      function activeJump() {
        if (jumps.hidden) return;
        const top = scroller.getBoundingClientRect().top;
        const atEnd = scroller.scrollTop > 0 && scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 1;
        let active = jumpButtons.keys().next().value;
        for (const [id, section] of named) {
          if (!atEnd && section.getBoundingClientRect().top > top + scroller.clientHeight / 3) break;
          active = id;
        }
        for (const [id, trigger] of jumpButtons) {
          if (id === active) trigger.setAttribute("aria-current", "location");
          else trigger.removeAttribute("aria-current");
        }
      }
      function refreshJumps() {
        jumps.hidden = frame.clientWidth < 720 || named.size < 2;
        activeJump();
      }
      rendering.listen(scroller, "scroll", activeJump, { passive: true });
      if (win.ResizeObserver) {
        const observer = new win.ResizeObserver(refreshJumps);
        observer.observe(frame);
        rendering.own(() => observer.disconnect());
      } else rendering.listen(win, "resize", refreshJumps);

      function section(id) {
        if (rendering.signal.aborted) return null;
        const spec = SECTIONS.find((part) => part.pageId === current.pageId && part.tabId === current.tabId && part.id === id);
        if (!spec) throw new RangeError(`Unknown settings section ${id}`);
        const node = element(doc, "section", "settings-content-section", { id: `settings-section-${id}` });
        if (spec.title) {
          const headingId = `settings-section-label-${id}`;
          node.setAttribute("aria-labelledby", headingId);
          node.appendChild(element(doc, "h2", "settings-content-heading", { id: headingId }, spec.title));
        }
        main.appendChild(node);
        if (spec.title) {
          named.set(id, node);
          const jump = button(doc, spec.title, "settings-jump", { title: spec.title });
          jumpButtons.set(id, jump);
          rendering.listen(jump, "click", () => scrollTo(node, "start"));
          jumps.appendChild(jump);
          refreshJumps();
        }
        return node;
      }

      const context = { doc, main, section, signal: rendering.signal, own: rendering.own, navigate,
        setWide(wide) { if (!rendering.signal.aborted) main.classList.toggle("settings-content-wide", Boolean(wide)); } };
      const renderer = current.kind === "compat" ? env.mountLegacy : env.mountPage;
      try {
        const result = renderer?.(current, context);
        if (result?.then) void Promise.resolve(result).then((mounted) => rendering.own(cleanupFrom(mounted)))
          .catch((error) => { if (!rendering.signal.aborted) env.onError?.(error); });
        else rendering.own(cleanupFrom(result));
      } catch (error) {
        rendering.dispose();
        throw error;
      }
      focusDestination(current);
    }

    const pendingAnchorKey = "naru.settings.destination";
    function navigate(input) {
      if (scope.signal.aborted) return;
      const destination = routeFor(input);
      if (env.navigate) return env.navigate(destination);
      if (!isDocument(destination)) {
        // A one-use destination hint contains only a static catalog ID. The protected document loads its own data.
        if (destination.rowId || destination.sectionId) {
          try { win.sessionStorage?.setItem(pendingAnchorKey, JSON.stringify(historyState(destination).naruSettings)); } catch { /* storage disabled */ }
        }
        win.location.assign(destination.href);
        return;
      }
      const fragment = destination.href?.split("#")[1];
      if (fragment && win.history) win.history.pushState(historyState(destination), "", `#${fragment}`);
      render(destination);
    }

    function fromLocation() {
      const path = win.location.pathname?.split("/").at(-1);
      const protectedId = Object.keys(PROTECTED_PATHS).find((id) => PROTECTED_PATHS[id] === `${path}${win.location.hash}`);
      const destination = routeFor(protectedId || win.location.hash);
      const state = win.history?.state?.naruSettings;
      if (state && state.pageId === destination.pageId && state.tabId === destination.tabId && state.sectionId === destination.sectionId) return routeFor({ ...destination, rowId: state.rowId });
      return destination;
    }
    scope.listen(win, "popstate", () => render(fromLocation()));
    scope.listen(win, "hashchange", () => render(fromLocation()));
    scope.own(() => {
      try { currentHighlight(); pageScope.dispose(); }
      finally { shell.parentNode?.removeChild(shell); }
    });

    if (inputRoute === win.location.hash) route = fromLocation();
    if (route.replace && isDocument(route) && win.history) {
      win.history.replaceState(historyState(route), "", `#${route.href.split("#")[1]}`);
    }
    if (route.kind === "page" && isDocument(route)) {
      try {
        const saved = win.sessionStorage?.getItem(pendingAnchorKey);
        if (saved) {
          win.sessionStorage.removeItem(pendingAnchorKey);
          const hint = JSON.parse(saved);
          if (hint.pageId === route.pageId && Object.hasOwn(PROTECTED_PATHS, route.pageId)) route = routeFor(hint);
        }
      } catch { /* a stale or malformed hint has no effect */ }
    }
    if (isDocument(route)) render(route);
    else if (route.href && route.kind === "page" && win.top === win) navigate(route);
    return { el: shell, search: rail.search, navigate, setRoute(input) { render(routeFor(input)); }, dispose: scope.dispose };
  }

  const api = Object.freeze({ mount, createRow, createSwitch, createSelect, createSegment, createModal, createFaq, createCopy,
    createShortcutCapture, createSearch });
  if (typeof module === "object" && module.exports) module.exports = api;
  else globals.NaruSettingsUI = api;
})(globalThis);
