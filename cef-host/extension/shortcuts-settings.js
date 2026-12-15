// Shortcut editor UI component for Naru Settings (appearance section).
// Communicates strictly with GET/POST /v1/shortcuts (RestrictedPage::Settings).
// Builds all DOM via createElement + textContent (zero HTML sinks).
(function (root) {
  "use strict";
  const r = /** @type {any} */ (root);

  /**
   * @template {keyof HTMLElementTagNameMap} Tag
   * @param {Document} doc
   * @param {Tag} tag
   * @param {any} [opts]
   * @param {any[]} [children]
   */
  function el(doc, tag, opts, children) {
    const node = doc.createElement(tag);
    if (opts && opts.cls) node.className = opts.cls;
    if (opts && opts.text !== undefined) node.textContent = String(opts.text);
    if (opts && opts.attrs) {
      for (const [k, v] of Object.entries(opts.attrs)) {
        if (v !== undefined && v !== null) node.setAttribute(k, String(v));
      }
    }
    if (Array.isArray(children)) {
      for (const child of children) {
        if (child) node.appendChild(child);
      }
    }
    return node;
  }

  /** @param {any} parent @param {any[]} nodes */
  function setChildren(parent, nodes) {
    const valid = nodes.filter(Boolean);
    if (typeof parent.replaceChildren === "function") {
      parent.replaceChildren(...valid);
      return;
    }
    while (parent.children && parent.children.length > 0) {
      parent.removeChild(parent.children[parent.children.length - 1]);
    }
    for (const node of valid) {
      parent.appendChild(node);
    }
  }

  const CODE_LABELS = /** @type {Record<string, string>} */ ({
    ArrowLeft: "←",
    ArrowRight: "→",
    ArrowUp: "↑",
    ArrowDown: "↓",
    Backslash: "\\",
    Equal: "=",
    Minus: "-",
    BracketLeft: "[",
    BracketRight: "]",
    Semicolon: ";",
    Quote: "'",
    Comma: ",",
    Period: ".",
    Slash: "/",
    Space: "Space",
    Escape: "Esc",
    Delete: "Del",
    Backspace: "Backspace",
    PageUp: "PgUp",
    PageDown: "PgDn",
  });

  const MODIFIER_ONLY_CODES = new Set([
    "ControlLeft", "ControlRight",
    "ShiftLeft", "ShiftRight",
    "AltLeft", "AltRight",
    "MetaLeft", "MetaRight",
  ]);

  /** @param {any} chord */
  function formatChord(chord) {
    if (!chord || !chord.code) return "지정 안 됨";
    const parts = [];
    if (chord.ctrl) parts.push("Ctrl");
    if (chord.alt) parts.push("Alt");
    if (chord.shift) parts.push("Shift");
    let keyLabel = String(chord.code);
    if (keyLabel.startsWith("Key") && keyLabel.length === 4) {
      keyLabel = keyLabel.slice(3);
    } else if (keyLabel.startsWith("Digit") && keyLabel.length === 6) {
      keyLabel = keyLabel.slice(5);
    } else if (CODE_LABELS[keyLabel]) {
      keyLabel = CODE_LABELS[keyLabel];
    }
    parts.push(keyLabel);
    return parts.join(" + ");
  }

  /** @param {any} event */
  function eventToChord(event) {
    if (!event || !event.code || MODIFIER_ONLY_CODES.has(event.code)) {
      return null;
    }
    if (event.metaKey) return null;
    return {
      ctrl: Boolean(event.ctrlKey),
      alt: Boolean(event.altKey),
      shift: Boolean(event.shiftKey),
      code: String(event.code),
    };
  }

  /** @param {Document} doc @param {any} env @param {{compact?: boolean, command?: string}} [options] */
  function create(doc, env, options = {}) {
    if (options.compact || options.command) return createCompact(doc, env, options.command);
    /** @type {any[]} */
    let items = [];
    /** @type {string | null} */
    let recordingCommand = null;
    let busy = false;

    const heading = el(doc, "h3", { text: "키보드 단축키" });
    const resetAllBtn = el(doc, "button", {
      cls: "ui-button ui-button--sm",
      text: "모두 기본값으로 복원",
      attrs: { type: "button", "data-role": "shortcuts-reset-all" },
    });
    const header = el(doc, "div", { cls: "shortcuts-head" }, [heading, resetAllBtn]);

    const hint = el(doc, "p", {
      cls: "muted",
      text: "'변경'을 누르고 원하는 키 조합을 입력하면 바로 적용됩니다.",
    });

    const notice = el(doc, "p", {
      cls: "notice is-error shortcuts-notice",
      attrs: { role: "alert", "data-role": "shortcuts-error" },
    });
    notice.hidden = true;

    const corruptNote = el(doc, "p", {
      cls: "settings-note shortcuts-notice",
      text: "손상된 단축키 설정 파일이 보존되어 기본 단축키로 표시 중입니다. '모두 기본값으로 복원'으로 새로 저장할 수 있습니다.",
      attrs: { role: "status", "data-role": "shortcuts-corrupt-note" },
    });
    corruptNote.hidden = true;

    const list = el(doc, "ul", { cls: "shortcuts-list", attrs: { "data-role": "shortcuts-list" } });
    const rootEl = el(doc, "div", { cls: "shortcuts-editor", attrs: { "data-role": "shortcuts-editor" } }, [
      header,
      hint,
      corruptNote,
      notice,
      list,
    ]);

    /** @param {string} msg */
    function showError(msg) {
      notice.textContent = msg || "";
      notice.hidden = !msg;
    }

    /** @param {string} method @param {Record<string, unknown>} [body] */
    async function callShortcuts(method, body) {
      if (!env || typeof env.api !== "function") return null;
      return env.api(method, "/v1/shortcuts", body);
    }

    /** @param {any} event */
    function isForeignEditableOrHidden(event) {
      if (typeof rootEl.closest === "function" && rootEl.closest("[hidden]")) {
        return true;
      }
      const target = event && event.target;
      if (!target) return false;
      const tag = typeof target.tagName === "string" ? target.tagName.toUpperCase() : "";
      if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable) {
        return true;
      }
      return false;
    }

    /** @param {any} event */
    function handleCaptureKeyDown(event) {
      if (!recordingCommand || !event || event.defaultPrevented) return;
      if (isForeignEditableOrHidden(event)) {
        stopRecording();
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        if (typeof event.stopPropagation === "function") event.stopPropagation();
        stopRecording();
        return;
      }
      const chord = eventToChord(event);
      if (!chord) return;
      event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      void saveBinding(recordingCommand, chord);
    }

    /** @param {string | null} nextCmd */
    function setRecording(nextCmd) {
      const normalized = nextCmd || null;
      if (recordingCommand === normalized) return;
      const wasRec = recordingCommand !== null;
      const nowRec = normalized !== null;
      recordingCommand = normalized;
      if (wasRec !== nowRec) {
        if (nowRec) {
          if (typeof doc.addEventListener === "function") {
            doc.addEventListener("keydown", handleCaptureKeyDown, true);
          }
        } else if (typeof doc.removeEventListener === "function") {
          doc.removeEventListener("keydown", handleCaptureKeyDown, true);
        }
        void callShortcuts("POST", { action: "recording", active: nowRec }).catch(() => {});
      }
    }

    function stopRecording() {
      if (recordingCommand === null) return;
      setRecording(null);
      render();
    }

    const hostWin = (env && env.win) || r.window;
    if (hostWin && typeof hostWin.addEventListener === "function") {
      hostWin.addEventListener("pagehide", () => {
        if (recordingCommand !== null) {
          setRecording(null);
        }
      });
      hostWin.addEventListener("hashchange", () => {
        if (recordingCommand !== null) stopRecording();
      });
      hostWin.addEventListener("blur", () => {
        if (recordingCommand !== null) stopRecording();
      });
    }
    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("visibilitychange", () => {
        if (doc.hidden && recordingCommand !== null) stopRecording();
      });
    }

    /** @param {string} command @param {any} chord */
    async function saveBinding(command, chord) {
      if (busy) return;
      busy = true;
      showError("");
      try {
        const reply = await callShortcuts("POST", { action: "set", command, chord });
        if (reply && reply.json && reply.json.ok) {
          items = Array.isArray(reply.json.shortcuts) ? reply.json.shortcuts : items;
          corruptNote.hidden = !reply.json.corrupt_preserved;
          setRecording(null);
        } else {
          showError((reply && reply.json && reply.json.error) || "단축키를 저장하지 못했습니다.");
        }
      } catch (err) {
        showError((err && /** @type {any} */ (err).message) || "단축키 저장 중 오류가 발생했습니다.");
      } finally {
        busy = false;
        render();
      }
    }

    /** @param {string} command */
    async function resetOne(command) {
      if (busy) return;
      busy = true;
      showError("");
      try {
        const reply = await callShortcuts("POST", { action: "reset_one", command });
        if (reply && reply.json && reply.json.ok) {
          items = Array.isArray(reply.json.shortcuts) ? reply.json.shortcuts : items;
          corruptNote.hidden = !reply.json.corrupt_preserved;
          setRecording(null);
        } else {
          showError((reply && reply.json && reply.json.error) || "기본값 복원에 실패했습니다.");
        }
      } catch (err) {
        showError((err && /** @type {any} */ (err).message) || "단축키 복원 중 오류가 발생했습니다.");
      } finally {
        busy = false;
        render();
      }
    }

    resetAllBtn.addEventListener("click", async () => {
      if (busy) return;
      busy = true;
      showError("");
      try {
        const reply = await callShortcuts("POST", { action: "reset_all" });
        if (reply && reply.json && reply.json.ok) {
          items = Array.isArray(reply.json.shortcuts) ? reply.json.shortcuts : items;
          corruptNote.hidden = true;
          setRecording(null);
        } else {
          showError((reply && reply.json && reply.json.error) || "모두 기본값으로 복원하지 못했습니다.");
        }
      } catch (err) {
        showError((err && /** @type {any} */ (err).message) || "단축키 복원 중 오류가 발생했습니다.");
      } finally {
        busy = false;
        render();
      }
    });

    function render() {
      /** @type {any} */
      let focusTarget = null;
      const nodes = items.map((item) => {
        const isRec = recordingCommand === item.command;
        const label = el(doc, "span", { cls: "shortcuts-label", text: item.label || item.command });
        const kbd = el(doc, "kbd", {
          cls: "shortcuts-kbd" + (isRec ? " is-recording" : ""),
          text: isRec ? "새 키 조합 입력... (Esc 취소)" : formatChord(item.chord),
          attrs: { "data-role": "shortcut-kbd" },
        });

        const editBtn = el(doc, "button", {
          cls: "ui-button ui-button--sm",
          text: isRec ? "취소" : "변경",
          attrs: {
            type: "button",
            "data-role": "shortcut-edit",
            "data-command": item.command,
          },
        });
        editBtn.disabled = busy;
        if (isRec) focusTarget = editBtn;
        editBtn.addEventListener("click", () => {
          showError("");
          setRecording(isRec ? null : item.command);
          render();
        });
        editBtn.addEventListener("keydown", (/** @type {any} */ event) => {
          if (recordingCommand !== item.command || !event || event.defaultPrevented) return;
          if (event.key === "Escape") {
            event.preventDefault();
            stopRecording();
            return;
          }
          const chord = eventToChord(event);
          if (!chord) return;
          event.preventDefault();
          return saveBinding(item.command, chord);
        });

        const clearBtn = el(doc, "button", {
          cls: "ui-button ui-button--sm",
          text: "지우기",
          attrs: { type: "button", "data-role": "shortcut-clear", "data-command": item.command },
        });
        clearBtn.disabled = busy || !item.chord;
        clearBtn.addEventListener("click", () => saveBinding(item.command, null));

        const resetBtn = el(doc, "button", {
          cls: "ui-button ui-button--sm",
          text: "기본값",
          attrs: { type: "button", "data-role": "shortcut-reset", "data-command": item.command },
        });
        const sameAsDefault = JSON.stringify(item.chord || null) === JSON.stringify(item.default_chord || null);
        resetBtn.disabled = busy || sameAsDefault;
        resetBtn.addEventListener("click", () => resetOne(item.command));

        const actions = el(doc, "div", { cls: "shortcuts-actions" }, [editBtn, clearBtn, resetBtn]);
        return el(doc, "li", {
          cls: "shortcuts-row",
          attrs: { "data-role": "shortcut-row", "data-command": item.command },
        }, [label, kbd, actions]);
      });
      setChildren(list, nodes);
      if (focusTarget && typeof focusTarget.focus === "function") {
        focusTarget.focus();
      }
    }

    async function load() {
      try {
        const reply = await callShortcuts("GET");
        if (reply && reply.json && reply.json.ok) {
          items = Array.isArray(reply.json.shortcuts) ? reply.json.shortcuts : [];
          corruptNote.hidden = !reply.json.corrupt_preserved;
          showError("");
          render();
        }
      } catch {
        // Standalone unit tests without /v1/shortcuts handler keep empty list gracefully.
      }
    }

    return { el: rootEl, load, render, stopRecording };
  }

  /** @param {Document} doc @param {any} env @param {string} [command] */
  function createCompact(doc, env, command) {
    const ui = r.NaruSettingsUI || (typeof require === "function" ? require("./settings-ui.js") : null);
    const catalog = r.NaruSettingsCatalog || (typeof require === "function" ? require("./settings-catalog.js") : null);
    const win = env.win || r.window;
    const specs = command
      ? catalog.ROWS.filter((/** @type {any} */ row) => row.pageId === "mini-popup" && row.shortcutCommand === command)
      : catalog.ROWS.filter((/** @type {any} */ row) => row.sectionId === "keyboard-shortcuts" && row.shortcutCommand);
    if (!specs.length) throw new RangeError("알 수 없는 단축키 명령입니다.");
    const resetSpec = catalog.ROW_BY_ID[command ? "reset-mini-popup-shortcut" : "reset-shortcuts"];
    const notice = el(doc, "p", { cls: "notice is-error shortcuts-notice", attrs: {
      role: "alert", "data-role": "shortcuts-error",
    } });
    const corruptNote = el(doc, "p", {
      cls: "settings-note shortcuts-notice",
      text: "손상된 단축키 설정 파일이 보존되어 기본 단축키로 표시 중입니다.",
      attrs: { role: "status", "data-role": "shortcuts-corrupt-note" },
    });
    notice.hidden = true;
    corruptNote.hidden = true;
    const card = el(doc, "div", { cls: "ui-settings-card" });
    const rootEl = el(doc, "div", { attrs: { "data-role": "shortcuts-editor" } }, [corruptNote, notice, card]);
    let disposed = false;
    let busy = false;
    let readVersion = 0;
    /** @type {Map<string, any>} */
    let items = new Map();

    /** @param {string} method @param {any} body @param {string} failure */
    async function request(method, body, failure) {
      const reply = await env.api(method, "/v1/shortcuts", body);
      if (reply?.ok === false || reply?.status >= 400 || reply?.json?.ok !== true) {
        const error = reply?.json?.error;
        throw new Error(typeof error === "string" && error ? error : failure);
      }
      return reply.json;
    }

    /** @param {any} snapshot */
    function readSnapshot(snapshot) {
      if (!Array.isArray(snapshot.shortcuts)) throw new Error("단축키 목록을 확인할 수 없습니다.");
      const next = new Map(snapshot.shortcuts.map((/** @type {any} */ item) => [item?.command, item]));
      for (const spec of specs) {
        const item = next.get(spec.shortcutCommand);
        if (!item || !Object.hasOwn(item, "chord") || !Object.hasOwn(item, "default_chord")) {
          throw new Error("단축키 목록을 확인할 수 없습니다.");
        }
      }
      if (disposed) return;
      items = next;
      corruptNote.hidden = !snapshot.corrupt_preserved;
      render();
    }

    /** @param {any} payload @param {string} failure */
    async function change(payload, failure) {
      if (disposed || busy) throw new Error(failure);
      readVersion++;
      busy = true;
      render();
      try {
        readSnapshot(await request("POST", payload, failure));
      } finally {
        busy = false;
        if (!disposed) render();
      }
    }

    const captures = specs.map((/** @type {any} */ spec) => {
      const shortcut = spec.shortcutCommand;
      const capture = ui.createShortcutCapture(doc, {
        win, label: spec.label, value: null, shortcuts: api,
        async setRecording(/** @type {boolean} */ active) {
          const reply = await request("POST", { action: "recording", active }, "단축키 입력 상태를 변경하지 못했습니다.");
          if (reply.recording !== active) throw new Error("단축키 입력 상태를 확인할 수 없습니다.");
        },
        async setBinding(/** @type {any} */ chord) {
          await change({ action: "set", command: shortcut, chord }, "단축키를 저장하지 못했습니다.");
          return items.get(shortcut)?.chord;
        },
        onError(/** @type {any} */ error) { row.setError(error); },
      });
      capture.el.setAttribute("data-role", "shortcut-edit");
      capture.el.setAttribute("data-command", shortcut);
      const row = ui.createRow(doc, spec, { control: capture.el });
      row.el.setAttribute("data-role", "shortcut-row");
      row.el.setAttribute("data-command", shortcut);
      card.appendChild(row.el);
      return { shortcut, capture };
    });

    const resetBtn = el(doc, "button", {
      cls: "ui-button ui-button--outline",
      text: resetSpec.label,
      attrs: { type: "button", "data-role": command ? "shortcut-reset" : "shortcuts-reset-all" },
    });
    const reset = ui.createRow(doc, resetSpec, { control: resetBtn });
    card.appendChild(reset.el);
    resetBtn.addEventListener("click", async () => {
      if (resetBtn.disabled || disposed) return;
      reset.setError(null);
      try {
        await stopRecording();
        await change(command ? { action: "reset_one", command } : { action: "reset_all" }, "기본값으로 복원하지 못했습니다.");
      } catch (error) {
        if (!disposed) reset.setError(error);
      }
    });

    function render() {
      for (const { shortcut, capture } of captures) {
        const item = items.get(shortcut);
        capture.el.disabled = !item;
        if (item) capture.setValue(item.chord);
        else capture.el.textContent = "—";
      }
      const item = command ? items.get(command) : null;
      resetBtn.disabled = busy || !items.size || Boolean(item && formatChord(item.chord) === formatChord(item.default_chord));
    }
    render();

    async function load() {
      if (disposed || busy) return;
      const version = ++readVersion;
      try {
        const snapshot = await request("GET", undefined, "단축키를 불러오지 못했습니다.");
        if (disposed || version !== readVersion) return;
        readSnapshot(snapshot);
        notice.hidden = true;
      } catch (error) {
        if (!disposed && version === readVersion) {
          notice.textContent = error instanceof Error ? error.message : "단축키를 불러오지 못했습니다.";
          notice.hidden = false;
        }
      }
    }

    function stopRecording() {
      return Promise.all(captures.map(({ capture }) => capture.stop()));
    }
    win.addEventListener("hashchange", stopRecording);
    win.addEventListener("pagehide", stopRecording);
    function dispose() {
      if (disposed) return;
      disposed = true;
      win.removeEventListener?.("hashchange", stopRecording);
      win.removeEventListener?.("pagehide", stopRecording);
      for (const { capture } of captures) capture.dispose();
    }
    return { el: rootEl, card, load, render, stopRecording, dispose };
  }

  const api = { create, formatChord, eventToChord };
  r.NaruShortcutsSettings = api;
  if (typeof module === "object" && module && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
