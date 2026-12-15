// Evaluated in the active tab's isolated world. The result is data only.
(() => {
  "use strict";

  const cancelKey = "__naruCancelRegionPicker";
  globalThis[cancelKey]?.();
  if (!document.documentElement || document.visibilityState === "hidden") {
    return Promise.resolve(null);
  }

  // Keep in sync with agent_rt/attachments.rs.
  const maxElements = 50;
  const maxElementText = 2_000;
  const maxSelectionText = 24_000;
  const maxPoints = 512;
  const editable = "input, textarea, select, option, [contenteditable]:not([contenteditable='false'])";
  const svgNs = "http://www.w3.org/2000/svg";
  const host = document.createElement("div");
  host.setAttribute("data-naru-region-picker", "");
  const shadow = host.attachShadow({ mode: "closed" });
  const svg = document.createElementNS(svgNs, "svg");
  const trail = document.createElementNS(svgNs, "path");
  const toolbar = document.createElement("div");
  const hint = document.createElement("span");
  const cancelButton = document.createElement("button");

  for (const [key, value] of Object.entries({
    all: "initial",
    position: "fixed",
    inset: "0",
    display: "block",
    "z-index": "2147483647",
    cursor: "crosshair",
    "touch-action": "none",
    "user-select": "none",
    "pointer-events": "auto",
  })) {
    host.style.setProperty(key, value, "important");
  }
  svg.style.cssText = "position:absolute;inset:0;width:100%;height:100%;pointer-events:none";
  trail.setAttribute("fill", "rgba(37, 99, 235, 0.18)");
  trail.setAttribute("stroke", "#2563eb");
  trail.setAttribute("stroke-width", "2");
  trail.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.append(trail);
  toolbar.style.cssText = "position:absolute;top:16px;left:50%;transform:translateX(-50%);display:flex;align-items:center;gap:12px;padding:8px 12px;background:#fff;color:#151515;border:1px solid #767676;border-radius:8px;font:14px system-ui;box-shadow:0 2px 8px #0003;cursor:default";
  hint.textContent = "페이지에서 원하는 영역을 둘러 그리세요.";
  cancelButton.textContent = "취소";
  cancelButton.type = "button";
  toolbar.setAttribute("aria-label", "페이지 영역 선택");
  toolbar.append(hint, cancelButton);
  shadow.append(svg, toolbar);

  return new Promise((resolve) => {
    const listeners = new AbortController();
    const signal = listeners.signal;
    let timer;
    let settle;
    let observer;
    let pointer = null;
    let points = [];
    let closed = false;

    function finish(value) {
      if (closed) return;
      closed = true;
      listeners.abort();
      clearTimeout(timer);
      clearTimeout(settle);
      observer?.disconnect();
      host.remove();
      if (globalThis[cancelKey] === cancel) delete globalThis[cancelKey];
      resolve(value);
    }

    function cancel() {
      finish(null);
    }

    function listen(target, type, handler) {
      target.addEventListener(type, handler, { capture: true, passive: false, signal });
    }

    function consume(event) {
      event.preventDefault();
      event.stopImmediatePropagation();
    }

    function addPoint(event) {
      const point = { x: event.clientX, y: event.clientY };
      const last = points.at(-1);
      if (last && Math.hypot(point.x - last.x, point.y - last.y) < 2) return;
      if (points.length === maxPoints) points = points.filter((_, i) => i % 2 === 0);
      points.push(point);
      const path = points.map(({ x, y }) => x + " " + y).join(" L ");
      trail.setAttribute("d", "M " + path);
    }

    function targetsCancel(event) {
      // The window sees the closed shadow root's host as the event target.
      if (event.target !== host || pointer !== null || settle !== undefined) return false;
      if (event.type === "click" && event.detail === 0) return shadow.activeElement === cancelButton;
      const rect = cancelButton.getBoundingClientRect();
      return event.clientX >= rect.left && event.clientX < rect.right &&
        event.clientY >= rect.top && event.clientY < rect.bottom;
    }

    function pointerDown(event) {
      if (!event.isTrusted || targetsCancel(event)) return;
      consume(event);
      if (pointer !== null || settle !== undefined || event.button !== 0 || !event.isPrimary) return;
      pointer = event.pointerId;
      addPoint(event);
    }

    function pointerMove(event) {
      if (!event.isTrusted) return;
      consume(event);
      if (pointer !== event.pointerId) return;
      if (!(event.buttons & 1)) {
        cancel();
        return;
      }
      addPoint(event);
    }

    function pointerUp(event) {
      if (!event.isTrusted) return;
      if (targetsCancel(event)) return;
      consume(event);
      if (pointer !== event.pointerId || event.button !== 0) return;
      addPoint(event);
      pointer = null;
      // Keep the overlay in place until the pointer's ensuing click is over.
      settle = setTimeout(() => {
        try {
          finish(selection());
        } catch {
          cancel();
        }
      }, 0);
    }

    function selection() {
      if (points.length < 3) return null;
      const bounds = points.reduce((rect, point) => ({
        left: Math.min(rect.left, point.x),
        top: Math.min(rect.top, point.y),
        right: Math.max(rect.right, point.x),
        bottom: Math.max(rect.bottom, point.y),
      }), { left: innerWidth, top: innerHeight, right: 0, bottom: 0 });
      bounds.left = Math.max(0, bounds.left);
      bounds.top = Math.max(0, bounds.top);
      bounds.right = Math.min(innerWidth, bounds.right);
      bounds.bottom = Math.min(innerHeight, bounds.bottom);
      const width = bounds.right - bounds.left;
      const height = bounds.bottom - bounds.top;
      if (width < 8 || height < 8) return null;

      // Bound DOM hit tests even for a nearly full-screen selection.
      const step = Math.max(4, Math.sqrt(width * height / 768));
      const seen = new Set();
      const elements = [];
      const range = document.createRange();
      let truncated = false;
      let countLimitReached = false;
      let preview;
      let previewArea = 0;

      function clip(value, max) {
        if (!value) return undefined;
        let count = 0;
        let length = 0;
        for (const char of value) {
          if (count === max) {
            truncated = true;
            return value.slice(0, length);
          }
          count++;
          length += char.length;
        }
        return value;
      }

      function url(value) {
        if (!value) return undefined;
        try {
          const parsed = new URL(value, document.baseURI);
          if (!["http:", "https:"].includes(parsed.protocol) || parsed.username || parsed.password) return undefined;
          if (Array.from(parsed.href).length <= maxElementText) return parsed.href;
          truncated = true;
        } catch {
          // No usable URL for this element.
        }
        return undefined;
      }

      function addElement(x, y) {
        if (!inside(x, y)) return;
        const element = document.elementFromPoint(x, y);
        if (!element || seen.has(element)) return;
        seen.add(element);
        if (element === host || element.namespaceURI !== "http://www.w3.org/1999/xhtml" ||
            element.closest(editable) || !visible(element)) return;

        const tag = element.localName;
        const image = tag === "img";
        const alt = image ? normalize(element.getAttribute("alt") || "") : "";
        const src = image ? url(element.currentSrc || element.getAttribute("src")) : undefined;
        const anchor = element.closest("a[href]");
        const href = anchor ? url(anchor.getAttribute("href")) : undefined;
        const text = Array.from(element.childNodes)
          .filter((node) => node.nodeType === 3 && textIntersects(node, range))
          .map((node) => normalize(clip(node.nodeValue, maxElementText) || ""))
          .filter(Boolean)
          .join(" ");
        if (!text && !alt && !src && !href && !["canvas", "video", "button"].includes(tag)) return;
        if (elements.length === maxElements) {
          countLimitReached = true;
          truncated = true;
          return;
        }
        elements.push({
          selector: clip(selector(element), maxElementText),
          tag_name: clip(tag, maxElementText),
          role: clip(element.getAttribute("role"), maxElementText),
          text: clip(text, maxElementText),
          alt: clip(alt, maxElementText),
          src,
          href,
        });
        if (src) {
          const rect = element.getBoundingClientRect();
          const area = rect.width * rect.height;
          if (area > previewArea) {
            preview = src;
            previewArea = area;
          }
        }
      }

      host.style.setProperty("pointer-events", "none", "important");
      try {
        for (let y = bounds.top + Math.min(step, height) / 2; y < bounds.bottom && !countLimitReached; y += step) {
          for (let x = bounds.left + Math.min(step, width) / 2; x < bounds.right && !countLimitReached; x += step) {
            addElement(x, y);
          }
        }
      } finally {
        host.style.setProperty("pointer-events", "auto", "important");
      }

      if (!elements.length) return null;
      const elementSummary = "선택한 영역의 요소 " + elements.length + "개";
      const snippets = new Set(elements.flatMap(({ text, alt }) => [text, alt]).filter(Boolean));
      const result = {
        text: clip([elementSummary, ...snippets].join("\n"), maxSelectionText),
        element_summary: elementSummary,
        elements,
        truncated,
      };
      if (preview) result.preview_image = preview;
      return result;
    }

    function inside(x, y) {
      let hit = false;
      for (let i = 0, j = points.length - 1; i < points.length; j = i++) {
        const a = points[i], b = points[j];
        if ((a.y > y) !== (b.y > y) && x < (b.x - a.x) * (y - a.y) / (b.y - a.y) + a.x) {
          hit = !hit;
        }
      }
      return hit;
    }

    function visible(element) {
      for (let candidate = element; candidate; candidate = candidate.parentElement) {
        const style = getComputedStyle(candidate);
        if (style.display === "none" || style.visibility !== "visible" || Number(style.opacity) === 0) {
          return false;
        }
      }
      return true;
    }

    function textIntersects(node, range) {
      if (!node.nodeValue?.trim()) return false;
      range.selectNodeContents(node);
      return Array.from(range.getClientRects()).some((rect) => rect.width > 0 && rect.height > 0 && (
        inside(rect.left + rect.width / 2, rect.top + rect.height / 2) ||
        inside(rect.left, rect.top) ||
        inside(rect.right, rect.bottom) ||
        points.some(({ x, y }) => x > rect.left && x < rect.right && y > rect.top && y < rect.bottom)
      ));
    }

    function normalize(text) {
      return text.trim().replace(/\s+/g, " ");
    }

    function selector(element) {
      const parts = [];
      for (let node = element; node && parts.length < 3; node = node.parentElement) {
        if (node.id) {
          parts.unshift("#" + CSS.escape(node.id));
          break;
        }
        const name = node.localName;
        let index = 1;
        for (let sibling = node.previousElementSibling; sibling; sibling = sibling.previousElementSibling) {
          if (sibling.localName === name) index++;
        }
        parts.unshift(CSS.escape(name) + ":nth-of-type(" + index + ")");
      }
      return parts.join(" > ");
    }

    globalThis[cancelKey] = cancel;
    try {
      listen(window, "pointerdown", pointerDown);
      listen(window, "pointermove", pointerMove);
      listen(window, "pointerup", pointerUp);
      listen(window, "pointercancel", (event) => {
        if (event.isTrusted && event.pointerId === pointer) {
          consume(event);
          cancel();
        }
      });
      for (const name of ["mousedown", "mouseup", "click", "auxclick", "contextmenu", "dragstart", "selectstart", "wheel"]) {
        listen(window, name, (event) => {
          if (event.isTrusted && !targetsCancel(event)) consume(event);
        });
      }
      listen(window, "keydown", (event) => {
        if (!event.isTrusted) return;
        if (event.key === "Escape") {
          consume(event);
          cancel();
        } else if (pointer !== null) {
          consume(event);
        }
      });
      listen(cancelButton, "click", (event) => {
        if (event.isTrusted) {
          consume(event);
          cancel();
        }
      });
      listen(window, "blur", (event) => {
        if (event.target === window) cancel();
      });
      listen(window, "pagehide", cancel);
      listen(document, "visibilitychange", () => {
        if (document.visibilityState === "hidden") cancel();
      });
      document.documentElement.append(host);
      observer = new MutationObserver(() => {
        if (!host.isConnected) cancel();
      });
      observer.observe(document, { childList: true, subtree: true });
      timer = setTimeout(cancel, 60_000);
    } catch {
      cancel();
    }
  });
})()
