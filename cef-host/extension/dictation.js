// Local speech recognition for the composer. No audio leaves the recognizer.
(function (root) {
  "use strict";

  const NEEDS_LOCAL = "이 환경에서 로컬 음성 인식을 사용할 수 없습니다. Windows 11의 음성 액세스를 사용할 수 있습니다.";
  const NEEDS_LANGUAGE = "이 언어의 로컬 음성 인식이 준비되지 않았습니다. Windows 11의 음성 액세스를 사용할 수 있습니다.";
  const PERMISSION = "마이크를 사용할 수 없습니다. Windows와 나루의 마이크 권한을 확인하세요.";
  const FAILED = "음성 입력을 시작하거나 완료하지 못했습니다.";
  const INSTALLABLE = "이 언어의 로컬 음성 인식 언어 팩을 설치할 수 있습니다. 설치는 직접 누를 때만 진행합니다.";
  const INSTALLING = "로컬 언어 팩을 설치하는 중입니다.";
  const INSTALLED = "언어 팩을 설치했습니다. 음성 입력을 눌러 시작하세요.";
  const INSTALL_FAILED = "언어 팩을 설치하지 못했습니다.";
  const NO_SPEECH = "인식한 음성이 없습니다.";

  function insertAtCaret(input, transcript) {
    const value = String(input.value || "");
    const caret = Number.isInteger(input.selectionEnd) ? input.selectionEnd : value.length;
    const before = value.slice(0, caret);
    const after = value.slice(caret);
    const left = before && !/\s$/u.test(before) ? " " : "";
    const right = after && !/^[\s.,!?;:…)]/u.test(after) ? " " : "";
    const limit = Number(input.maxLength ?? input.getAttribute("maxlength") ?? -1);
    const room = limit >= 0 ? Math.max(0, limit - value.length - left.length - right.length) : transcript.length;
    let text = transcript.slice(0, room).trimEnd();
    if (/[\uD800-\uDBFF]$/u.test(text)) text = text.slice(0, -1);
    if (!text) return false;
    const added = left + text + right;
    if (typeof input.setRangeText === "function") input.setRangeText(added, caret, caret, "end");
    else {
      input.value = before + added + after;
      if (typeof input.setSelectionRange === "function") input.setSelectionRange(caret + added.length, caret + added.length);
    }
    return true;
  }

  function createDictation(doc, opts) {
    const win = opts.win || root;
    const input = opts.input;
    const button = doc.createElement("button");
    button.className = "ui-button ui-button--icon ui-button--sm";
    button.setAttribute("type", "button");
    button.setAttribute("data-role", "dictation");
    const icon = opts.icon ? opts.icon() : null;
    if (icon) button.appendChild(icon);

    const status = doc.createElement("p");
    status.className = "composer-note";
    status.setAttribute("data-role", "dictation-status");
    status.setAttribute("role", "status");

    let key = null;
    let enabled = false;
    let run = null;
    let message = "";
    let action = null; // { label, run } shown only after a state that the person can act on.
    const actionButton = doc.createElement("button");
    actionButton.className = "ui-button ui-button--sm";
    actionButton.setAttribute("type", "button");
    actionButton.setAttribute("data-role", "dictation-action");
    actionButton.addEventListener("click", () => {
      const next = action;
      if (!next || run) return;
      action = null;
      return next.run();
    });

    function paint() {
      const label = !run ? "음성 입력" : run.phase === "checking" || run.phase === "installing" ? "음성 입력 취소" : "음성 입력 중지";
      if (!icon) button.textContent = label;
      button.setAttribute("aria-label", label);
      button.setAttribute("title", label);
      button.setAttribute("aria-pressed", String(!!run));
      button.disabled = !enabled || run?.phase === "stopping";
      button.hidden = !enabled;
      if (status.textContent !== message) status.textContent = message;
      const shown = enabled && !run && action;
      if (shown) {
        actionButton.textContent = action.label;
        if (actionButton.parentNode !== status) status.appendChild(actionButton);
      } else if (actionButton.parentNode === status) status.removeChild(actionButton);
      status.hidden = !enabled || !message;
    }

    function cancel() {
      const previous = run;
      run = null; // Abort may synchronously deliver error/end. Its results cannot be reused.
      message = "";
      action = null;
      if (previous?.recognizer) {
        try { previous.recognizer.abort(); } catch { /* the device already stopped */ }
      }
      paint();
    }

    function finish(current, reason = "", /** @type {any} */ nextAction = null) {
      if (run !== current) return;
      run = null;
      const retry = { label: "다시 시도", run: start };
      action = nextAction;
      if (reason) {
        message = reason;
        if (!action && reason !== NEEDS_LOCAL && reason !== NEEDS_LANGUAGE) action = retry;
      }
      else if (!current.results.size) { message = NO_SPEECH; action = retry; }
      else if (!current.results.size) message = NO_SPEECH;
      else {
        const transcript = [...current.results.entries()].sort(([a], [b]) => a - b).map(([, text]) => text).join(" ");
        if (enabled && insertAtCaret(input, transcript)) {
          message = "받아쓴 내용을 초안에 넣었습니다.";
          if (opts.onInput) opts.onInput();
        } else message = "작성기 글자 수 한도에 도달했습니다.";
      }
      if (current.focusAfter && enabled && typeof input.focus === "function") input.focus();
      paint();
    }

    function stop() {
      const current = run;
      if (!current) return;
      if (current.phase === "checking" || current.phase === "installing") { cancel(); return; }
      if (current.phase === "stopping") return;
      current.phase = "stopping";
      current.focusAfter = true;
      message = "음성 입력을 마치는 중입니다.";
      paint();
      try { current.recognizer.stop(); }
      catch {
        // Stop might race the engine naturally ending. Invalidate before aborting.
        finish(current, FAILED);
        try { current.recognizer.abort(); } catch { /* already stopped */ }
      }
    }

    async function install(Recognizer, lang) {
      if (!enabled || run || doc.visibilityState === "hidden") return;
      const current = { phase: "installing", recognizer: null, results: new Map(), focusAfter: false };
      run = current;
      action = null;
      message = INSTALLING;
      paint();
      let ok = false;
      try { ok = (await Recognizer.install({ langs: [lang], processLocally: true })) === true; }
      catch { ok = false; }
      if (run !== current) return;
      if (ok) { finish(current, INSTALLED); action = null; paint(); }
      else finish(current, INSTALL_FAILED, { label: "설치 다시 시도", run: () => install(Recognizer, lang) });
    }

    async function start() {
      if (!enabled || run || doc.visibilityState === "hidden") return;
      action = null;
      const Recognizer = win.SpeechRecognition || win.webkitSpeechRecognition;
      if (typeof Recognizer !== "function" || typeof Recognizer.available !== "function" || !("processLocally" in Recognizer.prototype)) {
        message = NEEDS_LOCAL;
        action = null;
        paint();
        return;
      }
      const lang = win.navigator?.language || "ko-KR";
      const current = { phase: "checking", /** @type {any} */ recognizer: null, results: new Map(), focusAfter: false };
      run = current;
      message = "로컬 음성 인식을 확인하는 중입니다.";
      paint();

      let availability;
      try { availability = await Recognizer.available({ langs: [lang], processLocally: true }); }
      catch { availability = "unavailable"; }
      if (run !== current) return;
      if (availability !== "available") {
        if (availability === "downloadable" && typeof Recognizer.install === "function") {
          finish(current, INSTALLABLE, { label: "언어 팩 설치", run: () => install(Recognizer, lang) });
        } else if (availability === "downloading") finish(current, NEEDS_LANGUAGE, { label: "다시 확인", run: start });
        else finish(current, availability === "downloadable" ? NEEDS_LANGUAGE : NEEDS_LOCAL);
        return;
      }

      try {
        const recognizer = new Recognizer();
        recognizer.processLocally = true;
        if (recognizer.processLocally !== true) { finish(current, NEEDS_LOCAL); return; }
        recognizer.lang = lang;
        recognizer.continuous = true;
        recognizer.interimResults = false;
        current.recognizer = recognizer;
        current.phase = "starting";
        message = "마이크를 여는 중입니다.";
        recognizer.onstart = () => {
          if (run !== current || current.phase === "stopping") return;
          current.phase = "listening";
          message = "듣는 중입니다. 끝나면 음성 입력 중지를 누르세요.";
          paint();
        };
        recognizer.onresult = (event) => {
          if (run !== current || !enabled) return;
          for (let i = event.resultIndex; i < event.results.length; i += 1) {
            const result = event.results[i];
            const text = typeof result[0]?.transcript === "string" ? result[0].transcript.trim() : "";
            if (result.isFinal && text) current.results.set(i, text);
          }
        };
        recognizer.onend = () => finish(current);
        recognizer.onerror = (event) => {
          const code = event?.error;
          if (code === "no-speech" && current.results.size) { finish(current); return; }
          finish(current, code === "not-allowed" || code === "service-not-allowed" || code === "audio-capture" ? PERMISSION
            : code === "language-not-supported" ? NEEDS_LANGUAGE : code === "no-speech" ? NO_SPEECH : FAILED);
        };
        paint();
        recognizer.start();
      } catch {
        finish(current, FAILED);
        try { (/** @type {any} */ (current)).recognizer?.abort(); } catch { /* already stopped */ }
      }
    }

    button.addEventListener("click", () => {
      if (run) stop();
      else return start();
    });
    if (typeof doc.addEventListener === "function") {
      doc.addEventListener("keydown", (event) => {
        if (event.key !== "Escape" || event.isComposing || event.defaultPrevented || !run) return;
        event.preventDefault();
        event.stopImmediatePropagation?.();
        cancel();
      }, true);
      doc.addEventListener("visibilitychange", () => {
        if (doc.visibilityState === "hidden") cancel();
      });
    }
    if (typeof win.addEventListener === "function") win.addEventListener("pagehide", cancel);
    paint();

    return {
      button, status, cancel,
      render({ key: nextKey, enabled: nextEnabled }) {
        if (key === nextKey && enabled === (nextEnabled === true)) return;
        const changed = key !== nextKey || (enabled && !nextEnabled);
        key = nextKey;
        enabled = nextEnabled === true;
        if (changed) cancel();
        else paint();
      },
    };
  }

  const api = { createDictation };
  (/** @type {any} */ (root)).NaruDictation = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
