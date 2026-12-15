// Naru REPL page helper.
//
// The host injects this file into an isolated world of every frame
// (Page.createIsolatedWorld + Runtime.evaluate) and calls it with
// Runtime.callFunctionOn:  globalThis.__naruHelper.call(name, args) -> JSON text
//   {"ok":true,"v":<value>}  |  {"ok":false,"e":{"name":"\u2026","message":"\u2026"}}
// Page scripts cannot see it. Only real DOM APIs are used; marks live on the
// JavaScript side (WeakMap), never in DOM attributes. See OPS.md for the table
// of functions and their permission classes.
(() => {
  'use strict';
  const VERSION = 1;
  if (globalThis.__naruHelper && globalThis.__naruHelper.v === VERSION) return 'present';

  // ---------------------------------------------------------------- limits
  const MAX_TEXT_NODE_CHARS = 200;
  const TEXT_KEEP_CHARS = 160;
  const SNAPSHOT_TEXT_MAX_BYTES = 16384;
  const SNAPSHOT_TRUNCATED = ' ... [snapshot truncated at 16 KiB; narrow it with { interactive: true }, selector or ref]';
  const RAW_TREE_MAX_BYTES = 262144;       // transport bound when the caller applies the 16 KiB cut itself
  const RECOVERY_SCAN_LIMIT = 5000;
  const DEFAULT_MAX_DEPTH = 50;
  const OPTION_TEXT_MAX = 100;
  const URL_MAX_CHARS = 128;
  const DOM_DEPTH_GUARD = 600;
  const STABLE_SAMPLE_MAX_AGE_MS = 2000;
  const FRAME_MARK = '\u0001F';

  // ---------------------------------------------------------------- errors
  class HelperError extends Error {
    constructor(name, message) { super(message); this.name = name; }
  }
  const fail = (message, name = 'Error') => { throw new HelperError(name, message); };
  const staleRef = shown => fail('Ref "' + shown + '" is stale \u2014 the element was removed or the page changed. Take a new snapshot and retry.', 'RefStaleError');

  // ---------------------------------------------------------------- text utilities
  const norm = s => (s == null ? '' : String(s)).replace(/\s+/g, ' ').trim();
  const quote = s => '"' + String(s).replace(/\\/g, '\\\\').replace(/"/g, '\\"') + '"';
  const encoder = new TextEncoder();
  const utf8Length = s => encoder.encode(s).length;
  function cutUtf8(text, maxBytes) {
    const bytes = encoder.encode(text);
    if (bytes.length <= maxBytes) return text;
    let end = maxBytes;
    while (end > 0 && (bytes[end] & 0xC0) === 0x80) end--;    // never split a code point
    return new TextDecoder().decode(bytes.subarray(0, end));
  }
  const TRACKING_PARAM = /^(utm_[a-z0-9_]+|gclid|gclsrc|dclid|gbraid|wbraid|fbclid|msclkid|yclid|twclid|ttclid|igshid|li_fat_id|mc_cid|mc_eid|mkt_tok|_ga|_gl|_hsenc|_hsmi|vero_id|oly_anon_id|oly_enc_id|s_cid)$/i;
  // Shorter address for the model: tracking parameters removed, at most 128 characters.
  function shortUrl(raw) {
    let text = String(raw || '');
    try {
      const url = new URL(text);
      let changed = false;
      for (const key of [...url.searchParams.keys()]) {
        if (TRACKING_PARAM.test(key)) { url.searchParams.delete(key); changed = true; }
      }
      if (changed) text = url.toString();
    } catch { /* not an absolute address: keep as is */ }
    return text.length > URL_MAX_CHARS ? text.slice(0, URL_MAX_CHARS - 1) + '\u2026' : text;
  }
  function matcher(step) {
    if (step.re) {
      const re = new RegExp(step.re.source, (step.re.flags || '').replace(/[gy]/g, ''));
      return { test: s => re.test(s), mayContain: () => true };
    }
    const wanted = norm(step.text);
    const lower = wanted.toLowerCase();
    if (step.exact) return { test: s => s === wanted, mayContain: s => s.includes(wanted) };
    return { test: s => s.toLowerCase().includes(lower), mayContain: s => s.toLowerCase().includes(lower) };
  }

  // ---------------------------------------------------------------- composed tree
  let overlayHost = null;
  const ownNodes = new WeakSet();     // label layers we add; not counted as page changes
  const SKIP_TAGS = new Set(['script', 'style', 'noscript', 'template', 'head', 'meta', 'link', 'title', 'base', 'param', 'source', 'track']);
  function composedChildren(el) {
    if (el.shadowRoot) return el.shadowRoot.childNodes;
    if (el.localName === 'slot' && typeof el.assignedNodes === 'function') {
      const assigned = el.assignedNodes({ flatten: true });
      if (assigned.length) return assigned;
    }
    return el.childNodes;
  }
  function composedParent(node) {
    if (node.assignedSlot) return node.assignedSlot;
    const parent = node.parentNode;
    if (parent && parent.nodeType === 11 && parent.host) return parent.host;     // shadow root -> host
    return parent && parent.nodeType === 1 ? parent : null;
  }
  function composedContains(outer, inner) {
    for (let node = inner; node; node = composedParent(node)) if (node === outer) return true;
    return false;
  }
  // Elements below `root` (a Document, ShadowRoot or Element) in composed order, open shadow roots included.
  function* elementsUnder(root, limit = Infinity) {
    const start = root.nodeType === 9 ? root.documentElement : root;
    if (!start) return;
    const stack = [];
    const pushChildren = node => {
      const kids = node.nodeType === 1 ? composedChildren(node) : node.childNodes;
      for (let i = kids.length - 1; i >= 0; i--) if (kids[i].nodeType === 1) stack.push(kids[i]);
    };
    if (root.nodeType === 9) stack.push(start); else pushChildren(start);
    let seen = 0;
    while (stack.length) {
      const el = stack.pop();
      if (el === overlayHost) continue;
      if (++seen > limit) return;
      yield el;
      pushChildren(el);
    }
  }
  function deepActiveElement() {
    let active = document.activeElement;
    while (active && active.shadowRoot && active.shadowRoot.activeElement) active = active.shadowRoot.activeElement;
    return active && active !== document.body && active !== document.documentElement ? active : null;
  }

  // ---------------------------------------------------------------- visibility
  const styleOf = el => getComputedStyle(el);
  function ariaHiddenUp(el) {
    for (let node = el; node; node = composedParent(node)) {
      if (node.nodeType === 1 && node.getAttribute('aria-hidden') === 'true') return true;
    }
    return false;
  }
  // Rendered at all: display, content-visibility and visibility (boxes of zero size still count).
  function cssShown(el, cs = styleOf(el)) {
    if (cs.display === 'none') return false;
    if (cs.display !== 'contents' && typeof el.checkVisibility === 'function' && !el.checkVisibility()) return false;
    return cs.visibility === 'visible';
  }
  // Playwright's "visible": a non-empty box that is not visibility:hidden.
  function isVisible(el) {
    if (!el.isConnected) return false;
    const cs = styleOf(el);
    if (cs.display === 'contents') {
      for (const child of composedChildren(el)) {
        if (child.nodeType === 1 && isVisible(child)) return true;
        if (child.nodeType === 3 && norm(child.data)) {
          const range = document.createRange();
          range.selectNodeContents(child);
          const box = range.getBoundingClientRect();
          if (box.width > 0 && box.height > 0) return true;
        }
      }
      return false;
    }
    if (!cssShown(el, cs)) return false;
    const box = el.getBoundingClientRect();
    return box.width > 0 && box.height > 0;
  }
  const isDisabled = el => (typeof el.matches === 'function' && el.matches(':disabled')) || ariaTrueUp(el, 'aria-disabled');
  function ariaTrueUp(el, attribute) {
    for (let node = el; node; node = composedParent(node)) {
      if (node.nodeType === 1 && node.getAttribute(attribute) === 'true') return true;
    }
    return false;
  }

  // ---------------------------------------------------------------- roles
  const VALID_ROLES = new Set(('alert alertdialog application article banner blockquote button caption cell checkbox code columnheader combobox ' +
    'complementary contentinfo definition deletion dialog directory document emphasis feed figure form generic grid gridcell group heading img ' +
    'insertion link list listbox listitem log main marquee math menu menubar menuitem menuitemcheckbox menuitemradio meter navigation none note ' +
    'option paragraph presentation progressbar radio radiogroup region row rowgroup rowheader scrollbar search searchbox separator slider ' +
    'spinbutton status strong subscript superscript switch tab table tablist tabpanel term textbox time timer toolbar tooltip tree treegrid treeitem').split(' '));
  const INTERACTIVE_ROLES = new Set(['button', 'link', 'textbox', 'checkbox', 'radio', 'combobox', 'listbox', 'menuitem', 'menuitemcheckbox',
    'menuitemradio', 'option', 'searchbox', 'slider', 'spinbutton', 'switch', 'tab', 'treeitem']);
  const NAMED_CONTENT_ROLES = new Set(['cell', 'gridcell', 'columnheader', 'rowheader', 'listitem', 'article', 'region', 'main', 'navigation']);
  const NAME_FROM_CONTENT = new Set(['button', 'link', 'heading', 'cell', 'gridcell', 'columnheader', 'rowheader', 'checkbox', 'radio', 'menuitem',
    'menuitemcheckbox', 'menuitemradio', 'option', 'tab', 'treeitem', 'switch', 'tooltip', 'caption', 'term']);
  const TRANSPARENT_ROLES = new Set(['generic', 'none', 'paragraph', 'rowgroup', 'emphasis', 'strong', 'code', 'subscript', 'superscript',
    'insertion', 'deletion', 'time']);
  const INPUT_ROLE = { button: 'button', submit: 'button', reset: 'button', image: 'button', file: 'button', checkbox: 'checkbox', radio: 'radio',
    range: 'slider', number: 'spinbutton', search: 'searchbox' };
  const hasExplicitName = el => !!(norm(el.getAttribute('aria-label')) || norm(el.getAttribute('aria-labelledby')));
  function inSectioning(el) {
    for (let node = composedParent(el); node; node = composedParent(node)) {
      if (/^(article|aside|main|nav|section)$/.test(node.localName)) return true;
    }
    return false;
  }
  function implicitRole(el) {
    const tag = el.localName;
    switch (tag) {
      case 'a': case 'area': return el.hasAttribute('href') ? 'link' : 'generic';
      case 'article': return 'article';
      case 'aside': return 'complementary';
      case 'blockquote': return 'blockquote';
      case 'button': case 'summary': return 'button';
      case 'canvas': return 'canvas';
      case 'caption': return 'caption';
      case 'datalist': return 'listbox';
      case 'dd': return 'definition';
      case 'details': case 'fieldset': case 'optgroup': case 'address': case 'hgroup': return 'group';
      case 'dialog': return 'dialog';
      case 'dt': case 'dfn': return 'term';
      case 'figure': return 'figure';
      case 'footer': return inSectioning(el) ? 'generic' : 'contentinfo';
      case 'header': return inSectioning(el) ? 'generic' : 'banner';
      case 'form': return hasExplicitName(el) ? 'form' : 'generic';
      case 'section': return hasExplicitName(el) ? 'region' : 'generic';
      case 'h1': case 'h2': case 'h3': case 'h4': case 'h5': case 'h6': return 'heading';
      case 'hr': return 'separator';
      case 'iframe': case 'frame': return 'iframe';
      case 'img': return el.getAttribute('alt') === '' && !hasExplicitName(el) ? 'none' : 'img';
      case 'svg': return 'img';
      case 'input': {
        const type = (el.getAttribute('type') || 'text').toLowerCase();
        if (type === 'hidden') return 'none';
        if (INPUT_ROLE[type]) return INPUT_ROLE[type];
        return el.hasAttribute('list') ? 'combobox' : 'textbox';
      }
      case 'li': return 'listitem';
      case 'main': return 'main';
      case 'math': return 'math';
      case 'menu': case 'ol': case 'ul': return 'list';
      case 'meter': return 'meter';
      case 'nav': return 'navigation';
      case 'option': return 'option';
      case 'output': return 'status';
      case 'p': return 'paragraph';
      case 'progress': return 'progressbar';
      case 'search': return 'search';
      case 'select': return el.multiple || el.size > 1 ? 'listbox' : 'combobox';
      case 'table': return 'table';
      case 'tbody': case 'thead': case 'tfoot': return 'rowgroup';
      case 'td': {
        const table = el.closest('table');
        return table && /^(grid|treegrid)$/.test(table.getAttribute('role') || '') ? 'gridcell' : 'cell';
      }
      case 'th': return (el.getAttribute('scope') || '').toLowerCase() === 'row' ? 'rowheader' : 'columnheader';
      case 'tr': return 'row';
      case 'textarea': return 'textbox';
      case 'video': return 'video';
      case 'audio': return 'audio';
      default: return 'generic';
    }
  }
  function roleOf(el) {
    const attribute = el.getAttribute('role');
    if (attribute) {
      for (const token of attribute.toLowerCase().split(/\s+/)) {
        if (!VALID_ROLES.has(token)) continue;
        return token === 'presentation' ? 'none' : token;
      }
    }
    return implicitRole(el);
  }

  // ---------------------------------------------------------------- accessible name
  function pseudoText(el, which) {
    let content;
    try { content = getComputedStyle(el, which).content; } catch { return ''; }
    if (!content || content === 'none' || content === 'normal' || content.indexOf('"') < 0) return '';
    let out = '';
    for (const match of content.matchAll(/"((?:[^"\\]|\\.)*)"/g)) {
      out += match[1].replace(/\\([0-9a-fA-F]{1,6})\s?/g, (_, hex) => String.fromCodePoint(parseInt(hex, 16))).replace(/\\(.)/g, '$1');
    }
    return out.replace(/[\ue000-\uf8ff]|[\uDB80-\uDBFF][\uDC00-\uDFFF]/g, '');   // icon-font glyphs say nothing
  }
  const TEXT_INPUT_TYPES = new Set(['text', 'search', 'url', 'tel', 'email', 'password', 'number', '']);
  function valueText(el) {
    if (el.localName === 'textarea') return el.value;
    const type = (el.getAttribute('type') || 'text').toLowerCase();
    if (/^(button|submit|reset|image|checkbox|radio|file|hidden)$/.test(type)) return '';
    if (type === 'password') return '\u2022'.repeat(Math.min(el.value.length, 12));
    return el.value;
  }
  // Text alternative of a subtree. `skipControls` leaves embedded form controls out (label text).
  function textOf(node, skipControls, guard) {
    if (node.nodeType === 3) return node.data;
    if (node.nodeType !== 1) return '';
    const tag = node.localName;
    if (SKIP_TAGS.has(tag) || node === overlayHost) return '';
    if (node.getAttribute('aria-hidden') === 'true') return '';
    const cs = styleOf(node);
    if (cs.display === 'none') return '';
    const selfShown = cs.visibility === 'visible';
    if (guard.has(node)) return '';
    guard.add(node);
    const label = norm(node.getAttribute('aria-label'));
    if (label) return ' ' + label + ' ';
    if (tag === 'img' || tag === 'area') return ' ' + (node.getAttribute('alt') || '') + ' ';
    if (tag === 'svg') { const title = node.querySelector(':scope > title'); return title ? ' ' + title.textContent + ' ' : ''; }
    if (tag === 'input' || tag === 'textarea' || tag === 'select') {
      if (skipControls) return '';
      if (tag === 'select') return ' ' + [...node.selectedOptions].map(o => o.label || o.text).join(' ') + ' ';
      const type = (node.getAttribute('type') || 'text').toLowerCase();
      if (/^(button|submit|reset)$/.test(type)) return ' ' + (node.value || '') + ' ';
      return '';
    }
    if (tag === 'br') return ' ';
    let out = selfShown ? pseudoText(node, '::before') : '';
    for (const child of composedChildren(node)) {
      if (child.nodeType === 3) { if (selfShown) out += child.data; } else out += textOf(child, skipControls, guard);
    }
    if (selfShown) out += pseudoText(node, '::after');
    return /^(inline|contents|inline-block|inline-flex|inline-grid)$/.test(cs.display) ? out : ' ' + out + ' ';
  }
  function byIds(el, attribute) {
    const ids = (el.getAttribute(attribute) || '').split(/\s+/).filter(Boolean);
    const root = el.getRootNode();
    const found = [];
    for (const id of ids) {
      const target = typeof root.getElementById === 'function' ? root.getElementById(id) : null;
      if (target) found.push(target);
    }
    return found;
  }
  function accName(el, role) {
    const guard = new Set();
    if (el.hasAttribute('aria-labelledby')) {
      const text = norm(byIds(el, 'aria-labelledby').map(target => {
        // A hidden label still names its control.
        const own = norm(target.getAttribute('aria-label'));
        return own || target.textContent;
      }).join(' '));
      if (text) return text;
    }
    let text = norm(el.getAttribute('aria-label'));
    if (text) return text;
    const tag = el.localName;
    if (tag === 'input') {
      const type = (el.getAttribute('type') || 'text').toLowerCase();
      if (type === 'submit' || type === 'reset' || type === 'button') {
        text = norm(el.value) || (type === 'submit' ? 'Submit' : type === 'reset' ? 'Reset' : '');
        if (text) return text;
      }
      if (type === 'image') { text = norm(el.getAttribute('alt')) || norm(el.getAttribute('title')) || 'Submit'; return text; }
    }
    if (/^(input|select|textarea|meter|progress|output)$/.test(tag) && el.labels && el.labels.length) {
      text = norm([...el.labels].map(label => textOf(label, true, guard)).join(' '));
      if (text) return text;
    }
    if (tag === 'img' || tag === 'area') { text = norm(el.getAttribute('alt')); if (text) return text; }
    if (tag === 'fieldset') { const legend = el.querySelector(':scope > legend'); text = legend ? norm(textOf(legend, false, guard)) : ''; if (text) return text; }
    if (tag === 'figure') { const caption = el.querySelector(':scope > figcaption'); text = caption ? norm(textOf(caption, false, guard)) : ''; if (text) return text; }
    if (tag === 'table') { const caption = el.querySelector(':scope > caption'); text = caption ? norm(textOf(caption, false, guard)) : ''; if (text) return text; }
    if (tag === 'svg') { const title = el.querySelector(':scope > title'); text = title ? norm(title.textContent) : ''; if (text) return text; }
    if (tag === 'iframe' || tag === 'frame') { text = norm(el.getAttribute('title')) || norm(el.getAttribute('name')); if (text) return text; }
    if (tag === 'optgroup') { text = norm(el.getAttribute('label')); if (text) return text; }
    if (tag === 'option') { text = norm(el.label || el.text); if (text) return text; }
    if (NAME_FROM_CONTENT.has(role)) {
      let content = pseudoText(el, '::before');
      for (const child of composedChildren(el)) content += textOf(child, false, guard);
      content += pseudoText(el, '::after');
      text = norm(content);
      if (text) return text;
    }
    text = norm(el.getAttribute('title'));
    if (text) return text;
    if (tag === 'input' || tag === 'textarea') { text = norm(el.getAttribute('placeholder')); if (text) return text; }
    return '';
  }
  function explicitName(el) {
    if (el.hasAttribute('aria-labelledby')) {
      const text = norm(byIds(el, 'aria-labelledby').map(target => target.textContent).join(' '));
      if (text) return text;
    }
    return norm(el.getAttribute('aria-label'));
  }
  const nameFor = (el, role) => (TRANSPARENT_ROLES.has(role) ? explicitName(el) : accName(el, role));

  // ---------------------------------------------------------------- interactivity
  function isScrollable(el, cs) {
    const tag = el.localName;
    if (tag === 'html' || tag === 'body') return false;
    const y = /^(auto|scroll|overlay)$/.test(cs.overflowY) && el.scrollHeight > el.clientHeight + 1;
    const x = /^(auto|scroll|overlay)$/.test(cs.overflowX) && el.scrollWidth > el.clientWidth + 1;
    return (y || x) && el.clientHeight > 0 && el.clientWidth > 0;
  }
  function isInteractiveElement(el, cs, parentStyle) {
    const tag = el.localName;
    if (tag === 'a' || tag === 'area') { if (el.hasAttribute('href')) return true; }
    else if (tag === 'button' || tag === 'select' || tag === 'textarea' || tag === 'summary') return true;
    else if (tag === 'input') return (el.getAttribute('type') || '').toLowerCase() !== 'hidden';
    if (el.isContentEditable) {
      const parent = el.parentElement;
      if (!parent || !parent.isContentEditable) return true;
    }
    if (el.hasAttribute('tabindex') && !(parseInt(el.getAttribute('tabindex'), 10) < 0)) return true;
    if (el.hasAttribute('onclick') || el.hasAttribute('onmousedown') || el.hasAttribute('onpointerdown')) return true;
    if (cs.cursor === 'pointer' && tag !== 'html' && tag !== 'body') {
      const parent = parentStyle || (el.parentElement ? styleOf(el.parentElement) : null);
      if (!parent || parent.cursor !== 'pointer') return true;
    }
    return false;
  }

  // ---------------------------------------------------------------- ref registry
  // marks: element -> {ref, role, name} (survives snapshots, so an unchanged element keeps its ref)
  // registry: ref -> {el, role, name, nth} (only what the latest snapshot printed)
  const marks = new WeakMap();
  let registry = new Map();
  let refSeq = 0;
  function recoverBySignature(entry) {
    let index = 0;
    for (const el of elementsUnder(document, RECOVERY_SCAN_LIMIT)) {
      if (roleOf(el) !== entry.role) continue;
      if (nameFor(el, entry.role) !== entry.name) continue;
      if (ariaHiddenUp(el) || !cssShown(el)) continue;
      if (index++ === entry.nth) return el;
    }
    return null;
  }
  function deref(ref, shown) {
    const entry = registry.get(ref);
    if (!entry) staleRef(shown || ref);
    if (entry.el.isConnected) return entry.el;
    const found = recoverBySignature(entry);
    if (!found) staleRef(shown || ref);
    entry.el = found;
    marks.set(found, { ref, role: entry.role, name: entry.name });
    return found;
  }

  // ---------------------------------------------------------------- selector chains
  function splitTop(text, separator) {
    const parts = [];
    let depth = 0, quoteChar = '', start = 0;
    for (let i = 0; i < text.length; i++) {
      const ch = text[i];
      if (quoteChar) { if (ch === '\\') i++; else if (ch === quoteChar) quoteChar = ''; continue; }
      if (ch === '"' || ch === "'") quoteChar = ch;
      else if (ch === '(' || ch === '[') depth++;
      else if (ch === ')' || ch === ']') depth--;
      else if (depth === 0 && text.startsWith(separator, i)) { parts.push(text.slice(start, i)); start = i + separator.length; i = start - 1; }
    }
    parts.push(text.slice(start));
    return parts;
  }
  function findHasText(selector) {
    let depth = 0, quoteChar = '';
    for (let i = 0; i < selector.length; i++) {
      const ch = selector[i];
      if (quoteChar) { if (ch === '\\') i++; else if (ch === quoteChar) quoteChar = ''; continue; }
      if (ch === '"' || ch === "'") { quoteChar = ch; continue; }
      if (ch === '[') depth++; else if (ch === ']') depth--;
      if (depth === 0 && selector.startsWith(':has-text(', i)) {
        let end = i + 10, inner = 1, q = '';
        for (; end < selector.length; end++) {
          const c = selector[end];
          if (q) { if (c === '\\') end++; else if (c === q) q = ''; continue; }
          if (c === '"' || c === "'") q = c; else if (c === '(') inner++; else if (c === ')' && --inner === 0) break;
        }
        if (inner !== 0) fail('Unterminated :has-text() in selector "' + selector + '"');
        let argument = selector.slice(i + 10, end).trim();
        if (/^(["']).*\1$/s.test(argument)) argument = argument.slice(1, -1).replace(/\\(.)/g, '$1');
        return { start: i, end: end + 1, text: argument };
      }
    }
    return null;
  }
  function rootsUnder(scope) {
    const roots = [scope];
    if (scope.nodeType === 1 && scope.shadowRoot) roots.push(scope.shadowRoot);
    for (const el of elementsUnder(scope)) if (el.shadowRoot) roots.push(el.shadowRoot);
    return roots;
  }
  function queryAll(scope, selector) {
    const text = selector.trim();
    const relative = /^[>+~]/.test(text);
    const out = [];
    try {
      if (scope.nodeType === 1) {
        for (const el of scope.querySelectorAll(':scope ' + text)) out.push(el);
        if (!relative) {
          for (const root of rootsUnder(scope)) if (root !== scope) for (const el of root.querySelectorAll(text)) out.push(el);
        }
      } else {
        if (relative) fail('Selector "' + selector + '" starts with a combinator but has no scope');
        for (const root of rootsUnder(scope)) for (const el of root.querySelectorAll(text)) out.push(el);
      }
    } catch (error) {
      if (error instanceof HelperError) throw error;
      fail('Invalid selector "' + selector + '": ' + error.message, 'SyntaxError');
    }
    return out;
  }
  function cssIn(scope, selector) {
    const out = new Set();
    for (const part of splitTop(selector, ',')) {
      if (!part.trim()) continue;
      const found = findHasText(part);
      if (!found) { for (const el of queryAll(scope, part)) out.add(el); continue; }
      const wanted = norm(found.text).toLowerCase();
      const left = part.slice(0, found.start).trim() || '*';
      let rest = part.slice(found.end);
      let base = cssIn(scope, left).filter(el => norm(el.textContent).toLowerCase().includes(wanted));
      const tail = /^[^\s>+~]+/.exec(rest);                // more of the same compound: .x[y]:hover
      if (tail && !rest.startsWith(':has-text(')) {
        base = base.filter(el => { try { return el.matches(tail[0]); } catch { fail('Invalid selector "' + selector + '"', 'SyntaxError'); } });
        rest = rest.slice(tail[0].length);
      }
      if (rest.startsWith(':has-text(')) rest = '*' + rest;  // chained :has-text() on the same compound is rare; treat as self filter
      if (!rest.trim()) { for (const el of base) out.add(el); continue; }
      if (rest.startsWith('*:has-text(')) {
        const again = findHasText(rest);
        const second = norm(again.text).toLowerCase();
        base = base.filter(el => norm(el.textContent).toLowerCase().includes(second));
        rest = rest.slice(again.end);
        if (!rest.trim()) { for (const el of base) out.add(el); continue; }
      }
      for (const el of base) for (const inner of cssIn(el, rest)) out.add(inner);
    }
    return [...out];
  }
  function ownText(el) {
    const tag = el.localName;
    if (tag === 'input') {
      const type = (el.getAttribute('type') || '').toLowerCase();
      return type === 'button' || type === 'submit' || type === 'reset' ? norm(el.value) : '';
    }
    return norm(el.textContent);
  }
  function textIn(scopes, step) {
    const match = matcher(step);
    const out = [];
    const walk = el => {
      if (SKIP_TAGS.has(el.localName) || el === overlayHost) return false;
      const text = ownText(el);
      if (!match.mayContain(text)) return false;
      let inner = false;
      for (const child of composedChildren(el)) if (child.nodeType === 1 && walk(child)) inner = true;
      if (inner) return true;
      if (!match.test(text)) return false;
      out.push(el);
      return true;
    };
    for (const scope of scopes) {
      const start = scope.nodeType === 9 ? scope.documentElement : scope;
      if (!start) continue;
      for (const child of (scope.nodeType === 9 ? [start] : composedChildren(start))) if (child.nodeType === 1) walk(child);
    }
    return out;
  }
  function roleIn(scopes, step) {
    const match = step.name != null || step.re ? matcher({ text: step.name, re: step.re, exact: step.exact }) : null;
    const out = [];
    for (const scope of scopes) {
      for (const el of elementsUnder(scope)) {
        if (roleOf(el) !== step.role) continue;
        if (!step.includeHidden && (ariaHiddenUp(el) || !cssShown(el))) continue;
        if (match && !match.test(nameFor(el, step.role))) continue;
        if (step.checked != null && checkedOf(el) !== step.checked) continue;
        if (step.disabled != null && isDisabled(el) !== step.disabled) continue;
        if (step.expanded != null && (el.getAttribute('aria-expanded') === 'true' || (el.localName === 'details' && el.open)) !== step.expanded) continue;
        if (step.pressed != null && (el.getAttribute('aria-pressed') === 'true') !== step.pressed) continue;
        if (step.selected != null && selectedOf(el) !== step.selected) continue;
        if (step.level != null && levelOf(el, step.role) !== step.level) continue;
        out.push(el);
      }
    }
    return out;
  }
  function labelIn(scopes, step) {
    const match = matcher(step);
    const guard = () => new Set();
    const out = [];
    for (const scope of scopes) {
      for (const el of elementsUnder(scope)) {
        const names = [];
        if (el.labels && el.labels.length) for (const label of el.labels) names.push(norm(textOf(label, true, guard())));
        if (el.hasAttribute('aria-labelledby')) names.push(norm(byIds(el, 'aria-labelledby').map(target => target.textContent).join(' ')));
        if (el.hasAttribute('aria-label')) names.push(norm(el.getAttribute('aria-label')));
        if (names.some(name => name && match.test(name))) out.push(el);
      }
    }
    return out;
  }
  // ---------------------------------------------------------------- element handles
  // A handle pins one exact element of this document. It is never re-resolved by signature: when the
  // element is gone or replaced the handle is stale. Tokens carry a per-document random prefix, so a
  // token from another document/world is recognised as foreign. Released only by releaseHandle.
  const MAX_HANDLES = 256;
  const handlePrefix = (() => {
    const bytes = new Uint8Array(9);
    if (globalThis.crypto && typeof crypto.getRandomValues === 'function') crypto.getRandomValues(bytes);
    else for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
    return 'nh' + Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('') + '.';
  })();
  const handleEls = new Map();        // token -> element
  let handleSeq = 0;
  const staleHandle = why => fail('Element handle is stale: ' + why + '. Resolve the element again.', 'HandleStaleError');
  function holdNode(el) {
    if (!el || el.nodeType !== 1 || el.ownerDocument !== document || !el.isConnected) staleHandle('the element is not connected to this document');
    if (handleEls.size >= MAX_HANDLES) fail('Too many element handles are held (limit ' + MAX_HANDLES + '). Release some first.', 'HandleLimitError');
    const token = handlePrefix + (++handleSeq).toString(36);
    handleEls.set(token, el);
    return token;
  }
  function handleElement(token) {
    if (typeof token !== 'string' || !token.startsWith(handlePrefix)) staleHandle('it belongs to another page or world');
    const el = handleEls.get(token);
    if (!el) staleHandle('it was released');
    if (el.ownerDocument !== document || !el.isConnected) staleHandle('the element was removed from the page');
    return el;
  }
  function handleFor(chain) {
    const found = resolveChain(chain);
    if (found.length > 1) fail('handleFor: strict mode violation: the selector resolved to ' + found.length + ' elements.');
    return found.length ? holdNode(found[0]) : null;
  }
  function releaseHandle(token) {
    return typeof token === 'string' && handleEls.delete(token);
  }

  function resolveChain(chain) {
    if (!Array.isArray(chain) || !chain.length) fail('Locator selector must be a non-empty string. Take a fresh snapshot and verify the ref exists.');
    let scopes = null;      // null: the whole document
    for (const step of chain) {
      const inside = scopes || [document];
      let next;
      switch (step.k) {
        case 'ref': {
          const el = deref(step.ref, step.shown);
          next = !scopes || scopes.some(scope => scope !== el && composedContains(scope, el)) ? [el] : [];
          break;
        }
        case 'handle': {
          const el = handleElement(step.id);
          next = !scopes || scopes.some(scope => scope !== el && composedContains(scope, el)) ? [el] : [];
          break;
        }
        case 'css': {
          const seen = new Set();
          for (const scope of inside) for (const el of cssIn(scope, step.s)) seen.add(el);
          next = [...seen];
          break;
        }
        case 'text': next = [...new Set(textIn(inside, step))]; break;
        case 'role': next = [...new Set(roleIn(inside, step))]; break;
        case 'label': next = [...new Set(labelIn(inside, step))]; break;
        case 'nth': {
          const list = scopes || [];
          const index = step.n < 0 ? list.length + step.n : step.n;
          next = list[index] ? [list[index]] : [];
          break;
        }
        case 'hasText': {
          const match = matcher(step);
          next = (scopes || []).filter(el => match.test(norm(el.textContent)));
          break;
        }
        default: fail('Unknown selector step "' + step.k + '"');
      }
      scopes = next;
    }
    return scopes;
  }

  // ---------------------------------------------------------------- element state
  function checkedOf(el) {
    if (el.localName === 'input' && /^(checkbox|radio)$/.test(el.type)) return el.indeterminate ? 'mixed' : el.checked;
    const value = el.getAttribute('aria-checked');
    return value === 'mixed' ? 'mixed' : value === 'true';
  }
  const selectedOf = el => (el.localName === 'option' ? el.selected : el.getAttribute('aria-selected') === 'true');
  function levelOf(el, role) {
    const explicit = parseInt(el.getAttribute('aria-level'), 10);
    if (explicit > 0) return explicit;
    return role === 'heading' && /^h[1-6]$/.test(el.localName) ? Number(el.localName[1]) : undefined;
  }
  const isCheckable = (el, role) => (el.localName === 'input' && /^(checkbox|radio)$/.test(el.type)) ||
    /^(checkbox|radio|switch|menuitemcheckbox|menuitemradio)$/.test(role);
  function isEditable(el) {
    const tag = el.localName;
    if (tag === 'input' || tag === 'textarea' || tag === 'select') return !isDisabled(el) && !el.readOnly;
    return el.isContentEditable && !isDisabled(el);
  }

  // ---------------------------------------------------------------- snapshot
  const BREAK = { br: true };
  const SIZED_TAGS = new Set(['canvas', 'iframe', 'frame', 'video']);
  function makeContext(opts, prefix) {
    const owns = new Map(), owned = new Set();
    for (const owner of document.querySelectorAll('[aria-owns]')) {
      const targets = byIds(owner, 'aria-owns').filter(target => !owned.has(target) && !target.contains(owner));
      if (!targets.length) continue;
      owns.set(owner, targets);
      for (const target of targets) owned.add(target);
    }
    const styles = new Map();
    return {
      opts, prefix, owns, owned, visited: new Set(), reg: new Map(), seen: new Set(), duplicates: [], signatures: new Map(),
      refs: {}, frames: [], active: deepActiveElement(),
      style(el) { let cs = styles.get(el); if (!cs) { cs = getComputedStyle(el); styles.set(el, cs); } return cs; },
    };
  }
  function assignRef(el, role, name, ctx) {
    let mark = marks.get(el);
    if (!mark || mark.role !== role || mark.name !== name) {
      mark = { ref: 'e' + (++refSeq), role, name };
      marks.set(el, mark);
    }
    if (ctx.seen.has(mark.ref)) ctx.duplicates.push(mark.ref);
    ctx.seen.add(mark.ref);
    const signature = role + '\n' + name;
    const nth = ctx.signatures.get(signature) || 0;
    ctx.signatures.set(signature, nth + 1);
    ctx.reg.set(mark.ref, { el, role, name, nth });
    ctx.refs[ctx.prefix + mark.ref] = { role, name };
    return mark.ref;
  }
  function optionItems(select) {
    const items = [];
    for (const option of select.options) {
      let text = norm(option.label || option.text);
      if (text.length > OPTION_TEXT_MAX) text = text.slice(0, OPTION_TEXT_MAX);
      items.push({ option: { text, selected: option.selected, value: option.value, disabled: option.disabled } });
    }
    return items;
  }
  function mergeText(items) {
    const out = [];
    let buffer = '';
    const flush = () => { const text = norm(buffer); buffer = ''; if (text) out.push({ text }); };
    for (const item of items) {
      if (item.t !== undefined) buffer += item.t;
      else if (item.br) flush();
      else { flush(); out.push(item); }
    }
    flush();
    return out;
  }
  function visit(el, depth, hiddenUp, ctx) {
    const tag = el.localName;
    if (SKIP_TAGS.has(tag) || el === overlayHost || depth > DOM_DEPTH_GUARD) return [];
    if (ctx.visited.has(el)) return [];
    ctx.visited.add(el);
    const opts = ctx.opts;
    const cs = ctx.style(el);
    let hidden = hiddenUp, selfShown = true;
    if (!hidden) {
      if (el.getAttribute('aria-hidden') === 'true' || cs.display === 'none' || (tag === 'input' && el.type === 'hidden')) hidden = true;
      else if (cs.display !== 'contents' && typeof el.checkVisibility === 'function' && !el.checkVisibility()) hidden = true;
      else if (cs.visibility !== 'visible') { if (opts.showHidden) hidden = true; else selfShown = false; }
    }
    if (hidden && !opts.showHidden) return [];
    const hiddenRoot = hidden && !hiddenUp;
    const role = roleOf(el);
    const name = selfShown ? nameFor(el, role) : '';
    const parent = el.parentElement;
    const interactive = selfShown && (INTERACTIVE_ROLES.has(role) || isInteractiveElement(el, cs, parent ? ctx.style(parent) : null));
    const scrollable = selfShown && isScrollable(el, cs);
    const frame = tag === 'iframe' || tag === 'frame';
    const wantsRef = selfShown && (interactive || frame || tag === 'canvas' || scrollable || (NAMED_CONTENT_ROLES.has(role) && !!name));
    const ref = wantsRef ? assignRef(el, role, name, ctx) : '';

    let items = [];
    if (tag === 'select') items = optionItems(el);
    else if (frame) {
      if (!hidden) { const slot = ctx.frames.length; ctx.frames.push({ slot, ref }); items = [{ frame: slot }]; }
    } else if (tag === 'input' || tag === 'textarea') {
      const value = valueText(el);
      if (value) items = [{ t: value, value: true }];
    } else if (tag === 'svg' || tag === 'canvas' || tag === 'img' || tag === 'video' || tag === 'audio' || tag === 'math' || tag === 'object' || tag === 'embed') {
      items = [];
    } else {
      if (tag === 'br') items.push({ t: ' ' });
      if (selfShown) { const before = pseudoText(el, '::before'); if (before) items.push({ t: before }); }
      for (const child of composedChildren(el)) {
        if (child.nodeType === 3) { if (selfShown) items.push({ t: child.data }); }
        else if (child.nodeType === 1 && !ctx.owned.has(child)) for (const item of visit(child, depth + 1, hidden, ctx)) items.push(item);
      }
      if (selfShown) { const after = pseudoText(el, '::after'); if (after) items.push({ t: after }); }
      const ownedHere = ctx.owns.get(el);
      if (ownedHere) for (const target of ownedHere) for (const item of visit(target, depth + 1, hidden, ctx)) items.push(item);
    }

    if (opts.interactive) {
      const kids = items.filter(item => item.role || item.frame !== undefined || item.option || item.value);
      if (!(interactive || frame)) return kids.filter(item => item.role || item.frame !== undefined);
      const shownKids = mergeText(kids).filter(item => item.text !== name);
      if ((!name || el.isContentEditable) && interactive && !/^(input|textarea|select)$/.test(tag) && !shownKids.some(item => item.text !== undefined)) {
        // A clickable block without a name would be a bare "generic [ref]": say what it shows.
        const guard = new Set();
        let content = '';
        for (const child of composedChildren(el)) content += textOf(child, false, guard);
        const own = norm(content);
        if (own) shownKids.unshift({ text: own.length > OPTION_TEXT_MAX ? own.slice(0, OPTION_TEXT_MAX) + '\u2026' : own });
      }
      return [nodeOf(el, role, name, ref, cs, ctx, hidden, scrollable, shownKids)];
    }
    const block = !/^(inline|contents|inline-block|inline-flex|inline-grid|ruby|ruby-text)$/.test(cs.display);
    const focused = el === ctx.active;
    const stateful = focused || (isCheckable(el, role) && checkedOf(el) !== false) || selectedOf(el) === true;
    const keep = selfShown && (!!ref || !!name || stateful || hiddenRoot || !TRANSPARENT_ROLES.has(role));
    if (!keep) return block ? [BREAK, ...items, BREAK] : items;
    const children = mergeText(items).filter(item => !(item.text !== undefined && item.text === name));
    if (!ref && !name && !children.length && !stateful && !hiddenRoot) return block ? [BREAK] : [];
    const node = nodeOf(el, role, name, ref, cs, ctx, hidden, scrollable, children);
    return block ? [BREAK, node, BREAK] : [node];
  }
  function nodeOf(el, role, name, ref, cs, ctx, hidden, scrollable, children) {
    const tag = el.localName;
    const node = { role, name, ref, children, flags: [] };
    const level = levelOf(el, role);
    if (level) node.flags.push('[level=' + level + ']');
    if (hidden) node.flags.push('[hidden]');
    if (scrollable) node.flags.push('[scrollable]');
    if (isCheckable(el, role)) {
      const checked = checkedOf(el);
      if (checked === 'mixed') node.flags.push('[checked=mixed]'); else if (checked) node.flags.push('[checked]');
    }
    if (isDisabled(el)) node.flags.push('[disabled]');
    if (el === ctx.active) node.flags.push('[focused]');
    if (tag !== 'option' && el.getAttribute('aria-selected') === 'true') node.flags.push('[selected]');
    const placeholder = norm(el.getAttribute('placeholder') || el.getAttribute('aria-placeholder'));
    if (placeholder && placeholder !== name) node.flags.push('[placeholder=' + quote(placeholder) + ']');
    if (SIZED_TAGS.has(tag)) {
      const box = el.getBoundingClientRect();
      node.flags.push('[size=' + Math.round(box.width) + 'x' + Math.round(box.height) + ']');
    }
    return node;
  }
  function cutText(text, narrowed) {
    if (narrowed || text.length <= MAX_TEXT_NODE_CHARS) return text;
    return text.slice(0, TEXT_KEEP_CHARS) + '\u2026[+' + (text.length - TEXT_KEEP_CHARS) + ' chars]';
  }
  function render(items, level, ctx, lines) {
    const pad = '  '.repeat(level);
    for (const item of items) {
      if (item.text !== undefined) { lines.push(pad + '- text: ' + quote(cutText(item.text, ctx.narrowed))); continue; }
      if (item.option) {
        lines.push(pad + '- option ' + quote(item.option.text) + (item.option.selected ? ' (selected)' : '') + ' value=' + quote(item.option.value));
        continue;
      }
      if (item.frame !== undefined) { lines.push(pad + FRAME_MARK + item.frame); continue; }
      let line = pad + '- ' + item.role;
      if (item.name) line += ' ' + quote(item.name);
      if (item.ref) line += ' [ref=' + ctx.prefix + item.ref + ']';
      if (item.flags.length) line += ' ' + item.flags.join(' ');
      const kids = level + 1 > ctx.maxDepth ? [] : item.children;
      if (!kids.length) lines.push(line);
      else if (kids.length === 1 && kids[0].text !== undefined) lines.push(line + ': ' + quote(cutText(kids[0].text, ctx.narrowed)));
      else if (kids.length === 1 && kids[0].frame !== undefined) { lines.push(line); render(kids, level + 1, ctx, lines); }
      else { lines.push(line + ':'); render(kids, level + 1, ctx, lines); }
    }
  }
  function headerLines(opts) {
    const lines = [];
    if (opts && opts.interactive) lines.push('# note: interactive (clickable / focusable) elements only.');
    if (opts && opts.showHidden) lines.push('# note: hidden elements are shown.');
    lines.push('- title: ' + quote(norm(document.title)) + ' [url=' + shortUrl(location.href) + ']');
    return lines;
  }
  function capTree(text) {
    if (utf8Length(text) <= SNAPSHOT_TEXT_MAX_BYTES) return text;
    return cutUtf8(text, SNAPSHOT_TEXT_MAX_BYTES) + SNAPSHOT_TRUNCATED;
  }
  // opts: {interactive, showHidden, ref, shownRef, selector(chain), selectorText, maxDepth, prefix, header, cap}
  function snapshot(options) {
    const opts = options || {};
    const prefix = opts.prefix || '';
    let roots;
    if (opts.ref) {
      const shown = opts.shownRef || prefix + opts.ref;
      let root;
      try { root = deref(opts.ref, shown); } catch {
        fail("Element with ref '" + shown + "' not found. It may have been removed from the page. Take a snapshot without 'ref' to get fresh refs.");
      }
      roots = [root];
    } else if (opts.selector) {
      roots = resolveChain(opts.selector);
      if (!roots.length) fail('Selector "' + (opts.selectorText || '') + '" matched no elements on page.');
    }
    const ctx = makeContext(opts, prefix);
    ctx.narrowed = !!roots;
    ctx.maxDepth = Number.isFinite(opts.maxDepth) && opts.maxDepth >= 0 ? opts.maxDepth : DEFAULT_MAX_DEPTH;
    let items = [];
    if (roots) { for (const root of roots) for (const item of visit(root, 0, false, ctx)) items.push(item); }
    else {
      const start = document.body || document.documentElement;
      if (start) items = visit(start, 0, false, ctx);
    }
    if (ctx.duplicates.length) fail('Snapshot produced duplicate refs: ' + [...new Set(ctx.duplicates)].map(ref => prefix + ref).join(', '));
    registry = ctx.reg;                                    // refs of older snapshots stop resolving here
    const lines = opts.header === false ? [] : headerLines(opts);
    render(opts.interactive ? items.filter(item => !item.br && item.t === undefined) : mergeText(items), 0, ctx, lines);
    let tree = lines.join('\n');
    let truncated = false;
    if (opts.cap === false) {
      if (utf8Length(tree) > RAW_TREE_MAX_BYTES) { tree = cutUtf8(tree, RAW_TREE_MAX_BYTES); tree = tree.slice(0, tree.lastIndexOf('\n')); truncated = true; }
    } else {
      const capped = capTree(tree);
      truncated = capped !== tree;
      tree = capped;
    }
    return { tree, refs: ctx.refs, frames: ctx.frames, url: location.href, title: document.title, truncated };
  }

  // ---------------------------------------------------------------- reads
  const boxOf = el => { const box = el.getBoundingClientRect(); return { x: box.x, y: box.y, width: box.width, height: box.height }; };
  function readValue(el, what, argument) {
    switch (what) {
      case 'textContent': return el.textContent;
      case 'innerText': return typeof el.innerText === 'string' ? el.innerText : el.textContent;
      case 'innerHTML': return el.innerHTML;
      case 'inputValue': {
        const target = el.localName === 'label' && el.control ? el.control : el;
        if (!/^(input|textarea|select)$/.test(target.localName)) fail('Node is not an <input>, <textarea> or <select> element');
        return target.value;
      }
      case 'getAttribute': return el.getAttribute(String(argument));
      case 'isChecked': {
        if (!isCheckable(el, roleOf(el))) fail('Not a checkbox or radio button');
        return checkedOf(el) === true;
      }
      case 'isDisabled': return isDisabled(el);
      case 'isEnabled': return !isDisabled(el);
      case 'isEditable': return isEditable(el);
      case 'isVisible': return isVisible(el);
      case 'isHidden': return !isVisible(el);
      case 'boundingBox': return isVisible(el) ? boxOf(el) : null;
      default: fail('Unknown read "' + what + '"');
    }
  }
  // -> {n, v}: n is the number of matches; v is present only when exactly one element matched.
  function read(chain, what, argument) {
    const found = resolveChain(chain);
    if (found.length !== 1) return { n: found.length };
    return { n: 1, v: readValue(found[0], what, argument) };
  }
  const count = chain => resolveChain(chain).length;
  // One check for locator.waitFor: state is attached | detached | visible | hidden.
  function waitState(chain, state) {
    let found;
    try { found = resolveChain(chain); } catch (error) {
      if (error.name === 'RefStaleError' && (state === 'detached' || state === 'hidden')) return { ok: true, n: 0 };
      throw error;
    }
    const n = found.length;
    if (state === 'attached') return { ok: n > 0, n };
    if (state === 'detached') return { ok: n === 0, n };
    const visible = n > 0 && isVisible(found[0]);
    return { ok: state === 'visible' ? visible : !visible, n };
  }
  function checkedState(chain) {
    const found = resolveChain(chain);
    if (found.length !== 1) return { n: found.length };
    let el = found[0];
    if (el.localName === 'label' && el.control) el = el.control;
    if (!isCheckable(el, roleOf(el))) fail('Not a checkbox or radio button');
    return { n: 1, checked: checkedOf(el), radio: el.localName === 'input' ? el.type === 'radio' : roleOf(el) === 'radio' };
  }
  function pageState() {
    const now = performance.now();
    return {
      url: location.href, title: document.title, readyState: document.readyState, quietMs: Math.round(now - lastChange),
      navigating: leavingAt > 0 && now - leavingAt < LEAVING_WINDOW_MS,
      viewport: { width: innerWidth, height: innerHeight }, scroll: { x: scrollX, y: scrollY }, dpr: devicePixelRatio,
    };
  }
  function frameInfo() {
    return { name: window.name, url: location.href, children: cssIn(document, 'iframe,frame').length };
  }
  function content() {
    const type = document.doctype;
    let head = '';
    if (type) head = '<!DOCTYPE ' + type.name + (type.publicId ? ' PUBLIC "' + type.publicId + '"' : '') + (type.systemId ? ' "' + type.systemId + '"' : '') + '>';
    return head + (document.documentElement ? document.documentElement.outerHTML : '');
  }

  // ---------------------------------------------------------------- actionability
  const lastBoxes = new WeakMap();
  function scrollIntoViewNow(el) {
    if (typeof el.scrollIntoViewIfNeeded === 'function') el.scrollIntoViewIfNeeded(true);
    else el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
  }
  function hitAt(x, y) {
    let hit = document.elementFromPoint(x, y);
    while (hit && hit.shadowRoot) {
      const inner = hit.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === hit) break;
      hit = inner;
    }
    return hit === overlayHost ? null : hit;
  }
  function visibleBox(el) {
    let box = null;
    for (const rect of el.getClientRects()) if (rect.width > 0 && rect.height > 0) { box = rect; break; }
    if (!box) box = el.getBoundingClientRect();
    const left = Math.max(box.left, 0), top = Math.max(box.top, 0);
    const right = Math.min(box.right, innerWidth), bottom = Math.min(box.bottom, innerHeight);
    return { box, left, top, right, bottom, inView: right > left && bottom > top };
  }
  // Checkbox and radio inputs that pages hide behind a styled label, and list items that wrap one control.
  function retarget(el) {
    const tag = el.localName;
    if (tag === 'input' && /^(checkbox|radio)$/.test(el.type) && el.labels && el.labels.length) {
      const box = el.getBoundingClientRect();
      const cs = styleOf(el);
      const shown = isVisible(el) && Number(cs.opacity) > 0.05 && box.width >= 4 && box.height >= 4;
      let reachable = shown;
      if (shown) {
        const hit = hitAt(box.left + box.width / 2, box.top + box.height / 2);
        const inView = box.bottom > 0 && box.right > 0 && box.top < innerHeight && box.left < innerWidth;
        reachable = !inView || (!!hit && (hit === el || composedContains(el, hit)));
      }
      if (!reachable) for (const label of el.labels) if (isVisible(label)) return { el: label, how: 'label' };
    }
    if (roleOf(el) === 'listitem' && !isInteractiveElement(el, styleOf(el), null)) {
      const controls = [];
      for (const inner of elementsUnder(el)) {
        if (INTERACTIVE_ROLES.has(roleOf(inner)) || /^(a|button|input|select|textarea|summary)$/.test(inner.localName) && isInteractiveElement(inner, styleOf(inner), null)) {
          controls.push(inner);
          if (controls.length > 1) break;
        }
      }
      if (controls.length === 1 && isVisible(controls[0])) return { el: controls[0], how: 'control' };
    }
    return { el, how: '' };
  }
  // opts: {force, position:{x,y}, enabled(default true), scroll(default true)}
  // -> {state:'ok', x, y, box, retargeted} | {state:'missing'|'strict'|'hidden'|'disabled'|'moving'} | {state:'obscured', message}
  function actionable(chain, options) {
    const opts = options || {};
    const found = resolveChain(chain);
    if (!found.length) return { state: 'missing', n: 0 };
    if (found.length > 1) return { state: 'strict', n: found.length };
    const target = retarget(found[0]);
    const el = target.el;
    if (!opts.force) {
      if (!isVisible(el)) return { state: 'hidden' };
      if (opts.enabled !== false && isDisabled(el)) return { state: 'disabled' };
    }
    if (opts.scroll !== false) scrollIntoViewNow(el);
    const view = visibleBox(el);
    const box = { x: view.box.x, y: view.box.y, width: view.box.width, height: view.box.height };
    if (!opts.force) {
      const now = performance.now();
      const before = lastBoxes.get(el);
      lastBoxes.set(el, { box, at: now });
      if (!before || now - before.at > STABLE_SAMPLE_MAX_AGE_MS || before.box.x !== box.x || before.box.y !== box.y ||
          before.box.width !== box.width || before.box.height !== box.height) return { state: 'moving' };
    }
    let x, y;
    if (opts.position) { x = view.box.left + Number(opts.position.x); y = view.box.top + Number(opts.position.y); }
    else if (view.inView) { x = (view.left + view.right) / 2; y = (view.top + view.bottom) / 2; }
    else { x = view.box.left + view.box.width / 2; y = view.box.top + view.box.height / 2; }
    if (!opts.force) {
      if (styleOf(el).pointerEvents === 'none') return { state: 'obscured', message: 'Element is not receiving pointer events' };
      const hit = hitAt(x, y);
      if (!hit) return { state: 'obscured', message: 'Element is obscured at click point' };
      let reaches = hit === el || composedContains(el, hit);
      if (!reaches) {
        const label = hit.closest ? hit.closest('label') : null;
        reaches = !!label && label.control === found[0];
      }
      if (!reaches) return { state: 'obscured', message: 'Element is obscured by another element' };
    }
    return { state: 'ok', x, y, box, retargeted: target.how };
  }

  // ---------------------------------------------------------------- DOM-side actions
  function single(chain) {
    const found = resolveChain(chain);
    return found.length === 1 ? found[0] : null;
  }
  const several = chain => ({ n: resolveChain(chain).length });
  function focus(chain) {
    const el = single(chain);
    if (!el) return several(chain);
    el.focus({ preventScroll: false });
    return { n: 1 };
  }
  function blur(chain) {
    const el = single(chain);
    if (!el) return several(chain);
    if (typeof el.blur === 'function') el.blur();
    return { n: 1 };
  }
  function scrollIntoView(chain) {
    const el = single(chain);
    if (!el) return several(chain);
    scrollIntoViewNow(el);
    return { n: 1 };
  }
  // Clip rectangle for locator.screenshot (frame viewport coordinates).
  function rect(chain, margin) {
    const el = single(chain);
    if (!el) return several(chain);
    scrollIntoViewNow(el);
    const box = el.getBoundingClientRect();
    const pad = Number.isFinite(margin) ? margin : 0;
    const x = Math.max(0, box.left - pad), y = Math.max(0, box.top - pad);
    const right = Math.min(innerWidth, box.right + pad), bottom = Math.min(innerHeight, box.bottom + pad);
    return { n: 1, visible: isVisible(el), x, y, width: Math.max(0, right - x), height: Math.max(0, bottom - y) };
  }
  function selectOption(chain, values) {
    let el = single(chain);
    if (!el) return several(chain);
    if (el.localName === 'label' && el.control) el = el.control;
    if (el.localName !== 'select') fail('Element is not a <select> element');
    if (!isVisible(el)) return { n: 1, state: 'hidden' };
    if (isDisabled(el)) return { n: 1, state: 'disabled' };
    const wanted = (Array.isArray(values) ? values : [values]).filter(value => value != null);
    const options = [...el.options];
    const picked = [];
    for (const want of wanted) {
      const spec = typeof want === 'object' ? want : { valueOrLabel: String(want) };
      const option = options.find((candidate, index) => {
        if (spec.valueOrLabel !== undefined) return candidate.value === spec.valueOrLabel || norm(candidate.label || candidate.text) === norm(spec.valueOrLabel);
        if (spec.value !== undefined && candidate.value !== String(spec.value)) return false;
        if (spec.label !== undefined && norm(candidate.label || candidate.text) !== norm(spec.label)) return false;
        if (spec.index !== undefined && index !== Number(spec.index)) return false;
        return spec.value !== undefined || spec.label !== undefined || spec.index !== undefined;
      });
      if (!option) fail('No option matches ' + JSON.stringify(want) + ' in this <select>');
      if (option.disabled) fail('Option ' + JSON.stringify(want) + ' is disabled');
      picked.push(option);
      if (!el.multiple) break;
    }
    for (const option of options) option.selected = picked.includes(option);
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { n: 1, state: 'done', values: picked.map(option => option.value) };
  }
  function eventFor(type, init) {
    const options = Object.assign({ bubbles: true, cancelable: true, composed: true }, init || {});
    if (/^(click|dblclick|auxclick|contextmenu|mouse(down|up|move|over|out|enter|leave))$/.test(type)) return new MouseEvent(type, Object.assign({ view: window }, options));
    if (/^(pointer|gotpointercapture|lostpointercapture)/.test(type)) return new PointerEvent(type, options);
    if (/^key(down|up|press)$/.test(type)) return new KeyboardEvent(type, options);
    if (/^(focus|blur|focusin|focusout)$/.test(type)) return new FocusEvent(type, options);
    if (/^(input|beforeinput)$/.test(type)) return new InputEvent(type, options);
    if (type === 'wheel') return new WheelEvent(type, options);
    if (/^drag|^drop$/.test(type)) return new DragEvent(type, Object.assign({ dataTransfer: new DataTransfer() }, options));
    return new Event(type, options);
  }
  function dispatchEvent(chain, type, init) {
    const el = single(chain);
    if (!el) return several(chain);
    el.dispatchEvent(eventFor(String(type), init));
    return { n: 1 };
  }
  const SET_INPUT_TYPES = new Set(['color', 'date', 'time', 'datetime-local', 'month', 'range', 'week']);
  function setNativeValue(el, value) {
    const proto = el.localName === 'textarea' ? HTMLTextAreaElement.prototype : el.localName === 'select' ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value);
    el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  }
  // Gets the element ready for typed input: focus it and select what is there.
  // -> {n, state:'insert'} (the host now sends Input.insertText) | {state:'done'} (already set) | {state:'hidden'|'disabled'|'readonly'}
  function fillPrepare(chain, value) {
    let el = single(chain);
    if (!el) return several(chain);
    if (el.localName === 'label' && el.control) el = el.control;
    const tag = el.localName;
    const text = value == null ? '' : String(value);
    let kind;
    if (tag === 'input') {
      const type = (el.getAttribute('type') || 'text').toLowerCase();
      if (TEXT_INPUT_TYPES.has(type)) kind = 'text';
      else if (SET_INPUT_TYPES.has(type)) kind = 'set';
      else fail('Input of type "' + type + '" cannot be filled');
    } else if (tag === 'textarea') kind = 'text';
    else if (el.isContentEditable) kind = 'editable';
    else fail('Element is not an <input>, <textarea> or [contenteditable] element');
    if (!isVisible(el)) return { n: 1, state: 'hidden' };
    if (isDisabled(el)) return { n: 1, state: 'disabled' };
    if (kind !== 'editable' && el.readOnly) return { n: 1, state: 'readonly' };
    scrollIntoViewNow(el);
    if (kind === 'set') {
      el.focus();
      setNativeValue(el, text);
      if (el.value !== text && text) fail('Malformed value');
      return { n: 1, state: 'done' };
    }
    el.focus();
    if (kind === 'text') el.select();
    else {
      const selection = getSelection();
      selection.removeAllRanges();
      const range = document.createRange();
      range.selectNodeContents(el);
      selection.addRange(range);
    }
    if (text) return { n: 1, state: 'insert' };
    const current = kind === 'text' ? el.value : el.textContent;
    if (current) {
      document.execCommand('delete');
      if (kind === 'text' && el.value) setNativeValue(el, '');
      else if (kind === 'editable' && norm(el.textContent)) { el.textContent = ''; el.dispatchEvent(new InputEvent('input', { bubbles: true, composed: true, inputType: 'deleteContent' })); }
    }
    return { n: 1, state: 'done' };
  }

  // ---------------------------------------------------------------- evaluate (reached only through the host's evaluate operation)
  function plain(value) {
    if (value === undefined) return undefined;
    try { const text = JSON.stringify(value); return text === undefined ? undefined : JSON.parse(text); }
    catch (error) { fail('Evaluation failed: the result cannot be serialized (' + error.message + ')'); }
  }
  const asFunction = fn => (typeof fn === 'function' ? fn : (0, eval)('(' + String(fn) + ')'));
  async function evaluate(chain, fn, argument) {
    const found = resolveChain(chain);
    if (found.length !== 1) return { n: found.length };
    return { n: 1, v: plain(await asFunction(fn)(found[0], argument)) };
  }
  async function evaluateAll(chain, fn, argument) {
    const found = resolveChain(chain);
    return { n: found.length, v: plain(await asFunction(fn)(found, argument)) };
  }

  // ---------------------------------------------------------------- annotated screenshot labels
  const LABEL_COLORS = ['#d93025', '#1a73e8', '#188038', '#e37400', '#a142f4', '#c5221f', '#007b83', '#b06000'];
  function unannotate() {
    const had = !!overlayHost;
    if (overlayHost) { overlayHost.remove(); overlayHost = null; }
    return had;
  }
  function annotate(options) {
    unannotate();
    const prefix = (options && options.prefix) || '';
    const host = document.createElement('div');
    ownNodes.add(host);
    host.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:0;height:0;z-index:2147483647;pointer-events:none;';
    const shadow = host.attachShadow({ mode: 'closed' });
    let drawn = 0;
    for (const [ref, entry] of registry) {
      const el = entry.el;
      if (!el.isConnected || !isVisible(el)) continue;
      const box = el.getBoundingClientRect();
      if (box.bottom <= 0 || box.right <= 0 || box.top >= innerHeight || box.left >= innerWidth) continue;
      const color = LABEL_COLORS[drawn % LABEL_COLORS.length];
      const frame = document.createElement('div');
      frame.style.cssText = 'position:fixed;box-sizing:border-box;border:2px solid ' + color + ';left:' + box.left + 'px;top:' + box.top + 'px;width:' + box.width + 'px;height:' + box.height + 'px;';
      const label = document.createElement('div');
      label.textContent = prefix + ref;
      const above = box.top >= 14;
      label.style.cssText = 'position:fixed;font:bold 11px/13px monospace;color:#fff;background:' + color + ';padding:0 3px;white-space:nowrap;left:' +
        Math.max(0, box.left) + 'px;top:' + (above ? box.top - 13 : Math.max(0, box.top)) + 'px;';
      shadow.append(frame, label);
      drawn++;
    }
    overlayHost = host;
    (document.documentElement || document).appendChild(host);
    return drawn;
  }

  // ---------------------------------------------------------------- DOM quiet clock (page.waitForLoadState("stable"))
  let lastChange = performance.now();
  try {
    new MutationObserver(records => {
      for (const record of records) {
        if (record.type === 'attributes' && record.attributeName === 'style') continue;
        if (ownNodes.has(record.target)) continue;
        if (record.type === 'childList' && [...record.addedNodes, ...record.removedNodes].every(node => ownNodes.has(node))) continue;
        lastChange = performance.now();
        return;
      }
    }).observe(document, { subtree: true, childList: true, characterData: true, attributes: true });
    addEventListener('load', () => { lastChange = performance.now(); }, { once: true });
  } catch { /* a document that cannot be observed simply reads as quiet */ }
  // A navigation to another document has started here (the click that caused it has already returned).
  const LEAVING_WINDOW_MS = 3000;
  let leavingAt = 0;
  try {
    if (globalThis.navigation && typeof navigation.addEventListener === 'function') {
      navigation.addEventListener('navigate', event => {
        if (event.hashChange || event.downloadRequest != null || (event.destination && event.destination.sameDocument)) return;
        leavingAt = performance.now();
      });
    }
    addEventListener('beforeunload', () => { leavingAt = performance.now(); });
  } catch { /* without these the caller only sees the next document a little later */ }

  // ---------------------------------------------------------------- function table
  const TABLE = Object.freeze({
    pageState, frameInfo, snapshot, snapshotHeader: opts => headerLines(opts).join('\n'), content, count, read, waitState, checkedState,
    actionable, focus, blur, scrollIntoView, rect, selectOption, dispatchEvent, fillPrepare, annotate, unannotate,
    handleFor, releaseHandle,
  });
  const reply = value => JSON.stringify(value === undefined ? { ok: true } : { ok: true, v: value });
  const refuse = error => JSON.stringify({ ok: false, e: { name: (error && error.name) || 'Error', message: (error && error.message) || String(error) } });
  function call(name, args) {
    try {
      const fn = Object.prototype.hasOwnProperty.call(TABLE, name) ? TABLE[name] : null;
      if (!fn) fail('Unknown page helper function "' + name + '"');
      const value = fn(...(Array.isArray(args) ? args : []));
      return value && typeof value.then === 'function' ? value.then(reply, refuse) : reply(value);
    } catch (error) { return refuse(error); }
  }
  // evaluate/evaluateAll take a real function compiled by the host (Runtime.callFunctionOn), so page CSP does not apply.
  const guarded = fn => (...args) => fn(...args).then(reply, refuse);
  // elementFor: the host's own way to an element handle (returnByValue: false), e.g. the <iframe> behind a ref.
  function elementFor(chain, frameOnly) {
    const found = resolveChain(chain);
    if (frameOnly && found.length > 1) fail('frameLocator: strict mode violation: the selector resolved to ' + found.length + ' elements.');
    const element = found.length === 1 ? found[0] : null;
    if (frameOnly && element && !['iframe', 'frame'].includes(element.localName)) fail('frameLocator: the selected element is not a frame.');
    return element;
  }

  // Only the trusted host requests this object handle for DOM.setFileInputFiles.
  function fileInputFor(chain, count, url, origin) {
    if (location.href !== url || globalThis.origin !== origin) fail('The file input page changed.');
    const found = resolveChain(chain);
    if (found.length > 1) fail('setInputFiles: strict mode violation: the selector resolved to ' + found.length + ' elements.');
    if (!found.length) return null;
    let input = found[0];
    if (input.localName === 'label' && input.control) input = input.control;
    if (!(input instanceof HTMLInputElement) || input.type !== 'file' || !input.isConnected)
      fail('setInputFiles: the selected element is not an attached file input.');
    if (isDisabled(input)) fail('setInputFiles: the file input is disabled.');
    if (input.webkitdirectory) fail('setInputFiles: directory upload is unavailable.');
    if (count > 1 && !input.multiple) fail('setInputFiles: this input accepts only one file.');
    return input;
  }

  Object.defineProperty(globalThis, '__naruHelper', {
    value: Object.freeze({ v: VERSION, call, names: Object.freeze(Object.keys(TABLE)), evaluate: guarded(evaluate), evaluateAll: guarded(evaluateAll), elementFor, fileInputFor, holdElement: holdNode }),
    configurable: true, enumerable: false, writable: false,
  });
  return 'installed';
})();
