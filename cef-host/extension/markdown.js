// Markdown renderer for assistant text (CommonMark subset + GFM tables, strikethrough, task lists, bare URLs).
// Safety: the DOM is built only with createElement / createTextNode / textContent / setAttribute / appendChild.
// Raw HTML in the text is never interpreted. Only http:, https: and mailto: links become <a>.
// Every scanner is linear: no regular expression with nested quantifiers, bounded look-ahead for links.
// Works as a classic script (global NaruMarkdown) and as a CommonJS module (node tests).
(function (root) {
  "use strict";

  const r = /** @type {any} */ (root);
  const MAX_INPUT = 256 * 1024; // above this the text is shown as plain pre-wrapped text
  const MAX_DEPTH = 16; // list / quote nesting that is still parsed
  const MAX_INLINE_DEPTH = 24; // emphasis / link nesting that is still rendered as elements
  const MAX_RUN = 8; // longer * or _ runs are plain text
  const MAX_DEST = 2000;
  const MAX_TITLE = 1000;
  const MAX_AUTO = 2048;
  const MAX_PARENS = 32;
  const SAFE_SCHEMES = { "http:": true, "https:": true, "mailto:": true };
  const FLASH_MS = 1500;

  // ---- text clean-up (agent answer markup) --------------------------------------------------------

  const PARTIAL_TAGS = ["<citation", "</citation>", "<system-message>", "</system-message>", "<has_function_call>", "</has_function_call>"];

  // Drops <has_function_call>, <system-message>…</system-message>, <citation …> / </citation> tags (the cited
  // sentence stays). While streaming, an unfinished tag at the end is hidden.
  // With `cites` (an array) a closed <citation refs="…">sentence</citation> leaves the sentence followed by a marker
  // (MARK_OPEN, index into `cites`, MARK_CLOSE); the renderer turns the marker into a badge.
  // A tag that wraps nothing is a citation too, and its marker stands where the tag stood: a model also writes the
  // tag alone after the sentence (`…sentence. <citation refs="a">`), self-closed, or never closes it. While
  // streaming, the last opening tag waits for its closing tag.
  const MARK_OPEN = "\uE000";
  const MARK_CLOSE = "\uE001";
  const MARK_RE = /\uE000\d+\uE001/g;
  const unmark = (s) => (s.indexOf(MARK_OPEN) === -1 ? s : s.replace(MARK_RE, ""));
  const REF_ID = /^[A-Za-z0-9_-]{1,128}$/;
  const MAX_REFS = 32;

  // The ids of the refs attribute of an opening citation tag: letters, digits, _ and - only; the rest is dropped.
  function citationRefs(tag) {
    const found = /\brefs\s*=\s*(?:"([^"]*)"|'([^']*)')/.exec(tag);
    const raw = found ? (found[1] !== undefined ? found[1] : found[2]) : "";
    const ids = [];
    for (const part of raw.split(",")) {
      const id = part.trim();
      if (REF_ID.test(id) && ids.indexOf(id) === -1) ids.push(id);
      if (ids.length >= MAX_REFS) break;
    }
    return ids;
  }

  function cleanText(src, streaming, cites) {
    if (src.indexOf("<") === -1) return src;
    let out = "";
    let i = 0;
    let gt = -2;
    let openRefs = null;
    const nextGt = (from) => {
      if (gt === -1) return -1;
      if (gt < from) gt = src.indexOf(">", from);
      return gt;
    };
    let closeAt = -2;
    const nextClose = (from) => {
      if (closeAt === -1) return -1;
      if (closeAt < from) closeAt = src.indexOf("</citation>", from);
      return closeAt;
    };
    let openAt = -2;
    const nextOpen = (from) => {
      if (openAt === -1) return -1;
      if (openAt < from) openAt = src.indexOf("<citation", from);
      return openAt;
    };
    while (i < src.length) {
      const lt = src.indexOf("<", i);
      if (lt === -1) { out += src.slice(i); break; }
      out += src.slice(i, lt);
      i = lt;
      if (src.startsWith("<system-message>", lt)) {
        const end = src.indexOf("</system-message>", lt + 16);
        i = end === -1 ? src.length : end + 17;
        continue;
      }
      if (src.startsWith("<has_function_call>", lt)) { i = lt + 19; continue; }
      if (src.startsWith("</has_function_call>", lt)) { i = lt + 20; continue; }
      if (src.startsWith("</citation>", lt)) {
        if (cites && openRefs !== null) { out += MARK_OPEN + cites.length + MARK_CLOSE; cites.push(openRefs); }
        openRefs = null;
        i = lt + 11;
        continue;
      }
      if (src.startsWith("<citation", lt)) {
        const next = src[lt + 9];
        if (next === " " || next === ">" || next === "\t" || next === "\n") {
          const g = nextGt(lt);
          if (g !== -1 && g - lt <= 4096) {
            if (cites) {
              const refs = citationRefs(src.slice(lt, g));
              const close = nextClose(g + 1);
              const open = nextOpen(g + 1);
              const alone = src[g - 1] === "/" || (open !== -1 ? close === -1 || open < close : close === -1 && !streaming);
              if (alone) { out += MARK_OPEN + cites.length + MARK_CLOSE; cites.push(refs); openRefs = null; }
              else openRefs = refs;
            }
            i = g + 1;
            continue;
          }
          if (streaming) { i = src.length; continue; }
        }
      }
      if (streaming && src.length - lt < 20) {
        const tail = src.slice(lt);
        if (tail.indexOf(">") === -1 && PARTIAL_TAGS.some((tag) => tag.startsWith(tail))) { i = src.length; continue; }
      }
      out += "<";
      i = lt + 1;
    }
    return out;
  }

  // ---- small helpers ---------------------------------------------------------------------------------

  const WS = /\s/;
  const PUNCT = /[\p{P}\p{S}]/u;
  const ASCII_PUNCT = "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~";
  const isWs = (c) => WS.test(c);
  const isPunct = (c) => PUNCT.test(c);
  // Hangul, kana, CJK ideographs (and their compatibility blocks).
  const isCjk = (c) => /[ᄀ-ᇿ぀-ヿ㄰-㆏㐀-䶿一-鿿가-힯豈-﫿]/.test(c);
  const ENTITIES = { "&amp;": "&", "&lt;": "<", "&gt;": ">", "&quot;": "\"", "&apos;": "'", "&#39;": "'", "&nbsp;": " " };
  const decode = (s) => (s.indexOf("&") === -1 ? s : s.replace(/&(?:amp|lt|gt|quot|apos|#39|nbsp);/g, (m) => ENTITIES[m]));
  const unescapeMd = (s) => (s.indexOf("\\") === -1 ? s : s.replace(/\\([!-/:-@[-`{-~])/g, "$1"));

  function leading(line) { let n = 0; while (n < line.length && line.charCodeAt(n) === 32) n++; return n; }
  function isBlank(line) { for (let i = 0; i < line.length; i++) { const c = line.charCodeAt(i); if (c !== 32 && c !== 9) return false; } return true; }
  function trimStart(line) { return line.slice(leading(line)); }
  function expandLeadingTabs(line) {
    if (line.indexOf("\t") === -1) return line;
    let i = 0;
    let lead = "";
    for (; i < line.length; i++) {
      const c = line[i];
      if (c === " ") lead += " ";
      else if (c === "\t") lead += "    ";
      else break;
    }
    return lead + line.slice(i);
  }

  // Returns a link target only for http:, https: and mailto: (control characters and spaces removed first).
  function safeHref(url) {
    const clean = String(url).replace(/[\u0000- \u007f-\u009f]/g, "");
    const colon = clean.indexOf(":");
    if (colon <= 0) return null;
    const scheme = clean.slice(0, colon + 1).toLowerCase();
    if (SAFE_SCHEMES[scheme] !== true) return null;
    if (scheme !== "mailto:" && clean.length === colon + 1) return null;
    return clean;
  }

  // ---- inline parser ---------------------------------------------------------------------------------

  // Parses `(dest "title")` starting at src[pos] === "(". Bounded look-ahead; returns null when it is not a link tail.
  function parseLinkTail(src, pos) {
    const len = src.length;
    let i = pos + 1;
    const skipWs = () => { while (i < len && (src[i] === " " || src[i] === "\t" || src[i] === "\n")) i++; };
    skipWs();
    let dest = "";
    if (src[i] === "<") {
      const start = i + 1;
      let j = start;
      while (j < len && j - start <= MAX_DEST && src[j] !== ">" && src[j] !== "\n" && src[j] !== "<") j++;
      if (src[j] !== ">") return null;
      dest = unescapeMd(src.slice(start, j));
      i = j + 1;
    } else {
      const start = i;
      let depth = 0;
      while (i < len && i - start <= MAX_DEST) {
        const c = src[i];
        if (c === "\\" && i + 1 < len) { i += 2; continue; }
        if (c === " " || c === "\t" || c === "\n" || c.charCodeAt(0) < 32) break;
        if (c === "(") { depth++; if (depth > MAX_PARENS) return null; } else if (c === ")") { if (depth === 0) break; depth--; }
        i++;
      }
      if (depth !== 0 || i - start > MAX_DEST) return null;
      dest = unescapeMd(src.slice(start, i));
    }
    skipWs();
    let title = "";
    const q = src[i];
    if (q === "\"" || q === "'" || q === "(") {
      const close = q === "(" ? ")" : q;
      const start = i + 1;
      let j = start;
      while (j < len && j - start <= MAX_TITLE && src[j] !== close) { if (src[j] === "\\") j++; j++; }
      if (j >= len || src[j] !== close || j - start > MAX_TITLE) return null;
      title = unescapeMd(src.slice(start, j));
      i = j + 1;
      skipWs();
    }
    if (src[i] !== ")") return null;
    return { dest, title, end: i + 1 };
  }

  function autolinkAt(src, i) {
    const start = i + 1;
    let j = start;
    while (j < src.length && j - start <= MAX_AUTO && src[j] !== ">" && src[j] !== "<" && !isWs(src[j])) j++;
    if (src[j] !== ">" || j === start) return null;
    const inner = src.slice(start, j);
    let href = null;
    if (/^[a-zA-Z][a-zA-Z0-9+.-]{1,31}:/.test(inner)) href = safeHref(inner);
    else if (/^[^\s@<>]+@[^\s@<>]+\.[^\s@<>]+$/.test(inner)) href = "mailto:" + inner;
    if (!href) return null;
    return { href, text: inner, end: j + 1 };
  }

  function bareUrlAt(src, i) {
    const lower = src.slice(i, i + 8).toLowerCase();
    let skip = 0;
    if (lower.startsWith("https://")) skip = 8; else if (lower.startsWith("http://")) skip = 7; else return null;
    if (i > 0 && /[A-Za-z0-9]/.test(src[i - 1])) return null;
    let j = i + skip;
    while (j < src.length && j - i <= MAX_AUTO && src[j] !== "<" && !isWs(src[j])) j++;
    let url = src.slice(i, j);
    let open = 0;
    let close = 0;
    for (let k = 0; k < url.length; k++) { if (url[k] === "(") open++; else if (url[k] === ")") close++; }
    for (;;) {
      const last = url[url.length - 1];
      if (last === undefined || url.length <= skip) break;
      if ("?!.,:;*_~'\"".indexOf(last) !== -1) { url = url.slice(0, -1); continue; }
      if (last === ")" && close > open) { url = url.slice(0, -1); close--; continue; }
      break;
    }
    if (url.length <= skip || !/[A-Za-z0-9]/.test(url[skip])) return null;
    return { href: url, text: url, end: i + url.length };
  }

  // relOk(dest) -> truthy: a relative link target the caller resolves later (a file of the session).
  function parseInline(src, relOk) {
    const len = src.length;
    const head = { k: "head", prev: null, next: null };
    let tail = head;
    const stack = []; // open brackets
    let inactiveBelow = 0; // brackets at stack index < this can no longer start a link
    /** @type {Map<number, { pos: number[], idx: number }> | null} */
    let runs = null; // backtick runs by length: { pos: [], idx }

    const append = (node) => { node.prev = tail; node.next = null; tail.next = node; tail = node; return node; };
    const addText = (s) => { if (!s) return; if (tail.k === "text") tail.v += s; else append({ k: "text", v: s }); };

    function buildRuns() {
      runs = new Map();
      let p = src.indexOf("`");
      while (p !== -1) {
        let q = p;
        while (q < len && src[q] === "`") q++;
        const n = q - p;
        let e = runs.get(n);
        if (!e) { e = { pos: [], idx: 0 }; runs.set(n, e); }
        e.pos.push(p);
        p = src.indexOf("`", q);
      }
    }

    // Tokens from `start` up to (not including) `end`, delimiters and brackets turned into text.
    function collect(start, end) {
      const out = [];
      for (let n = start; n && n !== end; n = n.next) {
        let node = n;
        if (n.k === "delim") node = { k: "text", v: n.ch.repeat(n.count) };
        else if (n.k === "bracket") node = { k: "text", v: n.img ? "![" : "[" };
        if (node.k === "text") {
          if (node.v === "") continue;
          const prev = out[out.length - 1];
          if (prev && prev.k === "text") { out[out.length - 1] = { k: "text", v: prev.v + node.v }; continue; }
          out.push(node === n ? { k: "text", v: n.v } : node);
        } else out.push(node);
      }
      return out;
    }

    const unlink = (n) => { n.prev.next = n.next; if (n.next) n.next.prev = n.prev; };
    const nextDelim = (n) => { while (n && n.k !== "delim") n = n.next; return n; };

    // CommonMark "process emphasis" with openers_bottom so that it stays linear.
    function processEmphasis(bottom) {
      const bottoms = new Map();
      let closer = nextDelim(bottom.next);
      while (closer) {
        if (!closer.canClose) { closer = nextDelim(closer.next); continue; }
        const key = closer.ch + (closer.canOpen ? 1 : 0) + (closer.orig % 3);
        const lim = bottoms.has(key) ? bottoms.get(key) : bottom;
        let op = closer.prev;
        let found = null;
        while (op && op !== lim && op !== bottom) {
          if (op.k === "delim" && op.ch === closer.ch && op.canOpen) {
            const odd = (op.canClose || closer.canOpen) && (op.orig + closer.orig) % 3 === 0 && !(op.orig % 3 === 0 && closer.orig % 3 === 0);
            if (!odd) { found = op; break; }
          }
          op = op.prev;
        }
        if (!found) {
          bottoms.set(key, closer.prev);
          if (!closer.canOpen) { closer.k = "text"; closer.v = closer.ch.repeat(closer.count); }
          closer = nextDelim(closer.next);
          continue;
        }
        const use = closer.ch === "~" ? 2 : found.count >= 2 && closer.count >= 2 ? 2 : 1;
        const kids = collect(found.next, closer);
        const node = { k: closer.ch === "~" ? "del" : use === 2 ? "strong" : "em", kids };
        found.next = node; node.prev = found; node.next = closer; closer.prev = node;
        found.count -= use;
        closer.count -= use;
        if (found.count === 0) unlink(found);
        if (closer.count === 0) {
          const after = closer.next;
          unlink(closer);
          closer = nextDelim(after);
        }
      }
    }

    function delimRun(i, ch) {
      let j = i;
      while (j < len && src[j] === ch) j++;
      const count = j - i;
      if ((ch === "~" && count !== 2) || count > MAX_RUN) { addText(src.slice(i, j)); return j; }
      const before = i > 0 ? src[i - 1] : " ";
      const after = j < len ? src[j] : " ";
      const wsB = isWs(before), wsA = isWs(after), pB = isPunct(before), pA = isPunct(after);
      // CommonMark's flanking rules assume spaces between words. Korean, Japanese and Chinese
      // attach particles straight to a closing mark (`**"말"**이`, `것은**(예)**`), which the
      // plain rules leave as literal asterisks. For `*` and `~` a CJK letter on the outer side
      // counts like whitespace there.
      const relaxed = ch !== "_";
      const left = !wsA && (!pA || wsB || pB || (relaxed && isCjk(before)));
      const right = !wsB && (!pB || wsA || pA || (relaxed && isCjk(after)));
      const canOpen = ch === "_" ? left && (!right || pB) : left;
      const canClose = ch === "_" ? right && (!left || pA) : right;
      append({ k: "delim", ch, count, orig: count, canOpen, canClose });
      return j;
    }

    function closeBracket(i) {
      if (!stack.length) { addText("]"); return i + 1; }
      const br = stack[stack.length - 1];
      if (stack.length - 1 < inactiveBelow) { stack.pop(); addText("]"); return i + 1; }
      if (src[i + 1] === "(") {
        const r = parseLinkTail(src, i + 1);
        const href = r ? safeHref(r.dest) : null;
        const rel = r && !href && !br.img && typeof relOk === "function" && relOk(r.dest) ? r.dest : null;
        if (r && (href || rel || br.img)) {
          processEmphasis(br);
          const kids = collect(br.next, null);
          br.next = null;
          tail = br;
          br.kids = kids;
          br.title = r.title;
          if (br.img) { br.k = "img"; br.src = r.dest; br.alt = plainText(kids); } else { br.k = "a"; br.href = href || rel; br.rel = !href; }
          stack.pop();
          if (!br.img) inactiveBelow = stack.length;
          return r.end;
        }
      }
      stack.pop();
      br.k = "text"; br.v = br.img ? "![" : "[";
      addText("]");
      return i + 1;
    }

    const SPECIAL = /[\\`*_~[\]!<\nhH]/g;
    let i = 0;
    while (i < len) {
      SPECIAL.lastIndex = i;
      const m = SPECIAL.exec(src);
      if (!m) { addText(decode(src.slice(i))); break; }
      if (m.index > i) addText(decode(src.slice(i, m.index)));
      i = m.index;
      const c = src[i];
      if (c === "\\") {
        const n = src[i + 1];
        if (n === "\n") { append({ k: "br" }); i += 2; while (src[i] === " ") i++; }
        else if (n !== undefined && ASCII_PUNCT.indexOf(n) !== -1) { addText(n); i += 2; }
        else { addText("\\"); i++; }
      } else if (c === "\n") {
        let hard = false;
        if (tail.k === "text") {
          let e = tail.v.length;
          while (e > 0 && tail.v[e - 1] === " ") e--;
          hard = tail.v.length - e >= 2;
          tail.v = tail.v.slice(0, e);
        }
        if (hard) append({ k: "br" }); else addText("\n");
        i++;
        while (src[i] === " " || src[i] === "\t") i++;
      } else if (c === "`") {
        if (!runs) buildRuns();
        const rMap = /** @type {any} */ (runs);
        let j = i;
        while (j < len && src[j] === "`") j++;
        const n = j - i;
        const e = rMap ? rMap.get(n) : null;
        if (e) while (e.idx < e.pos.length && e.pos[e.idx] < j) e.idx++;
        if (e && e.idx < e.pos.length) {
          const close = e.pos[e.idx];
          let content = src.slice(j, close).replace(/\n/g, " ");
          if (content.length >= 2 && content[0] === " " && content[content.length - 1] === " " && !isBlank(content)) content = content.slice(1, -1);
          append({ k: "code", v: content });
          i = close + n;
        } else { addText(src.slice(i, j)); i = j; }
      } else if (c === "*" || c === "_" || c === "~") {
        i = delimRun(i, c);
      } else if (c === "[") {
        stack.push(append({ k: "bracket", img: false })); i++;
      } else if (c === "!") {
        if (src[i + 1] === "[") { stack.push(append({ k: "bracket", img: true })); i += 2; } else { addText("!"); i++; }
      } else if (c === "]") {
        i = closeBracket(i);
      } else if (c === "<") {
        const a = autolinkAt(src, i);
        if (a) { append({ k: "a", href: a.href, title: "", kids: [{ k: "text", v: a.text }] }); i = a.end; } else { addText("<"); i++; }
      } else { // h / H: bare http(s) URL
        const a = stack.length ? null : bareUrlAt(src, i);
        if (a) { append({ k: "a", href: a.href, title: "", kids: [{ k: "text", v: a.text }] }); i = a.end; } else { addText(c); i++; }
      }
    }
    processEmphasis(head);
    return collect(head.next, null);
  }

  // Plain text of inline nodes without recursion (nesting can be deep).
  function plainText(nodes) {
    let out = "";
    const stack = [];
    for (let i = nodes.length - 1; i >= 0; i--) stack.push(nodes[i]);
    while (stack.length) {
      const n = stack.pop();
      if (n.k === "text" || n.k === "code") out += unmark(n.v);
      else if (n.k === "br") out += "\n";
      else if (n.kids) for (let i = n.kids.length - 1; i >= 0; i--) stack.push(n.kids[i]);
      else if (n.k === "img") out += n.alt || "";
    }
    return out;
  }

  // ---- block parser ----------------------------------------------------------------------------------

  function parseFence(line) {
    const ind = leading(line);
    if (ind > 3) return null;
    const ch = line[ind];
    if (ch !== "`" && ch !== "~") return null;
    let n = 0;
    while (line[ind + n] === ch) n++;
    if (n < 3) return null;
    const info = line.slice(ind + n).trim();
    if (ch === "`" && info.indexOf("`") !== -1) return null;
    return { ch, n, ind, info };
  }

  function parseAtx(line) {
    const ind = leading(line);
    if (ind > 3 || line[ind] !== "#") return null;
    let n = 0;
    while (line[ind + n] === "#") n++;
    if (n > 6) return null;
    const next = line[ind + n];
    if (next !== undefined && next !== " " && next !== "\t") return null;
    let c = line.slice(ind + n).trim();
    let j = c.length;
    while (j > 0 && c[j - 1] === "#") j--;
    if (j === 0) c = ""; else if (j < c.length && (c[j - 1] === " " || c[j - 1] === "\t")) c = c.slice(0, j).trimEnd();
    return { level: n, text: c };
  }

  function isHr(line) {
    const ind = leading(line);
    if (ind > 3) return false;
    const ch = line[ind];
    if (ch !== "-" && ch !== "*" && ch !== "_") return false;
    let count = 0;
    for (let i = ind; i < line.length; i++) {
      const c = line[i];
      if (c === ch) count++; else if (c !== " " && c !== "\t") return false;
    }
    return count >= 3;
  }

  // "===" / "---" under a paragraph. Returns the heading level or 0.
  function setextLevel(line) {
    const ind = leading(line);
    if (ind > 3) return 0;
    const ch = line[ind];
    if (ch !== "=" && ch !== "-") return 0;
    let i = ind;
    while (line[i] === ch) i++;
    while (i < line.length && (line[i] === " " || line[i] === "\t")) i++;
    return i === line.length ? (ch === "=" ? 1 : 2) : 0;
  }

  function parseMarker(line) {
    const ind = leading(line);
    if (ind > 3) return null;
    const c = line[ind];
    let width = 0;
    let kind = "";
    let num = 0;
    if (c === "-" || c === "+" || c === "*") { width = 1; kind = c; } else if (c >= "0" && c <= "9") {
      let j = ind;
      while (line[j] >= "0" && line[j] <= "9" && j - ind < 9) j++;
      const d = line[j];
      if (d !== "." && d !== ")") return null;
      num = Number(line.slice(ind, j));
      width = j - ind + 1;
      kind = d + "o";
    } else return null;
    const after = line[ind + width];
    if (after !== undefined && after !== " " && after !== "\t") return null;
    const rest = line.slice(ind + width);
    const empty = isBlank(rest);
    let spaces = leading(rest);
    if (empty || spaces >= 5) spaces = 1;
    return { ind, kind, ordered: kind.length === 2, num, offset: ind + width + spaces, empty, first: empty ? "" : rest.slice(spaces) };
  }

  function quoteStrip(line) {
    const ind = leading(line);
    if (ind > 3 || line[ind] !== ">") return null;
    const rest = line.slice(ind + 1);
    return rest[0] === " " ? rest.slice(1) : rest;
  }

  function startsBlock(line) {
    if (parseFence(line) || parseAtx(line) || isHr(line) || quoteStrip(line) !== null) return true;
    const m = parseMarker(line);
    return !!m && !m.empty && (!m.ordered || m.num === 1);
  }

  function splitRow(line) {
    let s = line.trim();
    if (s[0] === "|") s = s.slice(1);
    if (s.length && s[s.length - 1] === "|" && s[s.length - 2] !== "\\") s = s.slice(0, -1);
    const cells = [];
    let cur = "";
    for (let i = 0; i < s.length; i++) {
      const c = s[i];
      if (c === "\\" && s[i + 1] === "|") { cur += "|"; i++; } else if (c === "|") { cells.push(cur.trim()); cur = ""; } else cur += c;
    }
    cells.push(cur.trim());
    return cells;
  }

  function parseDelimRow(line) {
    if (line.indexOf("|") === -1 || line.indexOf("-") === -1) return null;
    const cells = splitRow(line);
    const aligns = [];
    for (const cell of cells) {
      let a = 0;
      let b = cell.length;
      const left = cell[0] === ":";
      const right = cell.length > 1 && cell[b - 1] === ":";
      if (left) a = 1;
      if (right) b--;
      if (b - a < 1) return null;
      for (let i = a; i < b; i++) if (cell[i] !== "-") return null;
      aligns.push(left && right ? "center" : right ? "right" : left ? "left" : "");
    }
    return aligns;
  }

  // Returns an array of block nodes; `.gap` is true when a blank line sits between two of them.
  function parseBlocks(lines, depth) {
    const out = [];
    const n = lines.length;
    let i = 0;
    let sawBlank = false;
    while (i < n) {
      const line = lines[i];
      if (isBlank(line)) { if (out.length) sawBlank = true; i++; continue; }
      if (sawBlank) { /** @type {any} */ (out).gap = true; sawBlank = false; }

      const fence = parseFence(line);
      if (fence) {
        const body = [];
        i++;
        while (i < n) {
          const f = lines[i];
          const fi = leading(f);
          if (fi <= 3 && f[fi] === fence.ch) {
            let k = fi;
            while (f[k] === fence.ch) k++;
            if (k - fi >= fence.n && isBlank(f.slice(k))) break;
          }
          body.push(f.slice(Math.min(leading(f), fence.ind)));
          i++;
        }
        const closed = i < n;
        if (closed) i++; // closing fence
        const lang = fence.info.split(/\s+/)[0] || "";
        out.push({ t: "code", lang: lang.slice(0, 40), text: body.join("\n"), closed });
        continue;
      }

      const atx = parseAtx(line);
      if (atx) { out.push({ t: "h", level: atx.level, text: atx.text }); i++; continue; }
      if (isHr(line)) { out.push({ t: "hr" }); i++; continue; }

      if (quoteStrip(line) !== null) {
        const start = i;
        const q = [];
        while (i < n) {
          const s = quoteStrip(lines[i]);
          if (s !== null) { q.push(s); i++; continue; }
          if (isBlank(lines[i]) || !q.length || isBlank(q[q.length - 1]) || startsBlock(lines[i])) break;
          q.push(lines[i]); i++;
        }
        out.push(depth >= MAX_DEPTH ? { t: "raw", text: lines.slice(start, i).join("\n") } : { t: "quote", kids: parseBlocks(q, depth + 1) });
        continue;
      }

      const marker = parseMarker(line);
      if (marker) {
        const start = i;
        const items = [];
        let loose = false;
        let cur = marker;
        for (;;) {
          const body = [cur.first];
          const contentIndent = cur.offset;
          i++;
          let blanks = 0;
          while (i < n) {
            const l = lines[i];
            if (isBlank(l)) { body.push(""); blanks++; i++; continue; }
            if (leading(l) >= contentIndent) { body.push(l.slice(contentIndent)); blanks = 0; i++; continue; }
            if (blanks === 0 && !isBlank(body[body.length - 1]) && !startsBlock(l) && !parseMarker(l)) { body.push(trimStart(l)); i++; continue; }
            break;
          }
          let end = body.length;
          while (end > 0 && body[end - 1] === "") end--;
          items.push(body.slice(0, end));
          // next item?
          let j = i - blanks;
          let k = j;
          while (k < n && isBlank(lines[k])) k++;
          const nm = k < n && !isHr(lines[k]) ? parseMarker(lines[k]) : null;
          if (nm && nm.kind === marker.kind) {
            if (k > j) loose = true;
            cur = nm;
            i = k;
            continue;
          }
          i = j;
          break;
        }
        if (depth >= MAX_DEPTH) { out.push({ t: "raw", text: lines.slice(start, i).join("\n") }); continue; }
        const parsed = items.map((body) => parseBlocks(body, depth + 1));
        if (parsed.some((blocks) => blocks.gap)) loose = true;
        out.push({ t: "list", ordered: marker.ordered, start: marker.num, loose, items: parsed });
        continue;
      }

      if (line.indexOf("|") !== -1 && i + 1 < n) {
        const aligns = parseDelimRow(lines[i + 1]);
        const header = aligns ? splitRow(line) : null;
        if (aligns && header && header.length === aligns.length) {
          const rows = [];
          i += 2;
          while (i < n && !isBlank(lines[i]) && !startsBlock(lines[i])) {
            const cells = splitRow(lines[i]);
            while (cells.length < header.length) cells.push("");
            rows.push(cells.slice(0, header.length));
            i++;
          }
          out.push({ t: "table", aligns, header, rows });
          continue;
        }
      }

      // paragraph (or setext heading)
      const para = [trimStart(line)];
      i++;
      let heading = 0;
      while (i < n) {
        const l = lines[i];
        if (isBlank(l)) break;
        const lvl = setextLevel(l);
        if (lvl) { heading = lvl; i++; break; }
        if (startsBlock(l)) break;
        para.push(trimStart(l));
        i++;
      }
      para[para.length - 1] = para[para.length - 1].trimEnd();
      const text = para.join("\n");
      out.push(heading ? { t: "h", level: heading, text } : { t: "p", text });
    }
    return out;
  }

  // ---- renderer --------------------------------------------------------------------------------------

  // Text with citation markers: the text, and after each marker the badge options.citation(ids) draws (or nothing).
  function appendText(ctx, parent, value) {
    const doc = ctx.doc;
    if (value.indexOf(MARK_OPEN) === -1) { parent.appendChild(doc.createTextNode(value)); return; }
    const re = new RegExp(MARK_RE.source, "g");
    let at = 0;
    let found;
    while ((found = re.exec(value)) !== null) {
      if (found.index > at) parent.appendChild(doc.createTextNode(value.slice(at, found.index)));
      at = found.index + found[0].length;
      const ids = ctx.cites ? ctx.cites[Number(found[0].slice(1, -1))] : null;
      let badge = null;
      if (ids && typeof ctx.options.citation === "function") { try { badge = ctx.options.citation(ids); } catch { badge = null; } }
      if (badge) parent.appendChild(badge);
    }
    if (at < value.length) parent.appendChild(doc.createTextNode(value.slice(at)));
  }

  function renderInline(ctx, parent, nodes, depth) {
    const doc = ctx.doc;
    for (const node of nodes) {
      switch (node.k) {
        case "text": appendText(ctx, parent, node.v); break;
        case "br": parent.appendChild(doc.createElement("br")); break;
        case "code": { const el = doc.createElement("code"); el.textContent = unmark(node.v); parent.appendChild(el); break; }
        case "em": case "strong": case "del": {
          if (depth >= MAX_INLINE_DEPTH) { parent.appendChild(doc.createTextNode(plainText(node.kids))); break; }
          const el = doc.createElement(node.k === "del" ? "del" : node.k);
          renderInline(ctx, el, node.kids, depth + 1);
          parent.appendChild(el);
          break;
        }
        case "a": {
          if (depth >= MAX_INLINE_DEPTH) { parent.appendChild(doc.createTextNode(plainText(node.kids))); break; }
          const el = doc.createElement("a");
          if (node.rel) {
            // A file of the session: an image opens in a new tab, anything else is downloaded (docs/CEF_R5B_OUTPUTS.md 1).
            let file = null;
            if (typeof ctx.options.resolveLink === "function") { try { file = ctx.options.resolveLink(node.href); } catch { file = null; } }
            if (!file || typeof file.url !== "string" || !file.url) { renderInline(ctx, parent, node.kids, depth + 1); break; }
            el.setAttribute("href", file.url);
            el.setAttribute("data-role", "md-file-link");
            el.setAttribute("data-kind", file.image ? "image" : "download");
            if (file.image) { el.setAttribute("target", "_blank"); el.setAttribute("rel", "noopener noreferrer"); }
            else {
              el.setAttribute("download", typeof file.name === "string" ? file.name : "");
              if (file.bindDownload) file.bindDownload(el);
            }
          } else {
            el.setAttribute("href", node.href);
            el.setAttribute("target", "_blank");
            el.setAttribute("rel", "noopener noreferrer");
          }
          if (node.title) el.setAttribute("title", node.title);
          renderInline(ctx, el, node.kids, depth + 1);
          parent.appendChild(el);
          break;
        }
        case "img": {
          let url = null;
          if (typeof ctx.options.resolveImage === "function") {
            try { url = ctx.options.resolveImage(node.src); } catch { url = null; }
          }
          if (typeof url === "string" && url) {
            // The picture is a link to the file (a new tab); when it cannot be loaded the link keeps the name.
            const name = node.alt || String(node.src).split("/").pop() || "이미지";
            const link = doc.createElement("a");
            link.className = "md-image-link";
            link.setAttribute("href", url);
            link.setAttribute("target", "_blank");
            link.setAttribute("rel", "noopener noreferrer");
            link.setAttribute("data-role", "md-image-link");
            const el = doc.createElement("img");
            el.setAttribute("src", url);
            el.setAttribute("alt", node.alt);
            el.setAttribute("loading", "lazy");
            el.setAttribute("data-role", "md-image");
            if (node.title) el.setAttribute("title", node.title);
            el.addEventListener("error", () => {
              if (Array.prototype.indexOf.call(link.children, el) !== -1) link.removeChild(el);
              link.className = "md-image-link is-failed";
              link.setAttribute("data-role", "md-image-failed");
              link.textContent = name;
            });
            link.appendChild(el);
            parent.appendChild(link);
          } else {
            const span = doc.createElement("span");
            span.className = "md-image-fallback";
            span.textContent = node.alt ? `${node.alt} (${node.src})` : node.src;
            parent.appendChild(span);
          }
          break;
        }
        default: break;
      }
    }
  }

  const inline = (ctx, parent, text) => renderInline(ctx, parent, parseInline(text, ctx.options.resolveLink), 0);

  // A paragraph made only of image lines (one picture per line) -> its image nodes; else null.
  function imageLines(ctx, text) {
    if (typeof ctx.options.resolveImage !== "function") return null;
    const nodes = [];
    for (const line of text.split("\n")) {
      const found = parseInline(line.trim(), ctx.options.resolveLink);
      if (found.length !== 1 || found[0].k !== "img") return null;
      nodes.push(found[0]);
    }
    return nodes.length ? nodes : null;
  }

  // Pictures of an answer: several lines make one horizontal strip, one line a single square preview.
  function imageBlock(ctx, parent, nodes) {
    const doc = ctx.doc;
    const strip = nodes.length > 1;
    const box = doc.createElement("div");
    box.className = strip ? "md-images is-strip" : "md-images is-single";
    box.setAttribute("data-role", strip ? "md-image-strip" : "md-image-single");
    if (strip) { box.setAttribute("role", "group"); box.setAttribute("aria-label", "만든 이미지"); }
    renderInline(ctx, box, nodes, 0);
    parent.appendChild(box);
  }

  function codeBlock(ctx, block) {
    const doc = ctx.doc;
    const wrap = doc.createElement("div");
    wrap.className = "md-code";
    wrap.setAttribute("data-role", "md-code");
    const copy = ctx.options.copy;
    if (block.lang || typeof copy === "function") {
      const head = doc.createElement("div");
      head.className = "md-code-head";
      const lang = doc.createElement("span");
      lang.className = "md-code-lang";
      lang.textContent = block.lang;
      head.appendChild(lang);
      if (typeof copy === "function") {
        const btn = doc.createElement("button");
        btn.className = "md-copy";
        btn.textContent = "복사";
        btn.setAttribute("type", "button");
        btn.setAttribute("data-role", "md-copy");
        btn.setAttribute("aria-label", "코드 복사");
        btn.addEventListener("click", async () => {
          try { await copy(block.text); } catch { return; }
          btn.textContent = "복사됨";
          const later = ctx.options.setTimeout || (typeof setTimeout === "function" ? setTimeout : null);
          if (later) later(() => { btn.textContent = "복사"; }, FLASH_MS);
        });
        head.appendChild(btn);
      }
      wrap.appendChild(head);
    }
    const pre = doc.createElement("pre");
    pre.setAttribute("tabindex", "0");
    const code = doc.createElement("code");
    if (block.lang) code.setAttribute("data-lang", block.lang);
    code.textContent = unmark(block.text);
    pre.appendChild(code);
    wrap.appendChild(pre);
    return wrap;
  }

  function tableBlock(ctx, block) {
    const doc = ctx.doc;
    const wrap = doc.createElement("div");
    wrap.className = "md-table-wrap";
    const table = doc.createElement("table");
    const cell = (tag, text, align) => {
      const el = doc.createElement(tag);
      if (align) el.setAttribute("data-align", align);
      inline(ctx, el, text);
      return el;
    };
    const thead = doc.createElement("thead");
    const hr = doc.createElement("tr");
    block.header.forEach((text, c) => hr.appendChild(cell("th", text, block.aligns[c])));
    thead.appendChild(hr);
    table.appendChild(thead);
    const tbody = doc.createElement("tbody");
    for (const row of block.rows) {
      const tr = doc.createElement("tr");
      row.forEach((text, c) => tr.appendChild(cell("td", text, block.aligns[c])));
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    wrap.appendChild(table);
    const save = ctx.options.saveTable;
    if (typeof save !== "function" || ctx.options.streaming === true) return wrap;
    return tableWithSave(ctx, block, wrap, save);
  }

  // ---- CSV export of one finished table ----------------------------------------------------------------

  const CSV_NAME = "나루-표.csv";
  const PLAIN_NUMBER = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$/;
  const FORMULA_START = /^[\s\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069]*[=+@-]/;

  // One cell: the displayed text (emphasis, code, link labels, image alt), inert in a spreadsheet, quoted per RFC 4180.
  function csvCell(text, ctx) {
    let v = plainText(parseInline(text, ctx.options.resolveLink)).replace(/\r\n?|\n/g, "\n");
    if (!PLAIN_NUMBER.test(v) && (FORMULA_START.test(v) || /^[\t\r]/.test(v))) v = "'" + v;
    return /[",\r\n]/.test(v) ? '"' + v.replace(/"/g, '""') + '"' : v;
  }

  function tableToCsv(ctx, block) {
    const width = block.header.length;
    const line = (cells) => {
      const out = [];
      for (let c = 0; c < width; c++) out.push(csvCell(cells[c] === undefined ? "" : cells[c], ctx));
      return out.join(",");
    };
    return "\uFEFF" + [line(block.header)].concat(block.rows.map(line)).join("\r\n") + "\r\n";
  }

  // The finished-answer table with a "CSV로 저장" button: one click hands only this table to options.saveTable(csv, filename).
  function tableWithSave(ctx, block, wrap, save) {
    const doc = ctx.doc;
    const box = doc.createElement("div");
    box.className = "md-table-block";
    const bar = doc.createElement("div");
    bar.className = "md-table-actions";
    const btn = doc.createElement("button");
    btn.className = "ui-button ui-button--outline ui-button--sm";
    btn.textContent = "CSV로 저장";
    btn.setAttribute("type", "button");
    btn.setAttribute("data-role", "md-table-save");
    btn.setAttribute("aria-label", "이 표를 CSV 파일로 저장");
    const note = doc.createElement("span");
    note.className = "md-table-note";
    note.setAttribute("role", "status");
    note.setAttribute("data-role", "md-table-note");
    note.hidden = true;
    let pending = false;
    btn.addEventListener("click", async () => {
      if (pending) return;
      pending = true;
      btn.setAttribute("aria-busy", "true");
      let ok = true;
      try { await save(tableToCsv(ctx, block), CSV_NAME); } catch { ok = false; }
      pending = false;
      btn.removeAttribute("aria-busy");
      note.className = ok ? "md-table-note" : "md-table-note is-error";
      note.setAttribute("role", ok ? "status" : "alert");
      note.textContent = ok ? "파일 저장을 요청했습니다." : "표를 저장하지 못했습니다. 다시 시도해 주세요.";
      note.hidden = false;
    });
    bar.appendChild(btn);
    bar.appendChild(note);
    box.appendChild(bar);
    box.appendChild(wrap);
    return box;
  }

  function listItem(ctx, blocks, loose) {
    const doc = ctx.doc;
    const li = doc.createElement("li");
    let first = blocks[0];
    let task = null;
    if (first && first.t === "p") {
      const m = /^\[([ xX])\](?:[ \t]+|$)/.exec(first.text);
      if (m) { task = m[1] !== " "; first = { t: "p", text: first.text.slice(m[0].length) }; }
    }
    const list = first === blocks[0] ? blocks : [first, ...blocks.slice(1)];
    if (task !== null) {
      const box = doc.createElement("input");
      box.setAttribute("type", "checkbox");
      box.setAttribute("disabled", "");
      box.disabled = true;
      if (task) { box.setAttribute("checked", ""); box.checked = true; }
      box.className = "md-task";
      li.className = "md-task-item";
      li.appendChild(box);
    }
    renderBlocks(ctx, list, li, !loose);
    return li;
  }

  function renderBlocks(ctx, blocks, parent, tight) {
    const doc = ctx.doc;
    for (const b of blocks) {
      switch (b.t) {
        case "p":
          if (!tight) { const pics = imageLines(ctx, b.text); if (pics) { imageBlock(ctx, parent, pics); break; } }
          if (tight) { inline(ctx, parent, b.text); } else { const p = doc.createElement("p"); inline(ctx, p, b.text); parent.appendChild(p); }
          break;
        case "raw": { const p = doc.createElement("p"); p.className = "md-raw"; p.textContent = b.text; parent.appendChild(p); break; }
        case "h": { const el = doc.createElement("h" + b.level); inline(ctx, el, b.text); parent.appendChild(el); break; }
        case "hr": parent.appendChild(doc.createElement("hr")); break;
        case "code": {
          // A `visual` block is an HTML document to draw, when the view can draw one (options.visual); anything
          // it does not take stays a code block.
          let drawn = null;
          if (b.lang === "visual" && typeof ctx.options.visual === "function") {
            try { drawn = ctx.options.visual(unmark(b.text), { closed: b.closed === true }); } catch { drawn = null; }
          }
          // A draft block (draft-preview.js) is drawn only from a finished answer; otherwise it stays a code block.
          if (!drawn && typeof ctx.options.draft === "function") {
            try { drawn = ctx.options.draft(b.lang, unmark(b.text), b.closed === true); } catch { drawn = null; }
          }
          parent.appendChild(drawn || codeBlock(ctx, b));
          break;
        }
        case "quote": { const el = doc.createElement("blockquote"); renderBlocks(ctx, b.kids, el, false); parent.appendChild(el); break; }
        case "list": {
          const el = doc.createElement(b.ordered ? "ol" : "ul");
          if (b.ordered && b.start !== 1) el.setAttribute("start", String(b.start));
          for (const item of b.items) el.appendChild(listItem(ctx, item, b.loose));
          parent.appendChild(el);
          break;
        }
        case "table": parent.appendChild(tableBlock(ctx, b)); break;
        default: break;
      }
    }
  }

  // options: { streaming, copy(text), resolveImage(src) -> url | falsy, resolveLink(path) -> { url, image, name } | falsy
  // (a relative link target: a file of the session), citation(ids) -> element | falsy (the badge after a cited sentence), setTimeout,
  // visual(html, { closed }) -> element | falsy (what a ```visual block is drawn as; falsy leaves the code block),
  // draft(lang, text, closed) -> element | falsy (what a fenced draft block is drawn as; falsy leaves the code block),
  // saveTable(csv, filename) -> void | Promise (a finished answer only: adds a "CSV로 저장" button beside each table; a throw is shown as a failure) }
  function renderMarkdown(doc, text, options) {
    const opts = options || {};
    const el = doc.createElement("div");
    el.className = "md";
    el.setAttribute("data-role", "markdown");
    const src = typeof text === "string" ? text : "";
    if (src.length > MAX_INPUT) {
      el.className = "md is-plain";
      el.textContent = src;
      return el;
    }
    const cites = typeof opts.citation === "function" ? [] : null;
    const clean = cleanText(src.replace(/\r\n?/g, "\n").replace(/\u0000/g, "�").replace(/[\uE000\uE001]/g, ""), opts.streaming === true, cites);
    const lines = clean.split("\n").map(expandLeadingTabs);
    renderBlocks({ doc, options: opts, cites }, parseBlocks(lines, 0), el, false);
    return el;
  }

  // The text of an answer for the clipboard: a closed citation becomes [sentence](address of the first known source),
  // a tag that wraps nothing becomes [host](address) where it stood.
  // address(ids) -> string | falsy. A citation without a known source leaves the sentence; other tags go as in the view.
  function citationsToLinks(text, address) {
    const src = String(text);
    let out = "";
    let at = 0;
    for (;;) {
      const open = src.indexOf("<citation", at);
      if (open === -1) break;
      const next = src[open + 9];
      const gt = src.indexOf(">", open);
      if (!(next === " " || next === ">" || next === "\t" || next === "\n") || gt === -1 || gt - open > 4096) { out += src.slice(at, open + 9); at = open + 9; continue; }
      const close = src.indexOf("</citation>", gt);
      const again = src.indexOf("<citation", gt);
      let url = null;
      try { url = address(citationRefs(src.slice(open, gt))); } catch { url = null; }
      if (url) url = url.replace(/\(/g, "%28").replace(/\)/g, "%29");
      const alone = src[gt - 1] === "/" || close === -1 || (again !== -1 && again < close);
      const sentence = alone ? "" : src.slice(gt + 1, close);
      if (!sentence.trim()) {
        // Nothing is wrapped: the host of the source, as the badge shows it.
        let host = "";
        try { host = url ? new URL(url).hostname.replace(/^www\./, "") : ""; } catch { host = ""; }
        const before = src.slice(at, open);
        out += before + (host ? (!before || /\s$/.test(before) ? "" : " ") + "[" + host + "](" + url + ")" : "") + sentence;
        at = alone ? gt + 1 : close + 11;
        continue;
      }
      out += src.slice(at, open) + (url ? "[" + sentence.replace(/[\[\]]/g, "\\$&") + "](" + url + ")" : sentence);
      at = close + 11;
    }
    return cleanText(out + src.slice(at), false, null);
  }

  const api = { renderMarkdown, safeHref, citationsToLinks, MAX_INPUT, MAX_DEPTH };
  r.NaruMarkdown = api;
  if (typeof module === "object" && module.exports) module.exports = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
