// The inside of a `visual` block (docs/CEF_R5B_OUTPUTS.md, "visual"): a sandboxed page of the extension. It takes
// one message from the page that embeds it ({ type: "naru-visual", html, theme }) and shows that HTML document in a
// frame of its own. What the document may do is set by the policy of this page, which the document inherits
// (manifest "content_security_policy" → "sandbox"): inline script and style, nothing from the network, no form
// target, no other frame. The only thing that goes back to the embedding page is the height of the document.
//
// This is the one place of the extension where HTML that a model wrote is turned into a document. It is done with
// the `srcdoc` of a sandboxed frame and nowhere else (tests/cef-shell/pages.test.cjs holds that).
(function () {
  "use strict";
  const MAX_HTML = 512 * 1024;
  let inner = null;

  // Runs inside the shown document: tells this page how tall the content is, now and when it changes.
  function reporter() {
    const send = function () {
      const root = document.documentElement;
      const body = document.body;
      const height = Math.max(root ? root.scrollHeight : 0, body ? body.scrollHeight : 0);
      try { parent.postMessage({ type: "naru-visual-height", height: height }, "*"); } catch (error) { /* no parent */ }
    };
    if (typeof ResizeObserver === "function") {
      const observer = new ResizeObserver(send);
      if (document.documentElement) observer.observe(document.documentElement);
      if (document.body) observer.observe(document.body);
    }
    window.addEventListener("load", send);
    send();
  }

  // Colours of the conversation view as custom properties, so a visual can follow the theme. Only values that
  // look like a colour are taken.
  function themeStyle(theme) {
    const lines = [];
    const names = ["bg", "fg", "muted", "line", "accent", "panel"];
    for (const name of names) {
      const value = theme && typeof theme[name] === "string" ? theme[name].trim() : "";
      if (/^(#[0-9a-fA-F]{3,8}|rgba?\([0-9.,\s%]+\)|hsla?\([0-9.,\s%deg]+\))$/.test(value)) lines.push("--naru-" + name + ":" + value);
    }
    const scheme = theme && (theme.scheme === "dark" || theme.scheme === "light") ? theme.scheme : "light";
    return "<style>:root{color-scheme:" + scheme + ";" + lines.join(";") + "}html,body{margin:0}body{font-family:system-ui,sans-serif;color:var(--naru-fg,#1f1f1f);background:transparent}</style>";
  }

  window.addEventListener("message", function (event) {
    const data = event.data;
    if (!data || typeof data !== "object") return;
    // The document, once, from the page that embeds this one.
    if (!inner && event.source === window.parent && data.type === "naru-visual" && typeof data.html === "string") {
      const html = data.html.length > MAX_HTML ? data.html.slice(0, MAX_HTML) : data.html;
      const tail = "<script>(" + reporter.toString() + ")();<\/script>";
      inner = document.createElement("iframe");
      inner.setAttribute("sandbox", "allow-scripts allow-forms");
      inner.setAttribute("title", "visual");
      inner.style.cssText = "position:fixed;inset:0;width:100%;height:100%;border:0;background:transparent";
      inner.setAttribute("srcdoc", themeStyle(data.theme) + html + tail);
      document.body.appendChild(inner);
      return;
    }
    // The height of the document, passed on as a number and nothing else.
    if (inner && event.source === inner.contentWindow && data.type === "naru-visual-height" && typeof data.height === "number" && isFinite(data.height)) {
      try { window.parent.postMessage({ type: "naru-visual-height", height: data.height }, "*"); } catch (error) { /* no parent */ }
    }
  });

  // Ready for the document.
  const ready = function () {
    try { window.parent.postMessage({ type: "naru-visual-ready" }, "*"); } catch (error) { /* no parent */ }
  };
  if (document.body) ready();
  else window.addEventListener("DOMContentLoaded", ready);
})();
