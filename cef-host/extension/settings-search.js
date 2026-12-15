// Use the catalog popover mounted by SettingsUI. Suppress transient IME input as well as IME keys.
(function (root) {
  "use strict";

  /** @param {HTMLInputElement} input */
  function bindComposition(input) {
    let composing = false;
    const start = () => { composing = true; };
    const end = () => { composing = false; };
    /** @param {InputEvent | KeyboardEvent} event */
    const ignore = (event) => {
      if (composing || event.isComposing || ("keyCode" in event && event.keyCode === 229)) {
        event.stopImmediatePropagation();
      }
    };
    input.addEventListener("compositionstart", start, true);
    input.addEventListener("compositionend", end, true);
    input.addEventListener("blur", end, true);
    input.addEventListener("input", ignore, true);
    input.addEventListener("keydown", ignore, true);
    return () => {
      input.removeEventListener?.("compositionstart", start, true);
      input.removeEventListener?.("compositionend", end, true);
      input.removeEventListener?.("blur", end, true);
      input.removeEventListener?.("input", ignore, true);
      input.removeEventListener?.("keydown", ignore, true);
    };
  }

  const api = Object.freeze({ bindComposition });
  if (typeof module === "object" && module.exports) module.exports = api;
  else (/** @type {any} */ (root)).NaruSettingsSearch = api;
})(globalThis);
