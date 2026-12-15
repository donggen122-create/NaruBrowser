// A `visual` code block of an answer (docs/CEF_R5B_OUTPUTS.md, "visual"): the HTML document the model wrote, drawn
// in a sandboxed page of the extension (visual-frame.html). While the answer is still being written there is a
// placeholder; a finished block is an iframe whose height follows its content, with a button that opens it larger.
//
// The embedded page gets the HTML by one message and can send back one thing, its height. Nothing else it posts is
// read, and a message is taken only from the frame it was made for.
(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else (/** @type {any} */ (root)).NaruVisual = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  "use strict";

  const FRAME_PAGE = "visual-frame.html";
  const SANDBOX = "allow-scripts allow-forms";
  const MIN_HEIGHT = 60;
  const MAX_HEIGHT = 1600;
  const START_HEIGHT = 160;
  const MAX_HTML = 512 * 1024;

  const el = (doc, tag, cls, attrs) => {
    const node = doc.createElement(tag);
    if (cls) node.className = cls;
    for (const key of Object.keys(attrs || {})) node.setAttribute(key, attrs[key]);
    return node;
  };

  const clampHeight = (value) => {
    const n = typeof value === "number" && isFinite(value) ? Math.ceil(value) : START_HEIGHT;
    return Math.min(MAX_HEIGHT, Math.max(MIN_HEIGHT, n));
  };

  // The frame and the listener that feeds it. `onHeight(px)` is called with a clamped height.
  function frame(doc, win, html, theme, onHeight) {
    const iframe = el(doc, "iframe", "md-visual-frame", { sandbox: SANDBOX, src: FRAME_PAGE, title: "시각화", "data-role": "md-visual-frame", loading: "lazy", referrerpolicy: "no-referrer" });
    let sent = false;
    const send = () => {
      if (sent || !iframe.contentWindow) return;
      sent = true;
      // The frame has an opaque origin, so the message cannot name one.
      iframe.contentWindow.postMessage({ type: "naru-visual", html, theme: theme || null }, "*");
    };
    const onMessage = (event) => {
      if (!event || event.source !== iframe.contentWindow || !event.data || typeof event.data !== "object") return;
      if (event.data.type === "naru-visual-ready") send();
      else if (event.data.type === "naru-visual-height" && typeof onHeight === "function") onHeight(clampHeight(event.data.height));
    };
    if (win && typeof win.addEventListener === "function") win.addEventListener("message", onMessage);
    // The frame says when it is ready; a frame that loaded before the listener was there is told on `load`.
    iframe.addEventListener("load", send);
    return { iframe, dispose() { if (win && typeof win.removeEventListener === "function") win.removeEventListener("message", onMessage); } };
  }

  // opts: { html, complete, win, theme() -> object | null }
  function create(doc, opts) {
    const options = opts || {};
    const html = typeof options.html === "string" ? options.html.slice(0, MAX_HTML) : "";
    const wrap = el(doc, "div", "md-visual", { "data-role": "md-visual" });
    if (!options.complete || html.trim() === "") {
      wrap.className = "md-visual md-visual--building";
      const note = el(doc, "span", "md-visual-note", { "data-role": "md-visual-building" });
      note.textContent = "시각화를 만드는 중";
      wrap.appendChild(note);
      return wrap;
    }
    const win = options.win || null;
    const theme = typeof options.theme === "function" ? options.theme() : null;
    const inline = frame(doc, win, html, theme, (px) => { inline.iframe.style.height = px + "px"; });
    inline.iframe.style.height = START_HEIGHT + "px";
    wrap.appendChild(inline.iframe);

    const expand = el(doc, "button", "ui-button ui-button--sm md-visual-expand", { type: "button", "data-role": "md-visual-expand", "aria-label": "시각화 크게 보기" });
    expand.textContent = "크게 보기";
    expand.addEventListener("click", () => {
      const dialog = el(doc, "dialog", "ui-dialog md-visual-dialog", { "data-role": "md-visual-dialog", "aria-label": "시각화" });
      const large = frame(doc, win, html, theme, null);
      const close = el(doc, "button", "ui-button ui-button--sm md-visual-close", { type: "button", "data-role": "md-visual-close" });
      close.textContent = "닫기";
      const done = () => { large.dispose(); if (typeof dialog.close === "function" && dialog.open) dialog.close(); if (dialog.parentNode) dialog.parentNode.removeChild(dialog); };
      close.addEventListener("click", done);
      dialog.addEventListener("close", done);
      dialog.appendChild(close);
      dialog.appendChild(large.iframe);
      (doc.body || wrap).appendChild(dialog);
      if (typeof dialog.showModal === "function") dialog.showModal();
    });
    wrap.appendChild(expand);
    return wrap;
  }

  return { create, clampHeight, FRAME_PAGE, SANDBOX, MIN_HEIGHT, MAX_HEIGHT };
});
