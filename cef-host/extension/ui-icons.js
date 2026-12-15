// Line icons of the Naru UI (docs/CEF_UI_OVERHAUL.md 5.2). Drawn for this project on a 16 px grid:
// stroke 1.5, round caps and joins, `currentColor`, so a button's text colour tints them.
// SVG is built with createElementNS only. Works as a classic script (global NaruIcons) and as a
// CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);

  const SVG_NS = "http://www.w3.org/2000/svg";

  // A gear outline: eight teeth computed on a circle, so the shape needs no hand-typed numbers.
  function gearPath() {
    const point = (deg, r) => {
      const a = (deg * Math.PI) / 180;
      return (8 + r * Math.sin(a)).toFixed(2) + " " + (8 - r * Math.cos(a)).toFixed(2);
    };
    const parts = [];
    for (let i = 0; i < 8; i++) {
      const a = i * 45;
      const pts = [point(a - 13, 4.7), point(a - 8, 6.3), point(a + 8, 6.3), point(a + 13, 4.7)];
      parts.push((i === 0 ? "M" : "L") + pts.join(" L"));
    }
    return parts.join(" ") + "Z";
  }

  // name -> list of [tag, attributes]. Attributes are SVG presentation or geometry attributes only.
  const p = (d, extra) => ["path", { d, ...(extra || {}) }];
  const DOT = { fill: "currentColor", stroke: "none" };
  const SPECS = {
    plus: [p("M8 3.5v9M3.5 8h9")],
    video: [["rect", { x: 1.5, y: 3, width: 13, height: 10, rx: 2 }], p("M6.5 5.8 10.5 8l-4 2.2Z", DOT)],
    close: [p("M4 4l8 8M12 4l-8 8")],
    "arrow-up": [p("M8 13V3.5M4 7.5l4-4 4 4")],
    stop: [["rect", { x: 4.5, y: 4.5, width: 7, height: 7, rx: 1.5, fill: "currentColor" }]],
    "chevron-down": [p("M4 6.5l4 4 4-4")],
    "chevron-right": [p("M6.5 4l4 4-4 4")],
    dots: [["circle", { cx: 3.5, cy: 8, r: 1, ...DOT }], ["circle", { cx: 8, cy: 8, r: 1, ...DOT }], ["circle", { cx: 12.5, cy: 8, r: 1, ...DOT }]],
    pencil: [p("M3 13l.7-3 7-7a1.4 1.4 0 0 1 2 0l.3.3a1.4 1.4 0 0 1 0 2l-7 7z"), p("M9.7 4.3l2 2")],
    search: [["circle", { cx: 7, cy: 7, r: 4.2 }], p("M10.2 10.2l3.3 3.3")],
    sidebar: [["rect", { x: 2.5, y: 3, width: 11, height: 10, rx: 2.5 }], p("M6.5 3v10")],
    "new-chat": [p("M7 3.5H5A2.5 2.5 0 0 0 2.5 6v5A2.5 2.5 0 0 0 5 13.5h5a2.5 2.5 0 0 0 2.5-2.5V9"), p("M10.8 2.8l2.4 2.4-4.6 4.6H6.2V7.4z")],
    "side-panel": [["rect", { x: 2.5, y: 3, width: 11, height: 10, rx: 2.5 }], p("M9.5 3v10")],
    "open-tab": [p("M9 3h4v4M13 3L7.5 8.5"), p("M11.5 9.5V11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6.5a2 2 0 0 1 2-2h1.5")],
    external: [p("M5.5 10.5l6-6"), p("M6.5 4.5h5v5")],
    copy: [["rect", { x: 6, y: 6, width: 7, height: 7, rx: 1.8 }], p("M10 6V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v3a2 2 0 0 0 2 2h1")],
    file: [p("M4.5 2.5H9l3.5 3.5v6.5a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1z"), p("M9 2.5V6h3.5")],
    folder: [p("M2.5 4.5a1 1 0 0 1 1-1h2.7l1.5 1.7h4.8a1 1 0 0 1 1 1v5.8a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1z")],
    image: [["rect", { x: 2.5, y: 3.5, width: 11, height: 9, rx: 2 }], ["circle", { cx: 6, cy: 6.5, r: 1 }], p("M3 11.5l3.3-3 2.7 2.2 1.8-1.5 2.7 2.3")],
    pdf: [p("M4.5 2.5H9l3.5 3.5v6.5a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1z"), p("M5.5 9.5h5M5.5 11.5h3")],
    globe: [["circle", { cx: 8, cy: 8, r: 5.5 }], p("M2.5 8h11"), ["ellipse", { cx: 8, cy: 8, rx: 2.3, ry: 5.5 }]],
    terminal: [p("M3 5l3 3-3 3"), p("M8 11.5h5")],
    eye: [p("M1.8 8C3.2 5.2 5.4 4 8 4s4.8 1.2 6.2 4c-1.4 2.8-3.6 4-6.2 4S3.2 10.8 1.8 8z"), ["circle", { cx: 8, cy: 8, r: 1.8 }]],
    shield: [p("M8 2l5 1.8v3.9c0 3-2.2 5-5 6.3-2.8-1.3-5-3.3-5-6.3V3.8z")],
    check: [p("M3.5 8.5l3 3 6-6.5")],
    clock: [["circle", { cx: 8, cy: 8, r: 5.5 }], p("M8 5v3l2 1.3")],
    list: [p("M6 4.5h7.5M6 8h7.5M6 11.5h7.5"), p("M2.5 4.5h.5M2.5 8h.5M2.5 11.5h.5")],
    mic: [["rect", { x: 6, y: 2, width: 4, height: 7.5, rx: 2 }], p("M4 7.5a4 4 0 0 0 8 0M8 11.5v2M5.5 14h5")],
    gear: [p(gearPath()), ["circle", { cx: 8, cy: 8, r: 1.9 }]],
    appearance: [["circle", { cx: 8, cy: 8, r: 5.5 }], p("M8 2.5a5.5 5.5 0 0 1 0 11z", { fill: "currentColor" })],
    model: [p("M8 2.5l5 2.8v5.4l-5 2.8-5-2.8V5.3zM3 5.3l5 2.9 5-2.9M8 8.2v5.3")],
    plug: [p("M6 2.5v3m4-3v3M4 5.5h8v1a4 4 0 0 1-4 4v3.5")],
    memory: [["rect", { x: 4, y: 4, width: 8, height: 8, rx: 1.5 }], p("M6 2.5V4m4-1.5V4m4 2h-2m2 4h-2m-2 3.5V12m-4 1.5V12m-4-2h2M2 6h2m2 2h4")],
    activity: [p("M2.5 8h2.7l1.5-4 2.5 8 1.6-4h2.7")],
    lock: [["rect", { x: 3.5, y: 7, width: 9, height: 6.5, rx: 1.5 }], p("M5.5 7V5a2.5 2.5 0 0 1 5 0v2M8 9.5v1.5")],
    chat: [p("M4.5 3.5h7a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H7l-3 2v-2a2 2 0 0 1-1.5-2v-4a2 2 0 0 1 2-2zM5.5 7.5h5")],
    warning: [p("M8 2.8l5.8 10H2.2z"), p("M8 6.8v2.8M8 11.5h.01")],
    trash: [p("M3 4.5h10M6.5 4.5V3h3v1.5"), p("M4.5 4.5l.6 8a1 1 0 0 0 1 .9h3.8a1 1 0 0 0 1-.9l.6-8M7 7v3.5M9 7v3.5")],
    archive: [["rect", { x: 2.5, y: 3, width: 11, height: 3, rx: 1 }], p("M3.5 6v6a1 1 0 0 0 1 1h7a1 1 0 0 0 1-1V6M6.5 9h3")],
    project: [p("M3 5.5L8 3l5 2.5L8 8z"), p("M3 8.5L8 11l5-2.5M3 11.2l5 2.5 5-2.5")],
    paperclip: [p("M10.8 6.2L6.4 10.6a1.2 1.2 0 0 0 1.7 1.7l4.6-4.6a2.6 2.6 0 0 0-3.7-3.7L4.5 8.7a4 4 0 0 0 5.7 5.7l3-3")],
    tab: [["rect", { x: 2, y: 3.5, width: 12, height: 9, rx: 2 }], p("M2 6.5h12")],
    info: [["circle", { cx: 8, cy: 8, r: 5.5 }], p("M8 7.5v3.5M8 5h.01")],
    skip: [p("M4 4l6 4-6 4z"), p("M12.5 4v8")],
    sparkle: [p("M8 2.5l1.4 4.1L13.5 8l-4.1 1.4L8 13.5 6.6 9.4 2.5 8l4.1-1.4z")],
    spinner: [p("M8 2.5a5.5 5.5 0 1 1-5.5 5.5")],
    ask: [["circle", { cx: 8, cy: 8, r: 5.5 }], p("M6.4 6.4a1.7 1.7 0 1 1 2.5 1.5c-.6.3-.9.7-.9 1.3M8 11.2h.01")],
    text: [p("M3 4.5h10M3 8h10M3 11.5h6")],
    filter: [p("M2.5 4.5h11M4.5 8h7M6.5 11.5h3")],
    clear: [["circle", { cx: 8, cy: 8, r: 5.5 }], p("M6 6l4 4M10 6l-4 4")],
    circle: [["circle", { cx: 8, cy: 8, r: 5.5 }]],
    branch: [["circle", { cx: 4.5, cy: 3.5, r: 1.6 }], ["circle", { cx: 4.5, cy: 12.5, r: 1.6 }], ["circle", { cx: 11.5, cy: 5.5, r: 1.6 }], p("M4.5 5.1v5.8M11.5 7.1c0 2-1.6 3.4-3.8 3.4H4.5")],
  };

  const names = Object.keys(SPECS);

  function spec(name) { return SPECS[name] || null; }

  // doc: a document (or a fake one), name: one of `names`, opts: { size (px, default 16), title }.
  function icon(doc, name, opts = {}) {
    const parts = SPECS[name];
    if (!parts) throw new Error("Unknown icon: " + name);
    const size = opts.size || 16;
    const svg = doc.createElementNS(SVG_NS, "svg");
    const set = (el, attrs) => { for (const [key, value] of Object.entries(attrs)) el.setAttribute(key, String(value)); };
    set(svg, {
      class: "ui-icon", width: size, height: size, viewBox: "0 0 16 16", fill: "none", stroke: "currentColor",
      "stroke-width": 1.5, "stroke-linecap": "round", "stroke-linejoin": "round", "data-icon": name,
    });
    if (opts.title) { set(svg, { role: "img", "aria-label": opts.title }); } else set(svg, { "aria-hidden": "true", focusable: "false" });
    for (const [tag, attrs] of parts) {
      const child = doc.createElementNS(SVG_NS, tag);
      set(child, attrs);
      svg.appendChild(child);
    }
    return svg;
  }

  /**
   * Build the Option A Wave-N Crossing SVG brand emblem.
   * @param {Document} doc
   * @param {{ size?: number, title?: string }} [opts]
   */
  function brandMark(doc, opts = {}) {
    const size = opts.size || 24;
    const svg = doc.createElementNS(SVG_NS, "svg");
    const set = (el, attrs) => { for (const [key, value] of Object.entries(attrs)) el.setAttribute(key, String(value)); };
    set(svg, {
      class: "naru-brand-svg",
      width: size,
      height: size,
      viewBox: "0 0 32 32",
      fill: "none",
      "data-brand-mark": "wave-n",
    });
    if (opts.title) set(svg, { role: "img", "aria-label": opts.title });
    else set(svg, { "aria-hidden": "true", focusable: "false" });

    const pillars = doc.createElementNS(SVG_NS, "path");
    set(pillars, {
      class: "naru-brand-pillar",
      d: "M5.5 6.5C5.5 5.1 6.6 4 8 4H10.5C11.3 4 12 4.7 12 5.5V26.5C12 27.3 11.3 28 10.5 28H8C6.6 28 5.5 26.9 5.5 25.5V6.5ZM20 5.5C20 4.7 20.7 4 21.5 4H24C25.4 4 26.5 5.1 26.5 6.5V25.5C26.5 26.9 25.4 28 24 28H21.5C20.7 28 20 27.3 20 26.5V5.5Z",
    });
    const wave = doc.createElementNS(SVG_NS, "path");
    set(wave, {
      class: "naru-brand-wave",
      d: "M7 5.2C7.6 4.4 8.5 4 9.5 4H11.6C12.5 4 13.3 4.5 13.8 5.2L25 23.6C25.8 24.9 25.4 26.6 24.1 27.4C23.6 27.8 23 28 22.4 28H20.4C19.5 28 18.7 27.5 18.2 26.8L7 8.4C6.2 7.1 6.3 6.1 7 5.2Z",
    });
    svg.appendChild(pillars);
    svg.appendChild(wave);
    return svg;
  }

  /**
   * Build a geometric duotone spot emblem ("shield" | "vault" | "workspace" | "sync").
   * @param {Document} doc
   * @param {string} kind
   * @param {{ size?: number, title?: string }} [opts]
   */
  function spot(doc, kind, opts = {}) {
    const size = opts.size || 40;
    const svg = doc.createElementNS(SVG_NS, "svg");
    const set = (el, attrs) => { for (const [key, value] of Object.entries(attrs)) el.setAttribute(key, String(value)); };
    set(svg, {
      class: "naru-spot-svg",
      width: size,
      height: size,
      viewBox: "0 0 48 48",
      fill: "none",
      "stroke-width": 2,
      "stroke-linecap": "round",
      "stroke-linejoin": "round",
      "data-spot": kind,
    });
    if (opts.title) set(svg, { role: "img", "aria-label": opts.title });
    else set(svg, { "aria-hidden": "true", focusable: "false" });

    const add = (tag, attrs) => {
      const node = doc.createElementNS(SVG_NS, tag);
      set(node, attrs);
      svg.appendChild(node);
    };

    if (kind === "shield") {
      add("path", { class: "naru-spot-fill", d: "M24 6l14 5.2v10.2c0 8.8-5.9 16.3-14 20.6-8.1-4.3-14-11.8-14-20.6V11.2L24 6z" });
      add("path", { class: "naru-spot-stroke", d: "M18 24l4 4 8-9" });
    } else if (kind === "vault") {
      add("rect", { class: "naru-spot-fill", x: 10, y: 20, width: 28, height: 20, rx: 4 });
      add("path", { class: "naru-spot-stroke", d: "M16 20v-4a8 8 0 0 1 16 0v4" });
      add("circle", { class: "naru-spot-accent", cx: 24, cy: 30, r: 3 });
    } else if (kind === "sync") {
      add("rect", { class: "naru-spot-fill", x: 9, y: 12, width: 16, height: 24, rx: 4 });
      add("rect", { class: "naru-spot-accent", x: 23, y: 12, width: 16, height: 24, rx: 4 });
      add("path", { class: "naru-spot-stroke", d: "M19 24h10m-3-3l3 3-3 3" });
    } else {
      add("circle", { class: "naru-spot-fill", cx: 14, cy: 28, r: 5 });
      add("circle", { class: "naru-spot-fill", cx: 24, cy: 18, r: 5 });
      add("circle", { class: "naru-spot-accent", cx: 34, cy: 24, r: 6 });
      add("path", { class: "naru-spot-stroke", d: "M18 25l3-4m6-1l3 2" });
    }
    return svg;
  }

  /**
   * Build the ambient harbor wave backdrop for New Tab headers.
   * @param {Document} doc
   */
  function horizonWave(doc) {
    const svg = doc.createElementNS(SVG_NS, "svg");
    const set = (el, attrs) => { for (const [key, value] of Object.entries(attrs)) el.setAttribute(key, String(value)); };
    set(svg, {
      class: "naru-horizon-svg",
      viewBox: "0 0 1200 120",
      preserveAspectRatio: "none",
      "aria-hidden": "true",
      focusable: "false",
    });
    const waveA = doc.createElementNS(SVG_NS, "path");
    set(waveA, {
      class: "naru-horizon-a",
      d: "M0,0 L1200,0 L1200,56 C980,92 780,32 560,64 C340,96 180,44 0,72 Z",
    });
    const waveB = doc.createElementNS(SVG_NS, "path");
    set(waveB, {
      class: "naru-horizon-b",
      d: "M0,0 L1200,0 L1200,82 C1020,44 820,98 590,74 C360,50 170,96 0,58 Z",
    });
    svg.appendChild(waveA);
    svg.appendChild(waveB);
    return svg;
  }

  const api = { icon, names, spec, brandMark, spot, horizonWave };
  if (typeof module === "object" && module.exports) module.exports = api;
  else r.NaruIcons = api;
})(typeof self !== "undefined" ? self : this);
