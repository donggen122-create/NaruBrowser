// Naru REPL prelude.
//
// The host evaluates this file once in the hidden REPL context (a classic
// script, not a module) before any model code. It gives model code the
// Playwright-shaped API (page, tabs, locators, snapshot, ...) and the output
// rules. Everything that touches a tab goes to the host as an operation:
//   request   __naru(JSON.stringify({i, op, a}))            (i = 0: no reply expected)
//   reply     globalThis.__naruReply('{"i":7,"ok":true,"v":\u2026}' | '{"i":7,"ok":false,"e":{"name","message"}}')
//   event     globalThis.__naruEvent('{"type":"\u2026", \u2026}')
//   run       globalThis.__naruBeginRun('{\u2026}') \u2026 model code \u2026 globalThis.__naruEndRun('{\u2026}')
// Model code shares this context and can change anything here, so nothing in
// this file is a security boundary: the host judges every operation itself.
// The operation table is cef-host/repl/OPS.md (machine-readable: ops.json).
(() => {
  'use strict';
  const G = globalThis;
  const recordingFactory = G.__naruRecordingFactory;
  delete G.__naruRecordingFactory;
  const VERSION = 1;
  if (G.__naruPrelude && G.__naruPrelude.v === VERSION) return 'present';

  // ---------------------------------------------------------------- limits and fixed text
  const DEFAULT_WAIT_TIMEOUT_MS = 30000;          // navigation and load states
  const DEFAULT_LOCATOR_WAIT_TIMEOUT_MS = 3000;   // locator.waitFor, waitForSelector, reads
  const ACTIONABLE_TIMEOUT_MS = 5000;             // attached + visible + stable + enabled
  const ACTIONABILITY_RETRY_DELAYS_MS = [0, 100, 200];
  const LOCATOR_POLL_MS = [0, 20, 50, 100, 100, 500];
  const URL_POLL_MS = 100;
  const STABLE_QUIET_MS = 500;
  const STABLE_SUBSTITUTE_TIMEOUT_MS = 5000;      // "networkidle"/"load" in waitForLoadState, and openTab
  const SETTLE_QUIET_MS = 250;                    // after a pointer or key action
  const SETTLE_TIMEOUT_MS = 3000;
  const PRINT_DEPTH = 6;
  const SNAPSHOT_TEXT_MAX_BYTES = 16384;
  const SNAPSHOT_TRUNCATED = ' ... [snapshot truncated at 16 KiB; narrow it with { interactive: true }, selector or ref]';
  const DEFAULT_MAX_DEPTH = 50;
  const OPEN_TAB_WARNING_THRESHOLD = 5;
  const URL_MAX_CHARS = 128;
  const OUTPUT_FLUSH_CHARS = 65536;
  const FRAME_NESTING_LIMIT = 8;
  const MODEL_SOURCE = 'repl.js';
  const EMPTY_SELECTOR = 'Locator selector must be a non-empty string. Take a fresh snapshot and verify the ref exists.';
  const REDECLARED_HINT = '[hint] This REPL keeps one persistent top-level scope. Use a fresh variable name across calls.';
  const DISPLAY_INVALID = 'invalid image input: display() expects raw base64, a data URL, or image bytes (jpeg, png, gif or webp).';
  const SLICE_WARNINGS = {
    slice: '[system][warning] DO NOT USE tree.slice() to cut a snapshot: the cut hides elements and breaks refs. console.log(snapshotObject) prints the diff; narrow with { interactive: true }, selector or ref instead.',
    substring: '[system][warning] DO NOT USE tree.substring() to cut a snapshot: the cut hides elements and breaks refs. console.log(snapshotObject) prints the diff; narrow with { interactive: true }, selector or ref instead.',
    split: '[system][warning] DO NOT USE tree.split() to cut a snapshot: the cut hides elements and breaks refs. console.log(snapshotObject) prints the diff; narrow with { interactive: true }, selector or ref instead.',
  };

  // ---------------------------------------------------------------- natives captured before model code runs
  let pausedMs = 0;
  // Window functions refuse to run detached from their window ("Illegal invocation"), so they stay bound to it.
  const own = fn => (typeof fn === 'function' ? fn.bind(G) : undefined);
  const N = {
    post: typeof G.__naru === 'function' ? G.__naru : null,
    stringify: JSON.stringify, parse: JSON.parse,
    setTimeout: own(G.setTimeout), clearTimeout: own(G.clearTimeout), setInterval: own(G.setInterval), clearInterval: own(G.clearInterval),
    raf: own(G.requestAnimationFrame), caf: own(G.cancelAnimationFrame), ric: own(G.requestIdleCallback), cic: own(G.cancelIdleCallback),
    queueMicrotask: own(G.queueMicrotask), atob: own(G.atob), btoa: own(G.btoa),
    wallNow: Date.now.bind(Date),
    now: () => Date.now() - pausedMs,      // time spent waiting for the user's approval does not count
  };
  const INSPECT = Symbol('naru.inspect');
  const fnToString = Function.prototype.toString;

  class ReplError extends Error {
    constructor(message, name) { super(message); if (name) this.name = name; }
  }
  const notYet = name => { throw new ReplError(name + ' is not available yet in Naru.'); };
  const isPermissionError = error => !!error && error.name === 'PermissionDeniedError';

  // ---------------------------------------------------------------- channel
  let running = false;
  let runNumber = 0;
  let sequence = 0;
  const pending = new Map();
  function post(message) {
    const send = N.post || G.__naru;
    if (typeof send !== 'function') throw new ReplError('The REPL host channel is not connected.');
    send(N.stringify(message));
  }
  function request(op, a) {
    if (!running) return Promise.reject(new ReplError('No REPL run is active.', 'AbortError'));
    flushOutput();
    const i = ++sequence;
    return new Promise((resolve, reject) => {
      pending.set(i, { resolve, reject, op });
      try { post({ i, op, a: a || {} }); } catch (error) { pending.delete(i); reject(error); }
    });
  }
  // The error is built after the await, inside an async function, so that its
  // stack reaches back to the model code line (repl.js:L:C).
  async function call(op, a) {
    try { return await request(op, a); } catch (error) { throw new ReplError(error.message, error.name); }
  }
  function notify(op, a) {
    try { post({ i: 0, op, a: a || {} }); } catch { /* nothing to tell without a channel */ }
  }
  function onReply(text) {
    let message;
    try { message = N.parse(text); } catch { return; }
    const waiter = pending.get(message.i);
    if (!waiter) return;                         // a reply for a run that already ended
    pending.delete(message.i);
    if (message.p > 0) pausedMs += Number(message.p);
    if (message.ok) waiter.resolve(message.v);
    else waiter.reject({ name: (message.e && message.e.name) || 'Error', message: (message.e && message.e.message) || 'Host operation failed: ' + waiter.op });
  }
  // helper(tab, frame, fn, args): one call of a page-helper function in a frame of a tab.
  async function helper(tab, frame, fn, args) {
    const envelope = await call('helper', { t: tab.targetId, f: frame || '', fn, args: args || [] });
    return unwrap(envelope);
  }
  function unwrap(envelope) {
    if (envelope && envelope.ok === false) throw new ReplError((envelope.e && envelope.e.message) || 'Page helper failed', envelope.e && envelope.e.name);
    return envelope ? envelope.v : undefined;
  }

  // ---------------------------------------------------------------- timers (cleared when the run ends)
  const timers = new Set();
  const frames = new Set();
  const idles = new Set();
  function setTimer(native, fn, ms, args, repeat) {
    const id = native(function () {
      if (!repeat) timers.delete(id);
      return typeof fn === 'function' ? fn.apply(this, args) : (0, G.eval)(String(fn));
    }, ms);
    timers.add(id);
    return id;
  }
  const replSetTimeout = (fn, ms, ...args) => setTimer(N.setTimeout, fn, ms, args, false);
  const replSetInterval = (fn, ms, ...args) => setTimer(N.setInterval, fn, ms, args, true);
  const replClearTimeout = id => { timers.delete(id); N.clearTimeout(id); };
  const replClearInterval = id => { timers.delete(id); N.clearInterval(id); };
  const pause = ms => new Promise(resolve => replSetTimeout(resolve, Math.max(0, ms)));
  function sleep(ms) {
    const wait = Number(ms);
    if (!Number.isFinite(wait) || wait < 0) throw new ReplError('sleep(ms) expects a non-negative number of milliseconds.', 'TypeError');
    return pause(wait).then(() => undefined);
  }
  function clearRunTimers() {
    const count = timers.size + frames.size + idles.size;
    for (const id of timers) { N.clearTimeout(id); N.clearInterval(id); }
    timers.clear();
    if (N.caf) for (const id of frames) N.caf(id);
    frames.clear();
    if (N.cic) for (const id of idles) N.cic(id);
    idles.clear();
    return count;
  }
  // poll(check, timeout): runs check at 0, 20, 50, 100, 100, 500, 500, \u2026 ms until it returns something other than undefined.
  async function poll(check, timeout, steps = LOCATOR_POLL_MS) {
    const deadline = N.now() + timeout;
    for (let i = 0; ; i++) {
      const delay = steps[Math.min(i, steps.length - 1)];
      if (delay) await pause(Math.min(delay, Math.max(0, deadline - N.now())));
      const value = await check();
      if (value !== undefined) return { done: true, value };
      if (N.now() >= deadline) return { done: false };
    }
  }

  // ---------------------------------------------------------------- output
  let outParts = [];
  let outChars = 0;
  let flushQueued = false;
  function flushOutput() {
    flushQueued = false;
    if (!outParts.length) return;
    const parts = outParts;
    outParts = [];
    outChars = 0;
    notify('out', { parts });
  }
  function emit(text) {
    if (!running) return;                        // nothing collects output between runs
    const piece = String(text);
    outParts.push(piece);
    outChars += piece.length;
    if (outChars >= OUTPUT_FLUSH_CHARS) flushOutput();
    else if (!flushQueued) { flushQueued = true; N.queueMicrotask(flushOutput); }
  }
  const snapshots = new WeakSet();               // objects returned by snapshot(): printing one prints its diff
  const quoteString = text => "'" + text.replace(/\\/g, '\\\\').replace(/'/g, "\\'").replace(/\n/g, '\\n').replace(/\r/g, '\\r').replace(/\t/g, '\\t') + "'";
  const IDENTIFIER = /^[A-Za-z_$][\w$]*$/;
  function constructorName(value) {
    let proto = Object.getPrototypeOf(value);
    if (proto === null) return null;
    for (let guard = 0; proto && guard < 8; guard++, proto = Object.getPrototypeOf(proto)) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, 'constructor');
      if (descriptor && typeof descriptor.value === 'function' && descriptor.value.name) return descriptor.value.name;
    }
    return '';
  }
  function functionLabel(fn) {
    let source = '';
    try { source = fnToString.call(fn); } catch { /* a proxy */ }
    const name = typeof fn.name === 'string' ? fn.name : '';
    if (/^class\b/.test(source)) return '[class ' + (name || '(anonymous)') + ']';
    return name ? '[Function: ' + name + ']' : '[Function (anonymous)]';
  }
  // A Node-like rendering of any value, objects expanded `maxDepth` levels deep.
  function inspect(value, maxDepth = PRINT_DEPTH) {
    const stack = [];
    let budget = 20000;
    const indent = text => text.split('\n').map(line => '  ' + line).join('\n');
    const keyLabel = key => (typeof key === 'symbol' ? '[' + key.toString() + ']' : IDENTIFIER.test(key) ? key : quoteString(key));
    const format = (item, level) => {
      if (--budget < 0) return '...';
      switch (typeof item) {
        case 'string': return quoteString(item.length > 10000 ? item.slice(0, 10000) + '... ' + (item.length - 10000) + ' more characters' : item);
        case 'number': return Object.is(item, -0) ? '-0' : String(item);
        case 'bigint': return String(item) + 'n';
        case 'boolean': case 'undefined': return String(item);
        case 'symbol': return item.toString();
        case 'function': return functionLabel(item);
        default:
      }
      if (item === null) return 'null';
      try { return formatObject(item, level); } catch { return '[Object]'; }
    };
    const formatObject = (item, level) => {
      const custom = item[INSPECT];
      if (typeof custom === 'function') return String(custom.call(item));
      if (stack.includes(item)) return '[Circular *1]';
      const tag = Object.prototype.toString.call(item).slice(8, -1);
      if (tag === 'Error' || item instanceof Error) {
        let text = typeof item.stack === 'string' && item.stack ? item.stack : (item.name || 'Error') + ': ' + item.message;
        if (item.cause !== undefined && level <= maxDepth) text += '\nCaused by: ' + format(item.cause, level + 1);
        return text;
      }
      if (tag === 'Date') return Number.isNaN(item.getTime()) ? 'Invalid Date' : item.toISOString();
      if (tag === 'RegExp') return String(item);
      if (tag === 'Promise') return 'Promise { <pending> }';
      if (tag === 'WeakMap' || tag === 'WeakSet' || tag === 'WeakRef') return tag + ' { <items unknown> }';
      if (tag === 'ArrayBuffer' || tag === 'SharedArrayBuffer') return tag + ' { byteLength: ' + item.byteLength + ' }';
      const name = constructorName(item);
      const isArray = Array.isArray(item);
      const isTyped = ArrayBuffer.isView(item) && tag !== 'DataView';
      if (level > maxDepth) return isArray ? '[Array]' : '[' + (name || 'Object') + ']';
      stack.push(item);
      const entries = [];
      let prefix = '', open = '{', close = '}';
      if (isArray || isTyped) {
        open = '['; close = ']';
        if (isTyped || (name && name !== 'Array')) prefix = (name || tag) + '(' + item.length + ') ';
        const shown = Math.min(item.length, 100);
        let holes = 0;
        const flushHoles = () => { if (holes) { entries.push('<' + holes + ' empty item' + (holes > 1 ? 's' : '') + '>'); holes = 0; } };
        for (let i = 0; i < shown; i++) {
          if (isArray && !Object.prototype.hasOwnProperty.call(item, i)) { holes++; continue; }
          flushHoles();
          entries.push(format(item[i], level + 1));
        }
        flushHoles();
        if (item.length > shown) entries.push('... ' + (item.length - shown) + ' more item' + (item.length - shown > 1 ? 's' : ''));
      } else if (tag === 'Map') {
        prefix = 'Map(' + item.size + ') ';
        for (const [key, entry] of item) entries.push(format(key, level + 1) + ' => ' + format(entry, level + 1));
      } else if (tag === 'Set') {
        prefix = 'Set(' + item.size + ') ';
        for (const entry of item) entries.push(format(entry, level + 1));
      } else if (name === null) prefix = '[Object: null prototype] ';
      else if (name && name !== 'Object') prefix = name + ' ';
      let keys = Reflect.ownKeys(item);
      if (isArray || isTyped) keys = keys.filter(key => typeof key === 'symbol' || !/^(0|[1-9]\d*)$/.test(key));
      let listed = 0;
      for (const key of keys) {
        const descriptor = Object.getOwnPropertyDescriptor(item, key);
        if (!descriptor || !descriptor.enumerable) continue;
        if (++listed > 200) { entries.push('... more properties'); break; }
        const shown = descriptor.get ? (descriptor.set ? '[Getter/Setter]' : '[Getter]') : descriptor.set ? '[Setter]' : format(descriptor.value, level + 1);
        entries.push(keyLabel(key) + ': ' + shown);
      }
      stack.pop();
      if (!entries.length) return prefix + open + close;
      const single = prefix + open + ' ' + entries.join(', ') + ' ' + close;
      if (single.length <= 72 && single.indexOf('\n') < 0) return single;
      return prefix + open + '\n' + entries.map(indent).join(',\n') + '\n' + close;
    };
    return format(value, 0);
  }
  // console.log rule: strings as they are, snapshot objects as their diff, anything else expanded to depth 6.
  function formatPrintValue(value) {
    if (typeof value === 'string') return value;
    if (value !== null && typeof value === 'object' && snapshots.has(value)) return String(value.diff);
    return inspect(value, PRINT_DEPTH);
  }
  function consoleLog(...values) {
    emit(values.map(formatPrintValue).join(' '));
  }

  // ---------------------------------------------------------------- addresses and labels
  const TRACKING_PARAM = /^(utm_[a-z0-9_]+|gclid|gclsrc|dclid|gbraid|wbraid|fbclid|msclkid|yclid|twclid|ttclid|igshid|li_fat_id|mc_cid|mc_eid|mkt_tok|_ga|_gl|_hsenc|_hsmi|vero_id|oly_anon_id|oly_enc_id|s_cid)$/i;
  function shortUrl(raw) {
    let text = String(raw || '');
    try {
      const url = new URL(text);
      let changed = false;
      for (const key of [...url.searchParams.keys()]) {
        if (TRACKING_PARAM.test(key)) { url.searchParams.delete(key); changed = true; }
      }
      if (changed) text = url.toString();
    } catch { /* keep as is */ }
    return text.length > URL_MAX_CHARS ? text.slice(0, URL_MAX_CHARS - 1) + '\u2026' : text;
  }
  function normalizeUrl(input, method) {
    const text = String(input == null ? '' : input).trim();
    if (!text) throw new ReplError(method + ': url must be a non-empty string.', 'TypeError');
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(text) && !/^[^/:]+:\d+(\/|$)/.test(text)) return text;   // has a scheme (host:port is not one)
    return 'https://' + text.replace(/^\/\//, '');
  }
  const tabLabel = tab => (tab._title || '(untitled)') + ' (' + shortUrl(tab._url) + ')';

  // ---------------------------------------------------------------- selectors
  const REF_SELECTOR_ALIAS_PATTERN = /^(?:\[ref=)?((?:f\d+)?)(e\d+)\]?$/;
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
  const regexStep = value => ({ source: value.source, flags: value.flags });
  function textStep(kind, value, options) {
    if (value instanceof RegExp) return { k: kind, re: regexStep(value) };
    if (typeof value !== 'string' || !value.trim()) throw new ReplError('A text to match must be a non-empty string or a RegExp.', 'TypeError');
    const step = { k: kind, text: value };
    if (options && options.exact) step.exact = true;
    return step;
  }
  function roleStep(role, options) {
    if (typeof role !== 'string' || !role.trim()) throw new ReplError('getByRole: role must be a non-empty string.', 'TypeError');
    const step = { k: 'role', role: role.trim().toLowerCase() };
    const o = options || {};
    if (o.name instanceof RegExp) step.re = regexStep(o.name);
    else if (o.name != null) { step.name = String(o.name); if (o.exact) step.exact = true; }
    for (const key of ['checked', 'disabled', 'expanded', 'pressed', 'selected', 'includeHidden']) if (o[key] != null) step[key] = !!o[key];
    if (o.level != null) step.level = Number(o.level);
    return step;
  }
  // "a >> b:nth(2)" -> selector steps. A leading "f1" on a ref names the frame the whole chain runs in.
  function parseSelector(selector) {
    if (typeof selector !== 'string' || !selector.trim()) throw new ReplError(EMPTY_SELECTOR);
    const chain = [];
    let frame = null;
    for (const raw of splitTop(selector, '>>')) {
      let part = raw.trim();
      if (!part) throw new ReplError(EMPTY_SELECTOR);
      const ref = REF_SELECTOR_ALIAS_PATTERN.exec(part);
      if (ref) {
        if (frame !== null && frame !== ref[1]) throw new ReplError('Snapshot refs already include frame identity; use page.locator(ref) with a ref of the same frame.');
        frame = ref[1];
        chain.push({ k: 'ref', ref: ref[2], shown: ref[1] + ref[2] });
        continue;
      }
      const engine = /^(css|text|role|nth)=([\s\S]*)$/.exec(part);
      if (engine && engine[1] === 'nth') {
        if (!/^-?\d+$/.test(engine[2].trim())) throw new ReplError('Invalid selector "' + part + '"');
        chain.push({ k: 'nth', n: Number(engine[2]) });
        continue;
      }
      if (engine && engine[1] === 'text') {
        const body = engine[2].trim();
        const regex = /^\/(.*)\/([a-z]*)$/s.exec(body);
        if (regex) chain.push({ k: 'text', re: { source: regex[1], flags: regex[2] } });
        else if (/^".*"$/s.test(body)) chain.push({ k: 'text', text: body.slice(1, -1), exact: true });
        else if (/^'.*'$/s.test(body)) chain.push({ k: 'text', text: body.slice(1, -1), exact: true });
        else if (body) chain.push({ k: 'text', text: body });
        else throw new ReplError(EMPTY_SELECTOR);
        continue;
      }
      if (engine && engine[1] === 'role') {
        const role = /^([a-zA-Z]+)\s*(?:\[\s*name\s*=\s*(["'])(.*)\2\s*(i?)\s*\])?$/s.exec(engine[2].trim());
        if (!role) throw new ReplError('Invalid selector "' + part + '"');
        const step = { k: 'role', role: role[1].toLowerCase() };
        if (role[3] !== undefined) { step.name = role[3]; if (!role[4]) step.exact = true; }
        chain.push(step);
        continue;
      }
      if (engine && engine[1] === 'css') part = engine[2].trim();
      let nth = null;
      const tail = /:nth\(\s*(last|-?\d+)\s*\)\s*$/.exec(part);
      if (tail) { nth = tail[1] === 'last' ? -1 : Number(tail[1]); part = part.slice(0, tail.index).trim(); }
      if (!part) throw new ReplError(EMPTY_SELECTOR);
      chain.push({ k: 'css', s: part });
      if (nth !== null) chain.push({ k: 'nth', n: nth });
    }
    return { frame, chain };
  }
  function describeStep(step) {
    const pattern = step.re ? '/' + step.re.source + '/' + step.re.flags : N.stringify(step.text);
    switch (step.k) {
      case 'ref': return step.shown;
      case 'css': return step.s;
      case 'text': return 'text=' + pattern;
      case 'label': return 'label=' + pattern;
      case 'role': return 'role=' + step.role + (step.re ? '[name=/' + step.re.source + '/' + step.re.flags + ']' : step.name != null ? '[name=' + N.stringify(step.name) + ']' : '');
      case 'nth': return 'nth=' + step.n;
      case 'hasText': return 'hasText=' + pattern;
      default: return String(step.k);
    }
  }

  // ---------------------------------------------------------------- keyboard layout (US)
  const KEYS = Object.create(null);
  const MODIFIER_BIT = { Alt: 1, Control: 2, Meta: 4, Shift: 8 };
  (() => {
    const add = (name, key, code, vk, extra) => { KEYS[name] = Object.assign({ key, code, vk }, extra || {}); };
    for (let i = 0; i < 26; i++) {
      const lower = String.fromCharCode(97 + i), upper = lower.toUpperCase();
      add(lower, lower, 'Key' + upper, 65 + i, { text: lower, shifted: upper });
      add(upper, upper, 'Key' + upper, 65 + i, { text: upper, shift: true });
      KEYS['Key' + upper] = KEYS[lower];
    }
    const digits = ')!@#$%^&*(';
    for (let i = 0; i < 10; i++) {
      add(String(i), String(i), 'Digit' + i, 48 + i, { text: String(i), shifted: digits[i] });
      add(digits[i], digits[i], 'Digit' + i, 48 + i, { text: digits[i], shift: true });
      KEYS['Digit' + i] = KEYS[String(i)];
      add('Numpad' + i, String(i), 'Numpad' + i, 96 + i, { text: String(i), location: 3 });
    }
    const marks = [['Backquote', 192, '`', '~'], ['Minus', 189, '-', '_'], ['Equal', 187, '=', '+'], ['BracketLeft', 219, '[', '{'],
      ['BracketRight', 221, ']', '}'], ['Backslash', 220, '\\', '|'], ['Semicolon', 186, ';', ':'], ['Quote', 222, "'", '"'],
      ['Comma', 188, ',', '<'], ['Period', 190, '.', '>'], ['Slash', 191, '/', '?']];
    for (const [code, vk, plain, shifted] of marks) {
      add(plain, plain, code, vk, { text: plain, shifted });
      add(shifted, shifted, code, vk, { text: shifted, shift: true });
      KEYS[code] = KEYS[plain];
    }
    add('Enter', 'Enter', 'Enter', 13, { text: '\r' });
    add('NumpadEnter', 'Enter', 'NumpadEnter', 13, { text: '\r', location: 3 });
    add('Tab', 'Tab', 'Tab', 9);
    add('Backspace', 'Backspace', 'Backspace', 8);
    add('Delete', 'Delete', 'Delete', 46);
    add('Escape', 'Escape', 'Escape', 27);
    add(' ', ' ', 'Space', 32, { text: ' ' });
    KEYS.Space = KEYS[' '];
    add('ArrowLeft', 'ArrowLeft', 'ArrowLeft', 37);
    add('ArrowUp', 'ArrowUp', 'ArrowUp', 38);
    add('ArrowRight', 'ArrowRight', 'ArrowRight', 39);
    add('ArrowDown', 'ArrowDown', 'ArrowDown', 40);
    add('Home', 'Home', 'Home', 36);
    add('End', 'End', 'End', 35);
    add('PageUp', 'PageUp', 'PageUp', 33);
    add('PageDown', 'PageDown', 'PageDown', 34);
    add('Insert', 'Insert', 'Insert', 45);
    add('CapsLock', 'CapsLock', 'CapsLock', 20);
    add('ContextMenu', 'ContextMenu', 'ContextMenu', 93);
    for (let i = 1; i <= 12; i++) add('F' + i, 'F' + i, 'F' + i, 111 + i);
    for (const [name, vk] of [['Shift', 16], ['Control', 17], ['Alt', 18], ['Meta', 91]]) {
      add(name, name, name + 'Left', vk, { location: 1, modifier: name });
      add(name + 'Left', name, name + 'Left', vk, { location: 1, modifier: name });
      add(name + 'Right', name, name + 'Right', name === 'Meta' ? 92 : vk, { location: 2, modifier: name });
    }
  })();
  function splitCombo(combo) {
    const out = [];
    let current = '';
    for (const ch of String(combo)) {
      if (ch === '+' && current) { out.push(current); current = ''; } else current += ch;
    }
    if (current) out.push(current);
    return out;
  }
  function keyDefinition(name, shift) {
    const wanted = name === 'ControlOrMeta' ? 'Control' : name;      // Naru runs on Windows
    let definition = KEYS[wanted];
    if (!definition) {
      if ([...wanted].length !== 1) throw new ReplError('Unknown key: "' + name + '"');
      return { key: wanted, code: '', vk: 0, text: wanted };
    }
    if (shift && definition.shifted && KEYS[definition.shifted]) definition = KEYS[definition.shifted];
    return definition;
  }
  // "Control+Shift+a" -> the Input.dispatchKeyEvent sequence (modifiers down, key down/up, modifiers up).
  function keySequence(combo, held = 0) {
    const names = splitCombo(combo);
    if (!names.length) throw new ReplError('Unknown key: "' + combo + '"');
    const main = names.pop();
    const sequence = [];
    let modifiers = held;
    const downs = [];
    for (const name of names) {
      const definition = keyDefinition(name, false);
      if (!definition.modifier) throw new ReplError('Unknown modifier: "' + name + '"');
      modifiers |= MODIFIER_BIT[definition.modifier];
      downs.push(definition);
      sequence.push(keyEvent('rawKeyDown', definition, modifiers, false));
    }
    const definition = keyDefinition(main, !!(modifiers & MODIFIER_BIT.Shift));
    const mainModifiers = definition.modifier ? modifiers | MODIFIER_BIT[definition.modifier] : modifiers;
    const typed = !!definition.text && !(modifiers & (MODIFIER_BIT.Control | MODIFIER_BIT.Alt | MODIFIER_BIT.Meta));
    sequence.push(keyEvent(typed ? 'keyDown' : 'rawKeyDown', definition, mainModifiers, typed));
    sequence.push(keyEvent('keyUp', definition, modifiers, false));
    for (const item of downs.reverse()) {
      modifiers &= ~MODIFIER_BIT[item.modifier];
      sequence.push(keyEvent('keyUp', item, modifiers | held, false));
    }
    return sequence;
  }
  function keyEvent(type, definition, modifiers, typed) {
    const event = { type, key: definition.key, code: definition.code, vk: definition.vk, modifiers };
    if (typed) event.text = definition.text;
    if (definition.location) event.location = definition.location;
    return event;
  }
  function modifierMask(list) {
    let mask = 0;
    for (const name of list || []) {
      const key = name === 'ControlOrMeta' ? 'Control' : name;
      if (!MODIFIER_BIT[key]) throw new ReplError('Unknown modifier: "' + name + '"');
      mask |= MODIFIER_BIT[key];
    }
    return mask;
  }

  // ---------------------------------------------------------------- functions as source text
  // page.evaluate(fn) cannot carry closures: the function travels as source and runs in the page.
  function functionSource(fn, method) {
    let source = fnToString.call(fn);
    if (/\{\s*\[native code\]\s*\}\s*$/.test(source)) throw new ReplError(method + ': native or bound functions cannot run in the page; pass an arrow function instead.', 'TypeError');
    const head = source.replace(/^\s*(?:async\s+)?/, '');
    const isFunction = /^(function\b|class\b|\(|[A-Za-z_$][\w$]*\s*=>)/.test(head);
    if (!isFunction) {
      // method shorthand such as `foo(a) { \u2026 }`, `async foo() { \u2026 }`, `*gen() { \u2026 }`
      const isAsync = /^\s*async\s+/.test(source);
      source = (isAsync ? 'async ' : '') + 'function ' + head.replace(/^(get|set)\s+(?=[\w$[])/, '');
    }
    return source;
  }
  const looksLikeFunction = text => /^\s*(?:async\s+)?(?:function\b|\([^)]*\)\s*=>|[A-Za-z_$][\w$]*\s*=>)/.test(text);
  function plainArgument(value, method) {
    if (value === undefined) return undefined;
    let text;
    try { text = N.stringify(value); } catch (error) { throw new ReplError(method + ': the argument must be JSON-serializable (' + error.message + ').', 'TypeError'); }
    if (text === undefined) throw new ReplError(method + ': the argument must be JSON-serializable. Functions and page objects cannot be passed.', 'TypeError');
    return N.parse(text);
  }
  function evaluatePayload(fn, argument, method) {
    const payload = {};
    if (typeof fn === 'function') payload.fn = functionSource(fn, method);
    else if (typeof fn === 'string') { if (looksLikeFunction(fn)) payload.fn = fn; else payload.expr = fn; }
    else throw new ReplError(method + ': expected a function or a string of JavaScript.', 'TypeError');
    const plain = plainArgument(argument, method);
    if (plain !== undefined) payload.arg = plain;
    return payload;
  }

  // ---------------------------------------------------------------- images
  const base64Cache = new WeakMap();
  function toBase64(bytes) {
    const cached = base64Cache.get(bytes);
    if (cached) return cached;
    let binary = '';
    for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return N.btoa(binary);
  }
  function fromBase64(text, ByteType = ImageBytes) {
    const binary = N.atob(text);
    const bytes = new ByteType(binary.length);
    for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
    return bytes;
  }
  function imageFormat(bytes) {
    if (bytes.length >= 4 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4E && bytes[3] === 0x47) return 'png';
    if (bytes.length >= 3 && bytes[0] === 0xFF && bytes[1] === 0xD8 && bytes[2] === 0xFF) return 'jpeg';
    if (bytes.length >= 4 && bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x38) return 'gif';
    if (bytes.length >= 12 && bytes[0] === 0x52 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x46 &&
        bytes[8] === 0x57 && bytes[9] === 0x45 && bytes[10] === 0x42 && bytes[11] === 0x50) return 'webp';
    return '';
  }
  // What page.screenshot returns: bytes that also know their base64 form.
  class ImageBytes extends Uint8Array {
    static get [Symbol.species]() { return Uint8Array; }
    toString(encoding) {
      if (encoding === 'base64') return toBase64(this);
      if (encoding === 'hex') return Array.from(this, byte => byte.toString(16).padStart(2, '0')).join('');
      return super.toString();
    }
    [INSPECT]() { return '<image ' + (imageFormat(this) || 'bytes') + ', ' + this.length + ' bytes>'; }
  }
  function imageFromHost(result) {
    const bytes = fromBase64(result.data);
    base64Cache.set(bytes, result.data);
    return bytes;
  }
  function displayInput(input) {
    let base64 = '';
    let bytes = null;
    if (typeof input === 'string') {
      const text = input.trim();
      const dataUrl = /^data:image\/[a-zA-Z0-9.+-]+;base64,([\s\S]*)$/.exec(text);
      base64 = (dataUrl ? dataUrl[1] : text).replace(/\s+/g, '').replace(/-/g, '+').replace(/_/g, '/');
      if (!base64 || !/^[A-Za-z0-9+/]+={0,2}$/.test(base64)) throw new ReplError(DISPLAY_INVALID);
      let head;
      try { head = N.atob(base64.slice(0, 24).replace(/=+$/, '').padEnd(24, 'A').slice(0, 24)); } catch { throw new ReplError(DISPLAY_INVALID); }
      bytes = Uint8Array.from(head, ch => ch.charCodeAt(0));
    } else if (input instanceof Uint8Array) { bytes = input; base64 = toBase64(input); }
    else if (input instanceof ArrayBuffer) { bytes = new Uint8Array(input); base64 = toBase64(bytes); }
    else if (ArrayBuffer.isView(input)) { bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength); base64 = toBase64(bytes); }
    else throw new ReplError(DISPLAY_INVALID);
    const format = imageFormat(bytes);
    if (!format) throw new ReplError(DISPLAY_INVALID);
    return { data: base64, format };
  }
  // display(image): validated here (so a wrong input fails at the call), saved and attached by the host.
  function display(input) {
    const payload = displayInput(input);
    return call('display', payload).then(() => undefined);
  }

  // ---------------------------------------------------------------- snapshot
  const utf8 = new TextEncoder();
  function capTree(text) {
    let body = text.endsWith(SNAPSHOT_TRUNCATED) ? text.slice(0, -SNAPSHOT_TRUNCATED.length) : text;
    const bytes = utf8.encode(body);
    if (bytes.length <= SNAPSHOT_TEXT_MAX_BYTES && body === text) return text;
    let end = Math.min(bytes.length, SNAPSHOT_TEXT_MAX_BYTES);
    while (end > 0 && end < bytes.length && (bytes[end] & 0xC0) === 0x80) end--;
    body = new TextDecoder().decode(bytes.subarray(0, end));
    return body + SNAPSHOT_TRUNCATED;
  }
  const indentOf = line => line.length - line.trimStart().length;
  // Line diff of two snapshot trees. "+ " added, "- " removed, "  " unchanged parent lines for orientation.
  function diffTrees(before, after) {
    if (before === after) return '[no changes since the previous snapshot]';
    const a = before.split('\n'), b = after.split('\n');
    let head = 0;
    while (head < a.length && head < b.length && a[head] === b[head]) head++;
    let tail = 0;
    while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
    const x = a.slice(head, a.length - tail), y = b.slice(head, b.length - tail);
    if (x.length * y.length > 4000000) return after;
    const width = y.length + 1;
    const table = new Uint16Array((x.length + 1) * width);
    for (let i = x.length - 1; i >= 0; i--) {
      for (let j = y.length - 1; j >= 0; j--) {
        table[i * width + j] = x[i] === y[j] ? table[(i + 1) * width + j + 1] + 1 : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
      }
    }
    const ops = [];
    for (let k = 0; k < head; k++) ops.push([' ', a[k]]);
    let i = 0, j = 0;
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) { ops.push([' ', x[i]]); i++; j++; }
      else if (i < x.length && (j >= y.length || table[(i + 1) * width + j] >= table[i * width + j + 1])) { ops.push(['-', x[i]]); i++; }
      else { ops.push(['+', y[j]]); j++; }
    }
    for (let k = a.length - tail; k < a.length; k++) ops.push([' ', a[k]]);
    // n removed lines followed by n added lines are n replaced lines: show each old line next to its new one.
    for (let k = 0; k < ops.length; k++) {
      if (ops[k][0] !== '-') continue;
      let minus = k;
      while (minus < ops.length && ops[minus][0] === '-') minus++;
      let plus = minus;
      while (plus < ops.length && ops[plus][0] === '+') plus++;
      const count = minus - k;
      if (count > 1 && plus - minus === count) {
        const removedLines = ops.slice(k, minus), addedLines = ops.slice(minus, plus);
        for (let n = 0; n < count; n++) { ops[k + 2 * n] = removedLines[n]; ops[k + 2 * n + 1] = addedLines[n]; }
      }
      k = plus - 1;
    }
    const shown = new Set();
    let added = 0, removed = 0;
    for (let k = 0; k < ops.length; k++) {
      if (ops[k][0] === ' ') continue;
      if (ops[k][0] === '+') added++; else removed++;
      shown.add(k);
      let level = indentOf(ops[k][1]);
      for (let p = k - 1; p >= 0 && level > 0; p--) {      // the unchanged lines this one hangs under
        if (ops[p][0] !== ' ') continue;
        const depth = indentOf(ops[p][1]);
        if (depth < level) { shown.add(p); level = depth; }
      }
    }
    const lines = ['# snapshot diff: ' + added + ' line(s) added (+), ' + removed + ' removed (-); unmarked lines are unchanged parents. Read .tree for the full snapshot.'];
    for (const k of [...shown].sort((p, q) => p - q)) lines.push((ops[k][0] === ' ' ? '  ' : ops[k][0] + ' ') + ops[k][1]);
    return lines.join('\n');
  }
  function snapshotOptions(options) {
    const o = options || {};
    if (typeof o !== 'object') throw new ReplError('snapshot(page, options): options must be an object.', 'TypeError');
    const out = { interactive: !!o.interactive, showHidden: !!o.showHidden, maxDepth: DEFAULT_MAX_DEPTH, ref: '', selector: '' };
    if (o.maxDepth != null) {
      if (!Number.isInteger(o.maxDepth) || o.maxDepth < 0) throw new ReplError('snapshot: maxDepth must be a non-negative integer.', 'TypeError');
      out.maxDepth = o.maxDepth;
    }
    if (o.ref != null) out.ref = String(o.ref).trim();
    if (o.selector != null) out.selector = String(o.selector);
    if (out.ref && out.selector) throw new ReplError('snapshot: pass either ref or selector, not both.', 'TypeError');
    return out;
  }
  async function expandFrames(tab, frameKey, result, base, refs, level) {
    const lines = String(result.tree).split('\n');
    if (!result.frames || !result.frames.length) return lines;
    const out = [];
    for (const line of lines) {
      const mark = /^( *)\u0001F(\d+)$/.exec(line);
      if (!mark) { out.push(line); continue; }
      const slot = result.frames[Number(mark[2])];
      let childLines = null;
      if (slot && slot.ref && level < FRAME_NESTING_LIMIT) {
        try {
          const child = await call('frame.child', { t: tab.targetId, f: frameKey, ref: slot.ref });
          if (child && child.f) {
            const inner = await helper(tab, child.f, 'snapshot', [Object.assign({}, base, { prefix: child.f, header: false, cap: false })]);
            Object.assign(refs, inner.refs);
            childLines = await expandFrames(tab, child.f, inner, base, refs, level + 1);
          }
        } catch (error) {
          if (isPermissionError(error) || error.name === 'AbortError') throw error;
          childLines = null;                     // a frame that went away or cannot be read is left out
        }
      }
      if (childLines && childLines.length && out.length) {
        out[out.length - 1] += ':';
        for (const childLine of childLines) out.push(mark[1] + childLine);
      }
    }
    return out;
  }
  async function takeSnapshot(tab, options, remember) {
    const o = snapshotOptions(options);
    const base = { interactive: o.interactive, showHidden: o.showHidden, maxDepth: o.maxDepth };
    const top = Object.assign({}, base, { cap: false, header: true, prefix: '' });
    let frame = '';
    if (o.ref) {
      const ref = REF_SELECTOR_ALIAS_PATTERN.exec(o.ref);
      if (!ref) throw new ReplError("Element with ref '" + o.ref + "' not found. It may have been removed from the page. Take a snapshot without 'ref' to get fresh refs.");
      frame = ref[1];
      top.ref = ref[2];
      top.shownRef = ref[1] + ref[2];
    } else if (o.selector) {
      const parsed = parseSelector(o.selector);
      frame = parsed.frame || '';
      top.selector = parsed.chain;
      top.selectorText = o.selector;
    }
    top.prefix = frame;
    top.header = frame === '';
    const result = await helper(tab, frame, 'snapshot', [top]);
    const refs = Object.assign({}, result.refs);
    let lines = await expandFrames(tab, frame, result, base, refs, 0);
    let url = result.url, title = result.title;
    if (frame !== '') {
      const head = await helper(tab, '', 'snapshotHeader', [{ interactive: o.interactive, showHidden: o.showHidden }]);
      const state = await helper(tab, '', 'pageState', []);
      url = state.url; title = state.title;
      lines = String(head).split('\n').concat(lines);
    }
    tab._update({ url, title });
    const tree = capTree(lines.join('\n'));
    let diff = tree;
    if (remember !== false) {
      const key = N.stringify([o.interactive, o.showHidden, o.selector, o.ref, o.maxDepth]);
      const previous = await call('snap.swap', { t: tab.targetId, key, url, tree });
      if (previous && previous.key === key && previous.url === url && typeof previous.tree === 'string') {
        const changes = diffTrees(previous.tree, tree);
        if (changes.length < tree.length) diff = changes;
      }
    }
    const snapshotObject = { tree, diff, refs };
    snapshots.add(snapshotObject);
    return snapshotObject;
  }
  function snapshot(target, options) {
    const tab = pageOf(target, 'snapshot(page, options)');
    return takeSnapshot(tab, options, true);
  }
  async function annotatedScreenshot(target) {
    const tab = pageOf(target, 'annotatedScreenshot(page)');
    const shot = await takeSnapshot(tab, { interactive: true }, false);
    const framesUsed = new Set(['']);
    for (const ref of Object.keys(shot.refs)) { const mark = /^(f\d+)e\d+$/.exec(ref); if (mark) framesUsed.add(mark[1]); }
    const drawn = [];
    try {
      for (const frame of framesUsed) {
        try { await helper(tab, frame, 'annotate', [{ prefix: frame }]); drawn.push(frame); } catch (error) { if (isPermissionError(error)) throw error; }
      }
      const result = await call('page.screenshot', { t: tab.targetId, type: 'png', fullPage: false });
      return { base64Image: result.data };
    } finally {
      for (const frame of drawn) { try { await helper(tab, frame, 'unannotate', []); } catch { /* the frame is gone */ } }
    }
  }

  // ---------------------------------------------------------------- load states
  const LOAD_STATES = new Set(['interactive', 'stable', 'commit', 'networkidle', 'load', 'domcontentloaded']);
  function stateReached(state, info) {
    if (!info || info.navigating) return false;
    switch (state) {
      case 'commit': return true;
      case 'interactive': case 'domcontentloaded': return info.readyState !== 'loading';
      case 'load': return info.readyState === 'complete';
      case 'stable': return info.readyState !== 'loading' && info.quietMs >= STABLE_QUIET_MS;
      case 'networkidle': return info.readyState === 'complete' && info.quietMs >= STABLE_QUIET_MS;
      default: return false;
    }
  }
  async function readState(tab) {
    try {
      const info = await helper(tab, '', 'pageState', []);
      tab._update(info);
      return info;
    } catch (error) {
      if (isPermissionError(error) || error.name === 'AbortError' || error.name === 'TabClosedError') throw error;
      return null;                               // the document is changing; ask again
    }
  }
  async function waitForState(tab, state, timeout, quiet) {
    const deadline = N.now() + timeout;
    for (;;) {
      const info = await readState(tab);
      if (quiet !== undefined ? !!info && !info.navigating && info.readyState !== 'loading' && info.quietMs >= quiet : stateReached(state, info)) return true;
      if (N.now() >= deadline) return false;
      await pause(Math.min(URL_POLL_MS, Math.max(1, deadline - N.now())));
    }
  }
  // After a click or key press: wait (briefly, and without failing) until the page is interactive and its DOM is quiet.
  // The quiet time counts from the action: what the page does in answer to it (a fetch, a timer) has not
  // touched the DOM yet when the action returns, so the page is first given the quiet window to react.
  async function settle(tab) {
    try {
      await pause(SETTLE_QUIET_MS);
      await waitForState(tab, 'stable', SETTLE_TIMEOUT_MS - SETTLE_QUIET_MS, SETTLE_QUIET_MS);
    } catch (error) { if (isPermissionError(error)) throw error; }
  }

  // ---------------------------------------------------------------- locator
  class Locator {
    #tab; #frame; #chain;
    constructor(tab, frame, chain) { this.#tab = tab; this.#frame = frame || ''; this.#chain = chain; }
    toString() { return 'Locator@' + this.#chain.map(describeStep).join(' >> '); }
    [INSPECT]() { return this.toString(); }
    #with(steps) { return new Locator(this.#tab, this.#frame, this.#chain.concat(steps)); }
    #frameKey() { return typeof this.#frame === 'function' ? this.#frame() : this.#frame; }
    async #op(fn, ...args) {
      const frame = await this.#frameKey();
      if (frame === null) {
        if (fn === 'count') return 0;
        return { n: 0, state: 'missing', ok: fn === 'waitState' && ['hidden', 'detached'].includes(args[0]) };
      }
      const result = await helper(this.#tab, frame, fn, [this.#chain, ...args]);
      // Follow-up input must use the frame in which this point or editable element was found.
      if (result && typeof result === 'object') result.frameKey = frame;
      return result;
    }
    #strict(method, n) {
      return new ReplError(method + ': strict mode violation: ' + this + ' resolved to ' + n + ' elements. Use .first(), .nth(n) or a ref from a fresh snapshot.');
    }
    #timedOut(method, timeout, state) {
      return new ReplError(method + ': timed out after ' + timeout + 'ms waiting for ' + this + ' to be ' + state, 'TimeoutError');
    }
    // Calls a helper function that answers {n, \u2026}; waits until exactly one element matches.
    async #one(method, fn, args, timeout = DEFAULT_LOCATOR_WAIT_TIMEOUT_MS) {
      const outcome = await poll(async () => {
        const result = await this.#op(fn, ...args);
        if (result.n === 1) return result;
        if (result.n > 1) throw this.#strict(method, result.n);
        return undefined;
      }, timeout);
      if (!outcome.done) throw this.#timedOut(method, timeout, 'attached');
      return outcome.value;
    }
    // --- composition
    first() { return this.#with([{ k: 'nth', n: 0 }]); }
    last() { return this.#with([{ k: 'nth', n: -1 }]); }
    nth(index) {
      if (!Number.isInteger(index)) throw new ReplError('locator.nth: index must be an integer.', 'TypeError');
      return this.#with([{ k: 'nth', n: index }]);
    }
    locator(selector, options) {
      const parsed = parseSelector(selector);
      if (parsed.frame !== null && parsed.frame !== this.#frame) throw new ReplError('Snapshot refs already include frame identity; use page.locator(ref) instead.');
      const steps = parsed.chain.slice();
      if (options && options.hasText != null) steps.push(textStep('hasText', options.hasText));
      return this.#with(steps);
    }
    filter(options) {
      if (!options || options.hasText == null) throw new ReplError('locator.filter: only { hasText } is supported.', 'TypeError');
      return this.#with([textStep('hasText', options.hasText)]);
    }
    getByRole(role, options) { return this.#with([roleStep(role, options)]); }
    getByText(text, options) { return this.#with([textStep('text', text, options)]); }
    getByLabel(text, options) { return this.#with([textStep('label', text, options)]); }
    // --- waiting
    async waitFor(options) {
      const state = (options && options.state) || 'visible';
      if (!/^(attached|detached|visible|hidden)$/.test(state)) throw new ReplError('locator.waitFor: state must be attached, detached, visible or hidden.', 'TypeError');
      const timeout = options && options.timeout != null ? Number(options.timeout) : DEFAULT_LOCATOR_WAIT_TIMEOUT_MS;
      const outcome = await poll(async () => ((await this.#op('waitState', state)).ok ? true : undefined), timeout);
      if (!outcome.done) throw this.#timedOut('locator.waitFor', timeout, state);
    }
    // --- reads (no permission check)
    async #read(what, argument) { return (await this.#one('locator.' + what, 'read', [what, argument])).v; }
    textContent() { return this.#read('textContent'); }
    innerText() { return this.#read('innerText'); }
    innerHTML() { return this.#read('innerHTML'); }
    inputValue() { return this.#read('inputValue'); }
    getAttribute(name) { return this.#read('getAttribute', String(name)); }
    isChecked() { return this.#read('isChecked'); }
    isDisabled() { return this.#read('isDisabled'); }
    isEditable() { return this.#read('isEditable'); }
    isEnabled() { return this.#read('isEnabled'); }
    async #seen(what) {
      const result = await this.#op('read', what);
      if (result.n > 1) throw this.#strict('locator.' + what, result.n);
      return result.n === 1 ? result.v : what === 'isHidden';
    }
    isVisible() { return this.#seen('isVisible'); }
    isHidden() { return this.#seen('isHidden'); }
    async boundingBox() {
      const { v: box, frameKey } = await this.#one('locator.boundingBox', 'read', ['boundingBox']);
      if (!box || !frameKey) return box;
      const offset = await call('frame.offset', { t: this.#tab.targetId, f: frameKey });
      return { x: box.x + offset.x, y: box.y + offset.y, width: box.width, height: box.height };
    }
    count() { return this.#op('count'); }
    async all() {
      const total = await this.count();
      return Array.from({ length: total }, (_, index) => this.nth(index));
    }
    async evaluate(fn, argument) {
      const payload = Object.assign(evaluatePayload(fn, argument, 'locator.evaluate'), { t: this.#tab.targetId, chain: this.#chain });
      if (payload.expr !== undefined) throw new ReplError('locator.evaluate: expected a function of the element.', 'TypeError');
      const outcome = await poll(async () => {
        const frame = await this.#frameKey();
        if (frame === null) return undefined;
        const result = unwrap(await call('page.evaluate', { ...payload, f: frame }));
        if (result.n === 1) return result;
        if (result.n > 1) throw this.#strict('locator.evaluate', result.n);
        return undefined;
      }, DEFAULT_LOCATOR_WAIT_TIMEOUT_MS);
      if (!outcome.done) throw this.#timedOut('locator.evaluate', DEFAULT_LOCATOR_WAIT_TIMEOUT_MS, 'attached');
      return outcome.value.v;
    }
    async evaluateAll(fn, argument) {
      const payload = Object.assign(evaluatePayload(fn, argument, 'locator.evaluateAll'), { t: this.#tab.targetId, chain: this.#chain, all: true });
      if (payload.expr !== undefined) throw new ReplError('locator.evaluateAll: expected a function of the elements.', 'TypeError');
      const frame = await poll(async () => (await this.#frameKey()) ?? undefined, DEFAULT_LOCATOR_WAIT_TIMEOUT_MS);
      if (!frame.done) throw this.#timedOut('locator.evaluateAll', DEFAULT_LOCATOR_WAIT_TIMEOUT_MS, 'attached');
      return unwrap(await call('page.evaluate', { ...payload, f: frame.value })).v;
    }
    async screenshot(options) {
      const o = options || {};
      const box = await this.#one('locator.screenshot', 'rect', [o.margin == null ? 8 : Number(o.margin)]);
      if (!box.width || !box.height) throw new ReplError('locator.screenshot: ' + this + ' has no visible box.');
      const offset = box.frameKey ? await call('frame.offset', { t: this.#tab.targetId, f: box.frameKey }) : { x: 0, y: 0 };
      return this.#tab.screenshot({ path: o.path, type: o.type || 'webp', quality: o.quality, timeout: o.timeout,
        clip: { x: box.x + offset.x, y: box.y + offset.y, width: box.width, height: box.height } });
    }
    // --- actions (the host checks `modify` for each operation)
    // ensurePointerActionable: attached + visible + stable + enabled within 5 s, then the element under the click point.
    async #pointer(method, options) {
      const o = options || {};
      const timeout = o.timeout != null ? Number(o.timeout) : ACTIONABLE_TIMEOUT_MS;
      let blocked = null;
      for (const delay of ACTIONABILITY_RETRY_DELAYS_MS) {
        if (delay) await pause(delay);
        let lastState = '';
        const outcome = await poll(async () => {
          const state = await this.#op('actionable', { force: !!o.force, position: o.position, enabled: o.enabled });
          lastState = state.state;
          if (state.state === 'ok' || state.state === 'obscured') return state;
          if (state.state === 'strict') throw this.#strict(method, state.n);
          return undefined;                      // missing, hidden, disabled or still moving
        }, timeout);
        if (!outcome.done) {
          if (lastState === 'missing') throw this.#timedOut(method, timeout, 'attached');
          throw new ReplError('Element did not become clickable in time', 'TimeoutError');
        }
        if (outcome.value.state === 'ok') return outcome.value;
        blocked = outcome.value;
      }
      throw new ReplError(blocked.message);
    }
    #mouse(type, point, options) {
      const o = options || {};
      return call('input.mouse', { t: this.#tab.targetId, f: point.frameKey, type, x: point.x, y: point.y, button: o.button || 'left',
        clickCount: o.clickCount == null ? 1 : Number(o.clickCount), modifiers: modifierMask(o.modifiers) | this.#tab.keyboard._held(), delay: o.delay ? Number(o.delay) : 0 });
    }
    async click(options) {
      const point = await this.#pointer('locator.click', options);
      if (options && options.trial) return;
      await this.#mouse('click', point, options);
      await settle(this.#tab);
    }
    async dblclick(options) {
      const point = await this.#pointer('locator.dblclick', options);
      if (options && options.trial) return;
      await this.#mouse('click', point, Object.assign({}, options, { clickCount: 2 }));
      await settle(this.#tab);
    }
    async hover(options) {
      const point = await this.#pointer('locator.hover', Object.assign({ enabled: false }, options));
      if (options && options.trial) return;
      await this.#mouse('move', point, options);
    }
    async tap(options) {
      const point = await this.#pointer('locator.tap', options);
      if (options && options.trial) return;
      await call('input.tap', { t: this.#tab.targetId, f: point.frameKey, x: point.x, y: point.y, modifiers: modifierMask(options && options.modifiers) });
      await settle(this.#tab);
    }
    async dragTo(target, options) {
      if (!(target instanceof Locator)) throw new ReplError('locator.dragTo: the target must be a locator.', 'TypeError');
      const o = options || {};
      const from = await this.#pointer('locator.dragTo', { force: o.force, timeout: o.timeout, position: o.sourcePosition });
      await this.#mouse('move', from);
      await this.#mouse('down', from);
      try {
        const to = await target.#pointer('locator.dragTo', { force: o.force, timeout: o.timeout, position: o.targetPosition, enabled: false });
        if (from.frameKey === to.frameKey) {
          await target.#mouse('move', { x: (from.x + to.x) / 2, y: (from.y + to.y) / 2, frameKey: to.frameKey });
        }
        await target.#mouse('move', to);
        await target.#mouse('up', to);
      } catch (error) {
        try { await this.#mouse('up', from); } catch { /* the first error is the one to report */ }
        throw error;
      }
      await settle(this.#tab);
    }
    // Waits until the element can take typed input, then leaves it focused with its old value selected.
    async #editable(method, value, timeout = ACTIONABLE_TIMEOUT_MS) {
      let lastState = 'missing';
      const outcome = await poll(async () => {
        const result = await this.#op('fillPrepare', value);
        if (result.n > 1) throw this.#strict(method, result.n);
        lastState = result.n === 0 ? 'missing' : result.state;
        return result.state === 'insert' || result.state === 'done' ? result : undefined;
      }, timeout);
      if (outcome.done) return outcome.value;
      if (lastState === 'missing') throw this.#timedOut(method, timeout, 'attached');
      throw new ReplError(method + ': timed out after ' + timeout + 'ms waiting for ' + this + ' to be ' +
        (lastState === 'hidden' ? 'visible' : lastState === 'disabled' ? 'enabled' : 'editable'), 'TimeoutError');
    }
    async fill(value, options) {
      if (value == null) throw new ReplError('locator.fill: value must be a string.', 'TypeError');
      const text = String(value);
      const ready = await this.#editable('locator.fill', text, options && options.timeout != null ? Number(options.timeout) : undefined);
      if (ready.state === 'insert') await call('input.text', { t: this.#tab.targetId, f: ready.frameKey, text });
    }
    async clear(options) {
      await this.#editable('locator.clear', '', options && options.timeout != null ? Number(options.timeout) : undefined);
    }
    async focus() { await this.#one('locator.focus', 'focus', []); }
    async blur() { await this.#one('locator.blur', 'blur', []); }
    async scrollIntoViewIfNeeded() { await this.#one('locator.scrollIntoViewIfNeeded', 'scrollIntoView', []); }
    async dispatchEvent(type, init) {
      if (typeof type !== 'string' || !type) throw new ReplError('locator.dispatchEvent: type must be a non-empty string.', 'TypeError');
      await this.#one('locator.dispatchEvent', 'dispatchEvent', [type, plainArgument(init, 'locator.dispatchEvent') || {}]);
    }
    async press(key, options) {
      await this.focus();
      await this.#tab.keyboard.press(key, options);
      await settle(this.#tab);
    }
    async type(text, options) {
      await this.focus();
      await this.#tab.keyboard.type(text, options);
    }
    pressSequentially(text, options) { return this.type(text, options); }
    async selectOption(values) {
      const outcome = await poll(async () => {
        const result = await this.#op('selectOption', values);
        if (result.n > 1) throw this.#strict('locator.selectOption', result.n);
        return result.state === 'done' ? result : undefined;
      }, ACTIONABLE_TIMEOUT_MS);
      if (!outcome.done) throw new ReplError('locator.selectOption: timed out after ' + ACTIONABLE_TIMEOUT_MS + 'ms waiting for ' + this + ' to be visible and enabled', 'TimeoutError');
      await settle(this.#tab);
      return outcome.value.values;
    }
    async setChecked(checked, options) {
      const wanted = !!checked;
      const before = await this.#one('locator.setChecked', 'checkedState', []);
      if (before.checked === wanted) return;
      if (before.radio && !wanted) throw new ReplError('locator.uncheck: a radio button cannot be unchecked; check another one instead.');
      await this.click(options);
      const after = await this.#one('locator.setChecked', 'checkedState', []);
      if (after.checked !== wanted) throw new ReplError('Clicking the checkbox did not change its state');
    }
    check(options) { return this.setChecked(true, options); }
    uncheck(options) { return this.setChecked(false, options); }
    async setInputFiles(files, options) {
      const paths = files === null ? [] : typeof files === 'string' ? [files] : files;
      if (!Array.isArray(paths) || paths.length > 32 || paths.some(path => typeof path !== 'string' || !path))
        throw new ReplError('locator.setInputFiles: pass a session file path, an array of up to 32 paths, or null.', 'TypeError');
      const timeout = options && options.timeout != null ? Number(options.timeout) : DEFAULT_LOCATOR_WAIT_TIMEOUT_MS;
      const found = await this.#one('locator.setInputFiles', 'waitState', ['attached'], timeout);
      await call('page.setInputFiles', { t: this.#tab.targetId, f: found.frameKey, chain: this.#chain, paths });
    }
    async elementHandle(options = {}) {
      const timeout = options.timeout ?? DEFAULT_LOCATOR_WAIT_TIMEOUT_MS;
      if (!Number.isFinite(timeout) || timeout < 0) throw new ReplError('Pass a non-negative timeout.', 'TypeError');
      const { done, value } = await poll(async () => {
        const frame = await this.#frameKey();
        if (frame == null) return undefined;
        const id = await helper(this.#tab, frame, 'handleFor', [this.#chain]);
        return id ? new ElementHandle(this.#tab, frame, id) : undefined;
      }, timeout);
      if (!done) throw this.#timedOut('locator.elementHandle', timeout, 'attached');
      return value;
    }
    frameLocator(selector) { return this.locator(selector).contentFrame(); }
    contentFrame() {
      return new FrameLocator(this.#tab, async () => {
        const parent = await this.#frameKey();
        if (parent === null) return null;
        const child = await call('frame.child', { t: this.#tab.targetId, f: parent, chain: this.#chain });
        return child ? child.f : null;
      }, this);
    }
  }

  // A frame scopes the ordinary locator chain. A FrameLocator resolves its owner on demand.
  class FrameScope {
    #root;
    constructor(tab, frame) { this.#root = new Locator(tab, frame, []); }
    locator(selector, options) { return this.#root.locator(selector, options); }
    getByRole(role, options) { return this.#root.getByRole(role, options); }
    getByText(text, options) { return this.#root.getByText(text, options); }
    getByLabel(text, options) { return this.#root.getByLabel(text, options); }
    frameLocator(selector) { return this.#root.frameLocator(selector); }
  }
  class FrameLocator extends FrameScope {
    #owner;
    constructor(tab, resolve, owner) { super(tab, resolve); this.#owner = owner; }
    owner() { return this.#owner; }
    first() { return this.#owner.first().contentFrame(); }
    last() { return this.#owner.last().contentFrame(); }
    nth(index) { return this.#owner.nth(index).contentFrame(); }
    [INSPECT]() { return 'FrameLocator@' + this.#owner.toString().slice('Locator@'.length); }
  }
  class Frame extends FrameScope {
    #tab; #parent; #info;
    constructor(tab, key, parent, info) {
      super(tab, key);
      this.#tab = tab; this.#parent = parent; this.#info = info;
    }
    page() { return this.#tab; }
    name() { return this.#info.name; }
    url() { return this.#parent ? this.#info.url : this.#tab.url(); }
    parentFrame() { return this.#parent; }
    [INSPECT]() { return 'Frame@' + this.url(); }
  }

  // Event listeners, like timers, belong to the current REPL run.
  const pageListeners = new Set();
  const videoControllers = new Map();
  const downloadApprovals = new Map();
  function downloadApproval(tab, id, waiting) {
    if (!tab) return;
    const ids = downloadApprovals.get(tab) || new Set();
    if (waiting) ids.add(id); else ids.delete(id);
    if (ids.size) downloadApprovals.set(tab, ids); else downloadApprovals.delete(tab);
    for (const listener of pageListeners) {
      if (listener.tab === tab && listener.name === 'download') listener.pauseTimeout?.(ids.size > 0);
    }
  }
  function checkPageEvent(name) {
    if (!['popup', 'dialog', 'close', 'download', 'filechooser'].includes(name)) throw new ReplError('Unsupported page event: ' + String(name), 'TypeError');
  }
  // Tabs whose native file chooser the host intercepts for a 'filechooser' listener of this run.
  // The host switches every one off when the run ends.
  const choosersOn = new Set();
  let ending = false;
  function hasChooserListener(tab) {
    for (const listener of pageListeners) if (listener.tab === tab && listener.name === 'filechooser') return true;
    return false;
  }
  // Requests go out in order and the host serves them in order, so a click sent after page.on/waitForEvent
  // reaches a tab whose picker is already intercepted.
  function syncChooser(tab) {
    const wanted = running && !ending && !tab._closed && hasChooserListener(tab);
    if (wanted === choosersOn.has(tab)) return;
    if (!wanted && (tab._closed || ending || !running)) { choosersOn.delete(tab); return; }
    if (wanted) choosersOn.add(tab); else choosersOn.delete(tab);
    call('page.fileChooser', { t: tab.targetId, on: wanted }).catch(error => {
      if (!wanted || !choosersOn.has(tab)) return;
      choosersOn.delete(tab);
      for (const listener of [...pageListeners]) {
        if (listener.tab !== tab || listener.name !== 'filechooser') continue;
        if (listener.cancel) listener.cancel(error);
        else {
          pageListeners.delete(listener);
          if (running) emit('[warning] filechooser listener removed: ' + error.message);
        }
      }
    });
  }
  function dropListener(listener) {
    if (!pageListeners.delete(listener)) return false;
    if (listener.name === 'filechooser') syncChooser(listener.tab);
    return true;
  }
  function listen(tab, name, fn, once = false) {
    checkPageEvent(name);
    if (name === 'download' && tab._ownership !== 'owned') throw new ReplError('Downloads require a tab opened by this session.', 'TypeError');
    if (name === 'filechooser' && tab._ownership !== 'owned') throw new ReplError('File choosers require a tab opened by this session.', 'TypeError');
    if (typeof fn !== 'function') throw new ReplError('Page event listener must be a function.', 'TypeError');
    if (tab._closed) throw new ReplError('This tab is closed.', 'TabClosedError');
    if (name === 'filechooser' && !running) throw new ReplError('No REPL run is active.', 'AbortError');
    const listener = { tab, name, fn, once };
    pageListeners.add(listener);
    if (name === 'filechooser') syncChooser(tab);
    return listener;
  }
  function dispatchPageEvent(tab, name, value) {
    const run = runNumber;
    const failed = error => {
      if (running && run === runNumber) emit('[warning] ' + name + ' listener: ' + String(error));
    };
    for (const listener of [...pageListeners]) {
      if (listener.tab !== tab || listener.name !== name || !pageListeners.has(listener)) continue;
      if (listener.once) dropListener(listener);
      try { Promise.resolve(listener.fn(value)).catch(failed); } catch (error) { failed(error); }
    }
  }
  function clearPageListeners(tab, error) {
    if (tab) downloadApprovals.delete(tab); else downloadApprovals.clear();
    for (const listener of [...pageListeners]) {
      if (tab && (listener.tab !== tab || (listener.name === 'close' && listener.cancel))) continue;
      if (listener.cancel) listener.cancel(error);
      else dropListener(listener);
    }
  }
  function waitForPageEvent(tab, name, options, onCancel) {
    checkPageEvent(name);
    const predicate = typeof options === 'function' ? options : options?.predicate;
    const timeout = options?.timeout ?? DEFAULT_WAIT_TIMEOUT_MS;
    if (predicate != null && typeof predicate !== 'function') throw new ReplError('Event predicate must be a function.', 'TypeError');
    if (!Number.isFinite(timeout) || timeout < 0) throw new ReplError('Event timeout must be a non-negative number.', 'TypeError');
    const promise = new Promise((resolve, reject) => {
      let timer;
      const finish = (settle, value) => {
        if (!dropListener(listener)) return;
        if (timer !== undefined) replClearTimeout(timer);
        settle(value);
      };
      const listener = listen(tab, name, async value => {
        try {
          if (!predicate || await predicate(value)) finish(resolve, value);
          else if (name === 'close') finish(reject, new ReplError('This tab is closed.', 'TabClosedError'));
        } catch (error) { finish(reject, error); }
      });
      listener.cancel = error => finish(reject, error);
      if (onCancel) onCancel(listener.cancel);
      if (timeout > 0) {
        const expire = () => listener.cancel(new ReplError('Timed out waiting for page event "' + name + '".', 'TimeoutError'));
        if (name !== 'download') timer = replSetTimeout(expire, timeout);
        else {
          let remaining = timeout, started;
          listener.pauseTimeout = paused => {
            if (paused && timer !== undefined) {
              remaining = Math.max(0, remaining - (N.wallNow() - started));
              replClearTimeout(timer);
              timer = undefined;
            } else if (!paused && timer === undefined) {
              started = N.wallNow();
              timer = replSetTimeout(expire, remaining);
            }
          };
          listener.pauseTimeout(downloadApprovals.has(tab));
        }
      }
    });
    // A caller can start the wait before clicking and only await it after the click.
    promise.catch(() => {});
    return promise;
  }

  // ---------------------------------------------------------------- page
  class Keyboard {
    #tab; #modifiers = 0;
    constructor(tab) { this.#tab = tab; }
    _held() { return this.#modifiers; }
    #send(sequence, delay) { return call('input.keys', { t: this.#tab.targetId, seq: sequence, delay: delay ? Number(delay) : 0 }); }
    async down(key) {
      const definition = keyDefinition(String(key), !!(this.#modifiers & MODIFIER_BIT.Shift));
      if (definition.modifier) this.#modifiers |= MODIFIER_BIT[definition.modifier];
      const typed = !!definition.text && !(this.#modifiers & (MODIFIER_BIT.Control | MODIFIER_BIT.Alt | MODIFIER_BIT.Meta));
      await this.#send([keyEvent(typed ? 'keyDown' : 'rawKeyDown', definition, this.#modifiers, typed)]);
    }
    async up(key) {
      const definition = keyDefinition(String(key), !!(this.#modifiers & MODIFIER_BIT.Shift));
      if (definition.modifier) this.#modifiers &= ~MODIFIER_BIT[definition.modifier];
      await this.#send([keyEvent('keyUp', definition, this.#modifiers, false)]);
    }
    async press(key, options) {
      await this.#send(keySequence(String(key), this.#modifiers), options && options.delay);
    }
    async insertText(text) {
      await call('input.text', { t: this.#tab.targetId, text: String(text) });
    }
    async type(text, options) {
      const delay = options && options.delay ? Number(options.delay) : 0;
      for (const ch of String(text)) {
        const known = ch === '\n' ? 'Enter' : KEYS[ch] && !KEYS[ch].modifier ? ch : '';
        if (known) await this.#send(keySequence(known, this.#modifiers));
        else await this.insertText(ch);
        if (delay) await pause(delay);
      }
    }
    [INSPECT]() { return 'Keyboard'; }
  }
  class Mouse {
    #tab; #x = 0; #y = 0;
    constructor(tab) { this.#tab = tab; }
    #send(type, extra) {
      return call('input.mouse', Object.assign({ t: this.#tab.targetId, type, x: this.#x, y: this.#y, button: 'left', clickCount: 1,
        modifiers: this.#tab.keyboard._held() }, extra || {}));
    }
    #point(x, y, method) {
      if (!Number.isFinite(x) || !Number.isFinite(y)) throw new ReplError(method + ': x and y must be numbers.', 'TypeError');
      this.#x = x; this.#y = y;
    }
    async move(x, y, options) {
      const steps = options && options.steps > 1 ? Math.floor(options.steps) : 1;
      const fromX = this.#x, fromY = this.#y;
      if (!Number.isFinite(x) || !Number.isFinite(y)) throw new ReplError('mouse.move: x and y must be numbers.', 'TypeError');
      for (let i = 1; i <= steps; i++) {
        this.#x = fromX + (x - fromX) * (i / steps);
        this.#y = fromY + (y - fromY) * (i / steps);
        await this.#send('move');
      }
    }
    async down(options) { await this.#send('down', { button: (options && options.button) || 'left', clickCount: (options && options.clickCount) || 1 }); }
    async up(options) { await this.#send('up', { button: (options && options.button) || 'left', clickCount: (options && options.clickCount) || 1 }); }
    async click(x, y, options) {
      this.#point(x, y, 'mouse.click');
      const o = options || {};
      await this.#send('click', { button: o.button || 'left', clickCount: o.clickCount == null ? 1 : Number(o.clickCount), delay: o.delay ? Number(o.delay) : 0 });
    }
    async dblclick(x, y, options) { await this.click(x, y, Object.assign({}, options, { clickCount: 2 })); }
    async wheel(deltaX, deltaY) { await this.#send('wheel', { deltaX: Number(deltaX) || 0, deltaY: Number(deltaY) || 0 }); }
    [INSPECT]() { return 'Mouse'; }
  }
  class Page {
    constructor(record) {
      this.targetId = record.targetId;
      this.#main = new Frame(this, '', null, { name: '' });
      Object.defineProperties(this, {
        _url: { value: '', writable: true }, _title: { value: '', writable: true }, _viewport: { value: null, writable: true },
        _ownership: { value: 'owned', writable: true }, _source: { value: 'open_tab', writable: true }, _closed: { value: false, writable: true },
        keyboard: { value: new Keyboard(this), enumerable: false }, mouse: { value: new Mouse(this), enumerable: false },
      });
      const tab = this;
      Object.defineProperty(this, 'console', { enumerable: false, value: Object.freeze({
        logs: () => call('page.console', { t: tab.targetId }),
        clear: () => call('page.console', { t: tab.targetId, clear: true }).then(() => undefined),
      }) });
      this._update(record);
    }
    _update(info) {
      if (!info) return;
      if (typeof info.url === 'string') this._url = info.url;
      if (typeof info.title === 'string') this._title = info.title;
      if (info.viewport && info.viewport.width > 0 && info.viewport.height > 0) this._viewport = { width: info.viewport.width, height: info.viewport.height };
      if (info.ownership) this._ownership = info.ownership;
      if (info.source) this._source = info.source;
    }
    [INSPECT]() {
      const index = tabList.indexOf(this);
      return 'Page(' + (index >= 0 ? 'tabs[' + index + ']' : 'closed') + ') ' + tabLabel(this);
    }
    toString() { return this[INSPECT](); }
    // --- navigation (modify)
    async goto(url, options) {
      const target = normalizeUrl(url, 'page.goto');
      const waitUntil = (options && options.waitUntil) || 'interactive';
      if (!LOAD_STATES.has(waitUntil)) throw new ReplError('page.goto: waitUntil must be one of interactive, stable, commit, networkidle, load, domcontentloaded.', 'TypeError');
      const timeout = options && options.timeout != null ? Number(options.timeout) : DEFAULT_WAIT_TIMEOUT_MS;
      const started = N.now();
      const result = await call('page.navigate', { t: this.targetId, url: target, timeout });
      if (result && result.errorText) throw new ReplError('page.goto: ' + result.errorText + ' at ' + target);
      this._update(result);
      if (waitUntil !== 'commit' && !(await waitForState(this, waitUntil, Math.max(0, timeout - (N.now() - started))))) {
        throw new ReplError('page.goto: Timeout ' + timeout + 'ms exceeded waiting for "' + waitUntil + '" at ' + target, 'TimeoutError');
      }
      return null;
    }
    async #history(method, op, a) {
      const result = await call(op, Object.assign({ t: this.targetId }, a));
      if (result && result.none) return null;
      this._update(result);
      if (!(await waitForState(this, 'interactive', DEFAULT_WAIT_TIMEOUT_MS))) {
        throw new ReplError(method + ': Timeout ' + DEFAULT_WAIT_TIMEOUT_MS + 'ms exceeded.', 'TimeoutError');
      }
      return null;
    }
    goBack() { return this.#history('page.goBack', 'page.history', { delta: -1 }); }
    goForward() { return this.#history('page.goForward', 'page.history', { delta: 1 }); }
    reload() { return this.#history('page.reload', 'page.reload', {}); }
    // --- waiting
    async waitForLoadState(state, timeout) {
      let wanted = state == null ? 'interactive' : String(state);
      if (!LOAD_STATES.has(wanted)) throw new ReplError('page.waitForLoadState: state must be one of interactive, stable, commit, networkidle, load, domcontentloaded.', 'TypeError');
      let limit = timeout != null && typeof timeout === 'object' ? timeout.timeout : timeout;
      limit = limit == null ? DEFAULT_WAIT_TIMEOUT_MS : Number(limit);
      if (wanted === 'networkidle' || wanted === 'load') {
        emit('[system] this is redundant wait: actions and openTab already wait for the page to be interactive and stable. "' + wanted +
          '" is replaced by "stable" with a ' + (STABLE_SUBSTITUTE_TIMEOUT_MS / 1000) + 's limit.');
        await waitForState(this, 'stable', STABLE_SUBSTITUTE_TIMEOUT_MS);
        return;
      }
      if (!(await waitForState(this, wanted, limit))) {
        throw new ReplError('page.waitForLoadState: Timeout ' + limit + 'ms exceeded waiting for "' + wanted + '".', 'TimeoutError');
      }
    }
    async waitForURL(pattern, options) {
      const timeout = options && options.timeout != null ? Number(options.timeout) : DEFAULT_WAIT_TIMEOUT_MS;
      let matches;
      if (pattern instanceof RegExp) matches = url => pattern.test(url);
      else if (typeof pattern === 'function') matches = url => { try { return !!pattern(new URL(url)); } catch { return false; } };
      else if (typeof pattern === 'string' && pattern) {
        if (pattern.indexOf('*') >= 0) {
          const glob = new RegExp('^' + pattern.replace(/[.+^${}()|[\]\\?]/g, '\\$&').replace(/\*\*/g, '\u0000').replace(/\*/g, '[^/]*').replace(/\u0000/g, '.*') + '$');
          matches = url => glob.test(url);
        } else matches = url => url === pattern || url === pattern + '/' || url + '/' === pattern;
      } else throw new ReplError('page.waitForURL: expected a string, a RegExp or a function.', 'TypeError');
      const deadline = N.now() + timeout;
      for (;;) {
        const info = await readState(this);
        if (info && matches(info.url)) return;
        if (N.now() >= deadline) throw new ReplError('page.waitForURL: Timeout ' + timeout + 'ms exceeded waiting for ' + String(pattern) + ' (now at ' + shortUrl(this._url) + ')', 'TimeoutError');
        await pause(Math.min(URL_POLL_MS, Math.max(1, deadline - N.now())));
      }
    }
    async waitForSelector(selector, options) {
      const found = this.locator(selector);
      await found.waitFor({ state: (options && options.state) || 'visible', timeout: options && options.timeout });
      return found;
    }
    // --- elements
    locator(selector, options) {
      const parsed = parseSelector(selector);
      const chain = parsed.chain.slice();
      if (options && options.hasText != null) chain.push(textStep('hasText', options.hasText));
      return new Locator(this, parsed.frame || '', chain);
    }
    getByRole(role, options) { return new Locator(this, '', [roleStep(role, options)]); }
    getByText(text, options) { return new Locator(this, '', [textStep('text', text, options)]); }
    getByLabel(text, options) { return new Locator(this, '', [textStep('label', text, options)]); }
    click(selector, options) { return this.locator(selector).click(options); }
    fill(selector, value, options) { return this.locator(selector).fill(value, options); }
    async $(selector) {
      emit('[warning] page.$() is deprecated here; use page.locator(selector). Returning a locator for the first match (null when nothing matches).');
      const found = this.locator(selector).first();
      return (await found.count()) ? found : null;
    }
    async $$(selector) {
      emit('[warning] page.$$() is deprecated here; use page.locator(selector).all(). Returning locators.');
      return this.locator(selector).all();
    }
    async $$eval(selector, fn, argument) {
      emit('[warning] page.$$eval() is deprecated here; use page.locator(selector).evaluateAll(fn, arg).');
      return this.locator(selector).evaluateAll(fn, argument);
    }
    // --- script (the one way to run arbitrary code in a page: the host checks `modify`)
    async evaluate(fn, argument, options) {
      const payload = Object.assign(evaluatePayload(fn, argument, 'page.evaluate'), { t: this.targetId, f: '',
        world: options && options.world === 'isolated' ? 'isolated' : 'main', userGesture: !!(options && options.userGesture) });
      const result = await call('page.evaluate', payload);
      return result ? result.v : undefined;
    }
    // --- reads
    url(options) { return options && options.truncate ? shortUrl(this._url) : this._url; }
    async title() {
      const info = await helper(this, '', 'pageState', []);
      this._update(info);
      return info.title;
    }
    content() { return helper(this, '', 'content', []); }
    snapshot(options) { return takeSnapshot(this, options, true); }
    viewportSize() { return this._viewport ? { width: this._viewport.width, height: this._viewport.height } : null; }
    // --- capture
    async screenshot(options) {
      const o = options || {};
      const request = { t: this.targetId, type: o.type || 'png', fullPage: !!o.fullPage };
      if (!/^(png|jpeg|webp)$/.test(request.type)) throw new ReplError('page.screenshot: type must be png, jpeg or webp.', 'TypeError');
      if (o.quality != null) request.quality = Number(o.quality);
      if (o.timeout != null) request.timeout = Number(o.timeout);
      if (o.clip) request.clip = { x: Number(o.clip.x), y: Number(o.clip.y), width: Number(o.clip.width), height: Number(o.clip.height) };
      let redirected = '';
      if (o.path != null) {
        let path = String(o.path);
        if (/^\/tmp(\/|$)/.test(path)) {         // there is no /tmp here: the session's own tmp folder takes it
          redirected = path;
          path = 'tmp/' + (path.slice(5) || 'screenshot-' + N.now() + '.' + (request.type === 'jpeg' ? 'jpg' : request.type));
        }
        request.path = path;
      }
      let result;
      try { result = await call('page.screenshot', request); } catch (error) {
        if (!request.fullPage || isPermissionError(error) || error.name === 'AbortError') throw error;
        request.fullPage = false;
        result = await call('page.screenshot', request);
        emit('[system] full-page screenshot failed; returned viewport fallback.');
      }
      if (redirected) emit('[warning] "' + redirected + '" is outside the session folder; the screenshot was saved to the session tmp folder instead: ' + (result.path || request.path));
      return imageFromHost(result);
    }
    // --- tabs
    bringToFront() {
      setCurrent(this);
      emit('page is now [tabs[' + tabList.indexOf(this) + ']: ' + tabLabel(this) + ']');
      return Promise.resolve();
    }
    close() { return closeTab(this); }
    #main;
    frameLocator(selector) { return this.locator(selector).contentFrame(); }
    mainFrame() { return this.#main; }
    async frames() {
      const result = [];
      const seen = new Set();
      const visit = async (key, parent) => {
        if (seen.has(key)) return;
        seen.add(key);
        const info = await helper(this, key, 'frameInfo', []);
        const frame = parent ? new Frame(this, key, parent, info) : this.#main;
        result.push(frame);
        for (let n = 0; n < info.children; n++) {
          const chain = [{ k: 'css', s: 'iframe,frame' }, { k: 'nth', n }];
          const child = await call('frame.child', { t: this.targetId, f: key, chain });
          if (child) await visit(child.f, frame);
        }
      };
      await visit('', null);
      return result;
    }
    waitForEvent(name, options) { return waitForPageEvent(this, name, options); }
    on(name, fn) { listen(this, name, fn); return this; }
    once(name, fn) { listen(this, name, fn, true); return this; }
    off(name, fn) {
      checkPageEvent(name);
      for (const listener of [...pageListeners]) {
        if (listener.tab === this && listener.name === name && listener.fn === fn) dropListener(listener);
      }
      return this;
    }
    // --- page exports
    async pdf(options = {}) {
      const allowed = ['path','format','width','height','margin','landscape','printBackground','pageRanges','preferCSSPageSize','scale'];
      if (!options || typeof options !== 'object' || Array.isArray(options) || Object.keys(options).some(key => !allowed.includes(key))) {
        throw new ReplError('Unsupported PDF option.', 'TypeError');
      }
      if (options.margin !== undefined && (!options.margin || typeof options.margin !== 'object' || Array.isArray(options.margin) ||
          Object.keys(options.margin).some(side => !['top', 'bottom', 'left', 'right'].includes(side)))) {
        throw new ReplError('Pass PDF margins as top, right, bottom and left dimensions.', 'TypeError');
      }
      const sizes = {letter:[8.5,11],legal:[8.5,14],tabloid:[11,17],ledger:[17,11],
        a3:[297/25.4,420/25.4],a4:[210/25.4,297/25.4],a5:[148/25.4,210/25.4],
        a6:[105/25.4,148/25.4],a2:[420/25.4,594/25.4],a1:[594/25.4,841/25.4],a0:[841/25.4,1189/25.4]};
      function inches(length) {
        if (typeof length==='number' && Number.isFinite(length)) return length/96;
        const match=/^\s*(\d+(?:\.\d*)?|\.\d+)\s*(in|px|mm|cm)?\s*$/i.exec(length);
        if (!match) throw new ReplError('Use px, in, cm or mm for PDF dimensions.', 'TypeError');
        return Number(match[1])*({in:1,mm:1/25.4,cm:1/2.54,px:1/96}[(match[2]||'px').toLowerCase()]);
      }
      const size=sizes[String(options.format??'letter').toLowerCase()];
      if (!Array.isArray(size)) throw new ReplError('Unknown paper format.', 'TypeError');
      const args={t:this.targetId, paperWidth:options.format || options.width===undefined ? size[0]:inches(options.width),
        paperHeight:options.format || options.height===undefined ? size[1]:inches(options.height)};
      for (const [side,key] of [['top','marginTop'],['bottom','marginBottom'],['left','marginLeft'],['right','marginRight']])
        args[key]=inches(options.margin?.[side]??0);
      for (const key of ['path','landscape','printBackground','pageRanges','preferCSSPageSize','scale'])
        if (options[key]!==undefined) args[key]=options[key];
      return fromBase64(await call('page.pdf',args), Uint8Array);
    }
    video() {
      if (!running || ending || this._closed || this._ownership !== 'owned') {
        throw new ReplError('Recording requires a tab opened by this session.', 'TypeError');
      }
      if (videoControllers.has(this)) return videoControllers.get(this);
      const run = runNumber;
      let document = null;
      const controller = recordingFactory({
        capture: async ({ quality }) => {
          const frame = await call('page.videoFrame', { t: this.targetId, quality, document });
          document = frame.document;
          return fromBase64(frame.data, Uint8Array);
        },
        save: (path, bytes) => call('page.saveVideo', {
          t: this.targetId, path, document, data: toBase64(bytes),
        }),
        alive: () => running && !ending && runNumber === run && !this._closed,
        now: N.now, sleep,
      });
      const handle = Object.freeze({
        start: options => controller.start(options),
        stop: async options => {
          try { return await controller.stop(options); }
          finally { if (!controller.status().recording) document = null; }
        },
        status: () => controller.status(),
        dispose: () => controller.dispose(),
      });
      videoControllers.set(this, handle);
      return handle;
    }
    setInputFiles(selector, files, options) { return this.locator(selector).setInputFiles(files, options); }
    async openPopupUrl(url, options = {}) {
      const target = normalizeUrl(new URL(String(url), this._url).href, 'page.openPopupUrl');
      let cancel;
      const opened = waitForPageEvent(this, 'popup', options, fn => { cancel = fn; });
      try {
        const [popup] = await Promise.all([opened, call('page.openPopup', { t: this.targetId, url: target })]);
        return popup;
      } catch (error) {
        cancel?.(error);
        throw error;
      }
    }
    async grantNotificationPermission() {
      const permission = await call('page.requestNotifications', { t: this.targetId });
      if (permission !== 'granted') throw new ReplError('Notification permission was not granted.', 'PermissionDeniedError');
      return permission;
    }
  }

  // ---------------------------------------------------------------- tabs
  const tabList = [];
  let current = null;
  function pageOf(target, usage) {
    if (!(target instanceof Page)) throw new ReplError(usage + ': the first argument must be a tab (page or tabs[i]).' + (target == null ? ' `page` is null: call openTab(url) first.' : ''), 'TypeError');
    return target;
  }
  function setCurrent(tab) {
    current = tab;
    notify('tab.activate', { t: tab ? tab.targetId : null });
  }
  function track(record) {
    let tab = tabList.find(item => item.targetId === record.targetId);
    if (tab) tab._update(record);
    else { tab = new Page(record); tabList.push(tab); }
    return tab;
  }
  function syncTabs(records, active) {
    const known = new Map(tabList.map(tab => [tab.targetId, tab]));
    tabList.length = 0;
    for (const record of records || []) {
      let tab = known.get(record.targetId);
      if (tab) { tab._update(record); known.delete(record.targetId); } else tab = new Page(record);
      tabList.push(tab);
    }
    for (const gone of known.values()) gone._closed = true;
    if (!current || !tabList.includes(current)) {
      current = tabList.find(tab => tab.targetId === active) || tabList[tabList.length - 1] || null;
    }
  }
  function dropTab(tab) {
    videoControllers.get(tab)?.dispose();
    videoControllers.delete(tab);
    if (tab._closed) return;
    const index = tabList.indexOf(tab);
    if (index >= 0) tabList.splice(index, 1);
    tab._closed = true;
    dispatchPageEvent(tab, 'close', tab);
    clearPageListeners(tab, new ReplError('This tab is closed.', 'TabClosedError'));
    if (current !== tab) return;
    if (tabList.length) {
      setCurrent(tabList[tabList.length - 1]);
      emit('[system] tab closed. `page` is changed to the last tab: ' + tabLabel(current));
    } else {
      setCurrent(null);
      emit('[system] last tab closed. `page` is now null. call openTab(url) to open a new one.');
    }
  }
  async function openTab(url) {
    const target = normalizeUrl(url, 'openTab');
    const created = await call('tabs.open', { url: target, anchor: current ? current.targetId : null });
    const tab = track(created.tab);
    try {
      setCurrent(tab);
      try { await waitForState(tab, 'stable', STABLE_SUBSTITUTE_TIMEOUT_MS); } catch (error) { if (isPermissionError(error) || error.name === 'AbortError') throw error; }
    } catch (error) {
      try { await call('tabs.close', { t: tab.targetId }); } catch { /* the first error is the one to report */ }
      dropTab(tab);
      throw error;
    }
    if (created.warning) emit('[warning] ' + created.warning);
    emit('\u2714\ufe0e Opened a new tab and set it active: tabs[' + tabList.indexOf(tab) + '], page \u2192 ' + tabLabel(tab));
    if (tabList.length >= OPEN_TAB_WARNING_THRESHOLD) emit('[warning] ' + tabList.length + ' tabs are open. Close tabs you do not need.');
    return tab;
  }
  async function closeTab(target) {
    const tab = target instanceof Page ? target : tabList.find(item => item.targetId === target);
    if (!tab || !tabList.includes(tab)) {
      throw new ReplError('Tab ' + (target instanceof Page ? target.targetId : String(target)) + ' is not tracked in this session.');
    }
    await call('tabs.close', { t: tab.targetId });
    dropTab(tab);
  }
  function listBrowserTabs() { return call('tabs.list', {}); }
  async function attach(op, a) {
    const attached = await call(op, a);
    const tab = track(attached.tab);
    setCurrent(tab);
    emit('\u2714\ufe0e Attached the browser tab and set it active: tabs[' + tabList.indexOf(tab) + '], page \u2192 ' + tabLabel(tab));
    return tab;
  }
  function attachBrowserTab(targetId) {
    if (typeof targetId !== 'string' || !targetId) throw new ReplError('attachBrowserTab(targetId): targetId must be a string from listBrowserTabs().', 'TypeError');
    return attach('tabs.attach', { targetId });
  }
  function attachActiveBrowserTab() { return attach('tabs.attachActive', {}); }
  function getTabByTargetId(targetId) { return tabList.find(tab => tab.targetId === targetId) || null; }

  // ---------------------------------------------------------------- file chooser
  // A native file chooser the page opened while a 'filechooser' listener existed. Chromium showed no
  // picker; setFiles puts session files into its input (the host checks the tab, run, frame and paths).
  class ElementHandle extends Locator {
    #tab; #frame; #id;
    constructor(tab, frame, id) {
      super(tab, frame, [{ k: 'handle', id }]);
      this.#tab = tab;
      this.#frame = frame;
      this.#id = id;
    }
    async dispose() {
      if (!this.#id) return;
      if (!this.#tab._closed) await helper(this.#tab, this.#frame, 'releaseHandle', [this.#id]);
      this.#id = null;
    }
    [INSPECT]() { return 'ElementHandle@' + tabLabel(this.#tab); }
  }

  class FileChooser {
    #tab; #id; #multiple; #input; #used = false;
    constructor(tab, event) {
      this.#tab = tab; this.#id = Number(event.id); this.#multiple = !!event.multiple; this.#input = event.input !== false;
    }
    page() { return this.#tab; }
    isMultiple() { return this.#multiple; }
    async element() {
      if (!this.#input || this.#used) throw new ReplError('This chooser no longer has an available file input.', 'TypeError');
      const args = { t: this.#tab.targetId, id: this.#id };
      let handle = await call('page.chooserElement', args);
      if (handle.needsFrame) {
        await this.#tab.frames();
        handle = await call('page.chooserElement', args);
      }
      if (!handle.id) throw new ReplError('The file input frame is no longer available.');
      return new ElementHandle(this.#tab, handle.f, handle.id);
    }
    async setFiles(files, options) {
      const paths = files === null ? [] : typeof files === 'string' ? [files] : files;
      if (!Array.isArray(paths) || paths.length > 32 || paths.some(path => typeof path !== 'string' || !path))
        throw new ReplError('fileChooser.setFiles: pass a session file path, an array of up to 32 paths, or null.', 'TypeError');
      if (!this.#input) throw new ReplError('fileChooser.setFiles: this file chooser was not opened by a file input.', 'TypeError');
      if (paths.length > 1 && !this.#multiple) throw new ReplError('fileChooser.setFiles: this file chooser accepts only one file.', 'TypeError');
      if (this.#used) throw new ReplError('fileChooser.setFiles: this file chooser was already used. Wait for a new filechooser event.');
      if (this.#tab._closed) throw new ReplError('This tab is closed.', 'TabClosedError');
      this.#used = true;
      await call('page.chooserSetFiles', { t: this.#tab.targetId, id: this.#id, paths });
    }
    [INSPECT]() { return 'FileChooser@' + tabLabel(this.#tab) + (this.#multiple ? ' [multiple]' : ''); }
  }

  // ---------------------------------------------------------------- host events
  function dialogLine(event) {
    const tab = tabList.find(item => item.targetId === event.targetId);
    const index = tabList.indexOf(tab);
    const who = tab && tab === current ? '`page`' : index >= 0 ? '`tabs[' + index + ']`' : 'a tab';
    const message = N.stringify(String(event.message == null ? '' : event.message));
    switch (event.kind) {
      case 'alert': return '[system] ' + who + ' showed an alert dialog: ' + message + '. options: [OK]. auto-accepted (OK).';
      case 'prompt': return '[system] ' + who + ' showed a prompt dialog: ' + message + '. options: [OK] [Cancel]. auto-accepted with default value ' + N.stringify(String(event.defaultValue == null ? '' : event.defaultValue)) + '.';
      case 'beforeunload': return '[system] ' + who + ' showed a beforeunload dialog: ' + message + '. options: [Leave] [Stay]. auto-accepted (Leave).';
      default: return '[system] ' + who + ' showed a confirm dialog: ' + message + '. options: [OK] [Cancel]. auto-accepted (OK).';
    }
  }
  function handleEvent(event) {
    if (!event || typeof event.type !== 'string') return;
    switch (event.type) {
      case 'line': emit(String(event.text)); break;
      case 'tab.updated': {
        const tab = tabList.find(item => item.targetId === (event.tab && event.tab.targetId));
        if (tab) tab._update(event.tab);
        break;
      }
      case 'tab.closed': {
        const tab = tabList.find(item => item.targetId === event.targetId);
        if (tab) dropTab(tab);
        break;
      }
      case 'popup': {
        if (!event.tab) break;
        const tab = track(event.tab);
        const index = tabList.indexOf(tab);
        dispatchPageEvent(getTabByTargetId(event.opener), 'popup', tab);
        emit('[system] popup opened: ' + tabLabel(tab) + '. `page` is unchanged; explicitly access it via `tabs[' + index + ']` or switch it with `page = tabs[' + index + '];`');
        break;
      }
      case 'downloadApproval': {
        downloadApproval(getTabByTargetId(event.targetId), event.id, event.waiting);
        break;
      }
      case 'download': {
        const download = Object.freeze({ suggestedFilename: () => event.name, path: async () => event.path });
        dispatchPageEvent(getTabByTargetId(event.targetId), 'download', download);
        emit('[system] Download completed: ' + event.path);
        break;
      }
      case 'downloadFailed': {
        const tab = getTabByTargetId(event.targetId);
        for (const listener of [...pageListeners]) {
          if (listener.tab === tab && listener.name === 'download' && listener.cancel)
            listener.cancel(new ReplError(event.error, 'DownloadError'));
        }
        emit('[system] ' + event.error);
        break;
      }
      case 'dialog': {
        emit(dialogLine(event));
        const dialog = Object.freeze({
          type: () => event.kind, message: () => event.message, defaultValue: () => event.defaultValue || '',
        });
        dispatchPageEvent(getTabByTargetId(event.targetId), 'dialog', dialog);
        break;
      }
      case 'filechooser': {
        const tab = getTabByTargetId(event.targetId);
        if (!tab) break;
        if (hasChooserListener(tab)) dispatchPageEvent(tab, 'filechooser', new FileChooser(tab, event));
        else {
          const index = tabList.indexOf(tab);
          emit('[system] ' + (tab === current ? '`page`' : '`tabs[' + index + ']`') + ' opened a file chooser after its filechooser listener was removed; it was dismissed without files.');
        }
        break;
      }
      default:
    }
  }
  function onEvent(text) {
    let event;
    try { event = N.parse(text); } catch { return; }
    handleEvent(event);
    flushOutput();
  }

  // ---------------------------------------------------------------- run hooks
  function beginRun(text) {
    let info = {};
    try { info = N.parse(text) || {}; } catch { /* run with what we have */ }
    running = true;
    ending = false;
    choosersOn.clear();
    runNumber = Number(info.run) || runNumber + 1;
    syncTabs(info.tabs, info.active);
    for (const event of info.events || []) handleEvent(event);
    if (typeof info.code === 'string') {
      const seen = new Set();
      for (const match of info.code.matchAll(/\btree\s*\??\.\s*(slice|substring|substr|split)\s*\(/g)) seen.add(match[1] === 'substr' ? 'substring' : match[1]);
      for (const method of seen) emit(SLICE_WARNINGS[method]);
    }
    flushOutput();
    return N.stringify({ run: runNumber, page: current ? current.targetId : null, tabs: tabList.length });
  }
  function endRun(text) {
    let info = {};
    try { info = (text && N.parse(text)) || {}; } catch { /* default reason */ }
    // The host switches file chooser interception off itself when the run ends.
    ending = true;
    for (const handle of videoControllers.values()) handle.dispose();
    videoControllers.clear();
    choosersOn.clear();
    clearPageListeners(null, new ReplError('The REPL run ended.', 'AbortError'));
    const cleared = clearRunTimers();
    const dropped = pending.size;
    for (const waiter of pending.values()) waiter.reject({ name: 'AbortError', message: 'The REPL run ended before this operation finished' + (info.reason ? ' (' + info.reason + ')' : '') + '.' });
    pending.clear();
    flushOutput();
    running = false;
    return N.stringify({ run: runNumber, page: current ? current.targetId : null, url: current ? current._url : null, timers: cleared, pending: dropped });
  }

  // ---------------------------------------------------------------- error text for the tool result
  const modelFrames = stack => String(stack || '').split('\n').filter(line => /^\s+at /.test(line) && line.indexOf(MODEL_SOURCE + ':') >= 0).map(line => '    ' + line.trim());
  function describeThrown(value) {
    if (value !== null && typeof value === 'object' && (value instanceof Error || typeof value.message === 'string')) {
      return { head: (value.name || 'Error') + ': ' + value.message, frames: modelFrames(value.stack), cause: value.cause, message: String(value.message) };
    }
    return { head: typeof value === 'string' ? value : inspect(value, 2), frames: [], cause: undefined, message: '' };
  }
  // formatError(thrown) -> "Error: <name>: <message>" + stack down to the model code lines + "Caused by: \u2026"
  function formatError(thrown) {
    const first = describeThrown(thrown);
    const lines = ['Error: ' + first.head].concat(first.frames);
    let cause = first.cause;
    for (let depth = 0; cause !== undefined && cause !== null && depth < 5; depth++) {
      const next = describeThrown(cause);
      lines.push('Caused by: ' + next.head);
      for (const frame of next.frames) lines.push(frame);
      cause = next.cause;
    }
    if (/^SyntaxError: Identifier '.*' has already been declared/.test(first.head)) lines.push(REDECLARED_HINT);
    return lines.join('\n');
  }

  // ---------------------------------------------------------------- globals
  const define = (target, name, descriptor) => {
    try { Object.defineProperty(target, name, descriptor); return true; } catch { return false; }
  };
  const fixed = (name, value) => define(G, name, { value, writable: false, configurable: false, enumerable: false });
  const later = name => new Proxy(function () {}, {
    get: (_, key) => (typeof key === 'symbol' || key === 'then' || key === 'toJSON' ? undefined : (...args) => notYet(name + '.' + String(key))),
    apply: () => notYet(name),
    construct: () => notYet(name),
  });

  // Outside channels the hidden document was born with. The host blocks the network anyway (proxy, request handler, CSP).
  function hideGlobals() {
    const gone = ['XMLHttpRequest', 'WebSocket', 'WebSocketStream', 'EventSource', 'WebTransport', 'Worker', 'SharedWorker', 'ServiceWorker',
      'BroadcastChannel', 'RTCPeerConnection', 'webkitRTCPeerConnection', 'RTCDataChannel', 'indexedDB', 'localStorage', 'sessionStorage',
      'caches', 'cookieStore', 'open', 'close', 'print', 'showOpenFilePicker', 'showSaveFilePicker',
      'showDirectoryPicker', 'openDatabase', 'webkitRequestFileSystem', 'Notification', 'PaymentRequest', 'importScripts'];
    for (const name of gone) {
      if (!(name in G)) continue;
      if (!define(G, name, { value: undefined, writable: false, configurable: false, enumerable: false })) { try { G[name] = undefined; } catch { /* stays */ } }
    }
    const navigatorProto = typeof Navigator === 'function' ? Navigator.prototype : null;
    if (navigatorProto) {
      define(navigatorProto, 'sendBeacon', { value: () => false, writable: false, configurable: false });
      for (const name of ['serviceWorker', 'clipboard', 'credentials', 'usb', 'hid', 'serial', 'bluetooth', 'geolocation', 'mediaDevices', 'storage', 'locks', 'presentation']) {
        if (name in navigatorProto) define(navigatorProto, name, { get: () => undefined, configurable: false });
      }
    }
    const documentProto = typeof Document === 'function' ? Document.prototype : null;
    if (documentProto) {
      const refuse = name => function () { throw new ReplError('document.' + name + ' is not available in the REPL.'); };
      for (const name of ['write', 'writeln', 'open', 'close', 'execCommand']) define(documentProto, name, { value: refuse(name), writable: false, configurable: false });
      define(documentProto, 'cookie', { get: () => '', set: () => {}, configurable: false });
      define(documentProto, 'domain', { get: () => '', set: () => {}, configurable: false });
    }
    // A document change would drop every variable: only hash changes may pass.
    try {
      if (G.navigation && typeof G.navigation.addEventListener === 'function') {
        G.navigation.addEventListener('navigate', event => { if (!event.hashChange && event.cancelable) event.preventDefault(); });
      }
    } catch { /* no Navigation API: the host still cancels the request */ }
  }
  hideGlobals();

  // A failed call that nobody awaited would vanish: say so in the output of the run it belongs to.
  try {
    if (typeof G.addEventListener === 'function') {
      G.addEventListener('unhandledrejection', event => {
        const reason = event.reason;
        if (typeof event.preventDefault === 'function') event.preventDefault();
        if (!running || (reason && reason.name === 'AbortError')) return;
        const text = reason !== null && typeof reason === 'object' && typeof reason.message === 'string' ? (reason.name || 'Error') + ': ' + reason.message : inspect(reason, 2);
        emit('[warning] unhandled promise rejection (missing await?): ' + text);
      });
    }
  } catch { /* no event target here */ }

  // Trackable animation frames and idle callbacks (also cleared when the run ends).
  if (typeof N.raf === 'function') {
    fixed('requestAnimationFrame', fn => { const id = N.raf(time => { frames.delete(id); fn(time); }); frames.add(id); return id; });
    fixed('cancelAnimationFrame', id => { frames.delete(id); N.caf(id); });
  }
  if (typeof N.ric === 'function') {
    fixed('requestIdleCallback', (fn, options) => { const id = N.ric(deadline => { idles.delete(id); fn(deadline); }, options); idles.add(id); return id; });
    fixed('cancelIdleCallback', id => { idles.delete(id); N.cic(id); });
  }
  fixed('setTimeout', replSetTimeout);
  fixed('setInterval', replSetInterval);
  fixed('clearTimeout', replClearTimeout);
  fixed('clearInterval', replClearInterval);
  fixed('sleep', sleep);
  fixed('console', Object.freeze({ log: consoleLog }));
  fixed('display', display);
  define(G, 'page', {
    get: () => current,
    set: value => {
      if (value !== null && !(value instanceof Page)) throw new ReplError('`page` must be one of tabs[i] (or null).', 'TypeError');
      if (value && !tabList.includes(value)) throw new ReplError('Tab ' + value.targetId + ' is not tracked in this session.');
      setCurrent(value);
    },
    configurable: false, enumerable: true,
  });
  define(G, 'tabs', {
    get: () => tabList,
    set: () => { throw new ReplError('`tabs` is read-only; use openTab(url), closeTab(tab) or attachBrowserTab(targetId).', 'TypeError'); },
    configurable: false, enumerable: true,
  });
  fixed('openTab', openTab);
  fixed('closeTab', closeTab);
  fixed('listBrowserTabs', listBrowserTabs);
  fixed('attachBrowserTab', attachBrowserTab);
  fixed('attachActiveBrowserTab', attachActiveBrowserTab);
  fixed('getTabByTargetId', getTabByTargetId);
  fixed('snapshot', snapshot);
  fixed('annotatedScreenshot', annotatedScreenshot);
  fixed('fetch', function fetchResource(url, options = {}) {
    if (!running || !current) throw new ReplError('fetch needs an active REPL tab.');
    if (!options || typeof options !== 'object' || Object.keys(options).some(key => !['method', 'credentials'].includes(key))) {
      throw new ReplError('fetch supports method and credentials options.', 'TypeError');
    }
    const method = String(options.method ?? 'GET').toUpperCase();
    const credentials = options.credentials ?? 'same-origin';
    if (!['GET', 'HEAD'].includes(method) || !['same-origin', 'omit'].includes(credentials)) {
      throw new ReplError('Use GET or HEAD with same-origin or omitted credentials.', 'TypeError');
    }
    return call('page.fetch', { t: current.targetId, url: String(url), method, credentials }).then(result => {
      const noBody = method === 'HEAD' || [204, 205, 304].includes(result.status);
      function withUrl(response) {
        Object.defineProperties(response, {
          url: { value: result.url },
          clone: { value: () => withUrl(Response.prototype.clone.call(response)) },
        });
        return response;
      }
      return withUrl(new Response(noBody ? null : fromBase64(result.data, Uint8Array), {
        status: result.status, statusText: result.statusText, headers: result.headers,
      }));
    });
  });
  // Session file bytes cross the JSON bridge as base64. Only the host resolves paths.
  const maxFileBytes = 1024 * 1024;
  function fileEncoding(options, fallback) {
    if (options && typeof options === 'object' && (Array.isArray(options) || Object.keys(options).some(key => key !== 'encoding'))) {
      throw new ReplError('Only the encoding option is supported for session files.', 'TypeError');
    }
    const value = options && typeof options === 'object' ? options.encoding : options;
    if (value == null) return fallback;
    if (typeof value === 'string') {
      const encoding = value.toLowerCase();
      if (encoding === 'utf8' || encoding === 'utf-8') return 'utf8';
      if (encoding === 'base64') return encoding;
    }
    throw new ReplError('Use utf8 or base64 for the file encoding.', 'TypeError');
  }
  function filePath(path) {
    if (typeof path !== 'string' || !path) throw new ReplError('Pass a relative session path.', 'TypeError');
    return path;
  }
  function booleanOptions(options, allowed) {
    if (options === undefined) return {};
    if (!options || typeof options !== 'object' || Array.isArray(options) ||
        Object.keys(options).some(k => !allowed.includes(k) || typeof options[k] !== 'boolean'))
      throw new ReplError('Unsupported file options.', 'TypeError');
    return options;
  }
  async function fileStat(op, path) {
    const result = await call(op, {path: filePath(path)});
    const stamp = Number.isFinite(result.mtimeMs) ? result.mtimeMs : 0;
    return { ...result, mtime: new Date(stamp), isFile: () => result.kind === 'file',
      isDirectory: () => result.kind === 'directory', isSymbolicLink: () => false };
  }
  const fileMethods = {
    constants: Object.freeze({ F_OK: 0, R_OK: 4, W_OK: 2, COPYFILE_EXCL: 1 }),
    stat(path) { return fileStat('fs.stat', path); },
    lstat(path) { return fileStat('fs.lstat', path); },
    async access(path, mode = 0) {
      if (![0,2,4,6].includes(mode)) throw new ReplError('Unsupported access mode.', 'TypeError');
      await call('fs.access', {path: filePath(path), mode});
    },
    async mkdir(path, options) {
      const {recursive = false} = booleanOptions(options, ['recursive']);
      return (await call('fs.mkdir', {path: filePath(path), recursive})) ?? undefined;
    },
    async copyFile(src, dest, mode = 0) {
      if (![0,1].includes(mode)) throw new ReplError('Unsupported copy mode.', 'TypeError');
      await call('fs.copyFile',{src:filePath(src), dest:filePath(dest), exclusive:mode === 1});
    },
    async rename(src,dest) { await call('fs.rename',{src:filePath(src),dest:filePath(dest)}); },
    async unlink(path) { await call('fs.unlink',{path:filePath(path)}); },
    async rm(path,options) {
      const {recursive = false,force = false} = booleanOptions(options,['recursive','force']);
      await call('fs.rm',{path:filePath(path),recursive,force});
    },
    readdir(path) { return call('fs.readdir', { path: filePath(path) }); },
    async readFile(path, options) {
      const encoding = fileEncoding(options, null);
      const data = await call('fs.readFile', { path: filePath(path) });
      if (encoding === 'base64') return data;
      const bytes = fromBase64(data, Uint8Array);
      return encoding === 'utf8' ? new TextDecoder('utf-8', { ignoreBOM: true }).decode(bytes) : bytes;
    },
    async writeFile(path, content, options) {
      const filename = filePath(path);
      const encoding = fileEncoding(options, 'utf8');
      let data;
      if (typeof content === 'string' && encoding === 'base64') {
        if (content.length > 4 * Math.ceil(maxFileBytes / 3)) throw new ReplError('File exceeds 1 MiB.', 'RangeError');
        data = content;
      } else {
        let bytes;
        if (typeof content === 'string') {
          if (content.length > maxFileBytes) throw new ReplError('File exceeds 1 MiB.', 'RangeError');
          bytes = new TextEncoder().encode(content);
        } else if (ArrayBuffer.isView(content)) {
          bytes = new Uint8Array(content.buffer, content.byteOffset, content.byteLength);
        } else {
          throw new ReplError('fs.writeFile: pass a string or a byte array.', 'TypeError');
        }
        if (bytes.byteLength > maxFileBytes) throw new ReplError('File exceeds 1 MiB.', 'RangeError');
        data = toBase64(bytes);
      }
      await call('fs.writeFile', { path: filename, data });
    },
  };
  const fsLater = later('fs');
  fixed('fs', new Proxy(fsLater, {
    get: (target, key, receiver) => Object.hasOwn(fileMethods, key) ? fileMethods[key] : Reflect.get(target, key, receiver),
  }));
  // ---------------------------------------------------------------- path, pwd, Buffer
  // Lexical, POSIX-style path helpers for logical session paths. Nothing here touches the host or
  // the operating system: the session's working folder is '.', and no result is an OS path.
  const pathText = (value, name) => {
    if (typeof value !== 'string') throw new ReplError('path.' + name + ': pass a string, not ' + (value === null ? 'null' : typeof value) + '.', 'TypeError');
    return value;
  };
  // Folds '.', '' and '..' segments; keepUp leaves leading '..' in place (relative paths).
  function foldSegments(text, keepUp) {
    const out = [];
    for (const part of text.split('/')) {
      if (part === '' || part === '.') continue;
      if (part !== '..') out.push(part);
      else if (out.length && out[out.length - 1] !== '..') out.pop();
      else if (keepUp) out.push('..');
    }
    return out;
  }
  const trimSlashes = text => { let end = text.length; while (end > 1 && text[end - 1] === '/') end--; return text.slice(0, end); };
  function pathNormalize(input) {
    const text = pathText(input, 'normalize');
    if (!text) return '.';
    const absolute = text[0] === '/';
    let result = foldSegments(text, !absolute).join('/');
    if (!result && !absolute) result = '.';
    if (result && text[text.length - 1] === '/') result += '/';
    return absolute ? '/' + result : result;
  }
  function pathJoin(...parts) {
    const joined = parts.map(part => pathText(part, 'join')).filter(part => part !== '').join('/');
    return joined ? pathNormalize(joined) : '.';
  }
  function pathResolve(...parts) {
    let resolved = '';
    let absolute = false;
    for (let i = parts.length - 1; i >= 0 && !absolute; i--) {
      const part = pathText(parts[i], 'resolve');
      if (!part) continue;
      resolved = resolved ? part + '/' + resolved : part;
      absolute = part[0] === '/';
    }
    const result = foldSegments(resolved, !absolute).join('/');
    return absolute ? '/' + result : result || '.';
  }
  function pathRelative(from, to) {
    const a = pathResolve(pathText(from, 'relative')), b = pathResolve(pathText(to, 'relative'));
    if (a === b) return '';
    const left = foldSegments(a, true), right = foldSegments(b, true);
    let common = 0;
    while (common < left.length && common < right.length && left[common] === right[common]) common++;
    const rest = left.slice(common);
    if (rest.includes('..')) throw new ReplError('path.relative: "' + from + '" climbs above the session folder, so no relative path can be computed.', 'RangeError');
    return rest.map(() => '..').concat(right.slice(common)).join('/');
  }
  function pathDirname(input) {
    const text = trimSlashes(pathText(input, 'dirname'));
    if (!text) return '.';
    if (text === '/') return '/';
    const slash = text.lastIndexOf('/');
    if (slash < 0) return '.';
    const dir = trimSlashes(text.slice(0, slash));
    return dir || '/';
  }
  function pathBasename(input, ext) {
    const text = trimSlashes(pathText(input, 'basename'));
    if (ext !== undefined) pathText(ext, 'basename');
    if (text === '/') return '';
    const base = text.slice(text.lastIndexOf('/') + 1);
    if (ext && base.endsWith(ext) && base !== ext) return base.slice(0, base.length - ext.length);
    return base;
  }
  function pathExtname(input) {
    const base = pathBasename(pathText(input, 'extname'));
    const dot = base.lastIndexOf('.');
    return dot <= 0 || base === '..' ? '' : base.slice(dot);
  }
  function pathParse(input) {
    const text = pathText(input, 'parse');
    const trimmed = trimSlashes(text);
    const root = text[0] === '/' ? '/' : '';
    const base = pathBasename(text);
    const ext = pathExtname(text);
    let dir = '';
    if (trimmed === '/' || !trimmed) dir = root;
    else {
      const slash = trimmed.lastIndexOf('/');
      dir = slash < 0 ? '' : slash === 0 ? '/' : trimSlashes(trimmed.slice(0, slash));
    }
    return { root, dir, base, ext, name: ext ? base.slice(0, base.length - ext.length) : base };
  }
  function pathFormat(object) {
    if (object === null || typeof object !== 'object') throw new ReplError('path.format: pass an object with dir, root, base, name or ext.', 'TypeError');
    const field = key => (object[key] == null ? '' : pathText(object[key], 'format'));
    const dir = field('dir') || field('root');
    let ext = field('ext');
    if (ext && ext[0] !== '.') ext = '.' + ext;
    const base = field('base') || field('name') + ext;
    if (!dir) return base;
    return dir === field('root') ? dir + base : dir + '/' + base;
  }
  const pathApi = Object.freeze({
    sep: '/', delimiter: ':',
    normalize: pathNormalize, join: pathJoin, resolve: pathResolve, relative: pathRelative,
    dirname: pathDirname, basename: pathBasename, extname: pathExtname,
    parse: pathParse, format: pathFormat,
    isAbsolute: input => pathText(input, 'isAbsolute')[0] === '/',
  });
  fixed('path', pathApi);
  fixed('pwd', () => '.');

  // Buffer: a Uint8Array with Node's common constructors and encodings, capped at the session file size.
  const BUFFER_ENCODINGS = { utf8: 'utf8', 'utf-8': 'utf8', base64: 'base64', base64url: 'base64url', hex: 'hex', latin1: 'latin1', binary: 'latin1', ascii: 'ascii' };
  function bufferEncoding(value) {
    if (value === undefined || value === null) return 'utf8';
    const found = typeof value === 'string' ? BUFFER_ENCODINGS[value.toLowerCase()] : undefined;
    if (!found) throw new ReplError('Unknown encoding: ' + String(value), 'TypeError');
    return found;
  }
  const bufferTooBig = () => new ReplError('Buffer exceeds the 1 MiB session limit.', 'RangeError');
  const HEX_PAIRS = Array.from({ length: 256 }, (_, i) => i.toString(16).padStart(2, '0'));
  const B64_INDEX = new Int8Array(128).fill(-1);
  'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/'.split('').forEach((ch, i) => { B64_INDEX[ch.charCodeAt(0)] = i; });
  B64_INDEX[45] = 62; B64_INDEX[95] = 63;
  function bytesToBase64(view) {                  // never the image cache: a Buffer can change after encoding
    let binary = '';
    for (let i = 0; i < view.length; i += 0x8000) binary += String.fromCharCode.apply(null, view.subarray(i, i + 0x8000));
    return N.btoa(binary);
  }
  function bytesFromString(text, encoding) {
    let bytes;
    if (encoding === 'utf8') {
      if (text.length > maxFileBytes * 3) throw bufferTooBig();
      bytes = new TextEncoder().encode(text);
    } else if (encoding === 'hex') {
      const count = text.length >> 1;
      if (count > maxFileBytes) throw bufferTooBig();
      const out = [];
      for (let i = 0; i < count; i++) {
        const pair = text.slice(2 * i, 2 * i + 2);
        if (!/^[0-9a-fA-F]{2}$/.test(pair)) break;
        out.push(parseInt(pair, 16));
      }
      bytes = Uint8Array.from(out);
    } else if (encoding === 'base64' || encoding === 'base64url') {
      const values = [];
      for (let i = 0; i < text.length; i++) {
        const code = text.charCodeAt(i);
        if (code === 61) break;
        const value = code < 128 ? B64_INDEX[code] : -1;
        if (value >= 0) values.push(value);
      }
      if (values.length % 4 === 1) values.pop();
      const size = Math.floor(values.length * 3 / 4);
      if (size > maxFileBytes) throw bufferTooBig();
      bytes = new Uint8Array(size);
      for (let i = 0, o = 0; i < values.length; i += 4) {
        const n = (values[i] << 18) | ((values[i + 1] || 0) << 12) | ((values[i + 2] || 0) << 6) | (values[i + 3] || 0);
        if (o < size) bytes[o++] = (n >> 16) & 255;
        if (o < size) bytes[o++] = (n >> 8) & 255;
        if (o < size) bytes[o++] = n & 255;
      }
    } else {
      if (text.length > maxFileBytes) throw bufferTooBig();
      bytes = new Uint8Array(text.length);
      for (let i = 0; i < text.length; i++) bytes[i] = text.charCodeAt(i) & (encoding === 'ascii' ? 127 : 255);
    }
    if (bytes.length > maxFileBytes) throw bufferTooBig();
    return bytes;
  }
  const byteView = view => new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
  class Buffer extends Uint8Array {
    constructor(...args) {
      if (typeof args[0] === 'number' && !(args[0] >= 0 && args[0] <= maxFileBytes)) throw bufferTooBig();
      super(...args);
      if (this.length > maxFileBytes) throw bufferTooBig();
    }
    static from(value, a, b) {
      if (typeof value === 'string') { const bytes = bytesFromString(value, bufferEncoding(a)); return new Buffer(bytes.buffer, bytes.byteOffset, bytes.length); }
      if (value instanceof ArrayBuffer || (typeof SharedArrayBuffer === 'function' && value instanceof SharedArrayBuffer)) {
        const offset = a === undefined ? 0 : Number(a) || 0;
        const length = b === undefined ? value.byteLength - offset : Number(b) || 0;
        if (offset < 0 || length < 0 || offset + length > value.byteLength) throw new ReplError('Buffer.from: offset or length is outside the ArrayBuffer.', 'RangeError');
        return new Buffer(value, offset, length);        // shares memory, as Node does
      }
      let list;
      if (value instanceof Uint8Array || value instanceof DataView) list = byteView(value);
      else if (ArrayBuffer.isView(value)) list = value;
      else if (Array.isArray(value)) list = value;
      else if (value && value.type === 'Buffer' && Array.isArray(value.data)) list = value.data;
      else if (value && typeof value === 'object' && typeof value.length === 'number' && value.length >= 0) list = Array.from(value);
      else throw new ReplError('Buffer.from: pass a string, an array of bytes, an ArrayBuffer or a typed array.', 'TypeError');
      if (list.length > maxFileBytes) throw bufferTooBig();
      const out = new Buffer(list.length);
      for (let i = 0; i < list.length; i++) out[i] = Number(list[i]) & 255;
      return out;
    }
    static alloc(size, fill, encoding) {
      if (typeof size !== 'number' || !(size >= 0)) throw new ReplError('Buffer.alloc: size must be a non-negative number.', 'TypeError');
      const out = new Buffer(Math.floor(size));
      if (fill !== undefined && fill !== 0) out.fill(fill, 0, out.length, encoding);
      return out;
    }
    static allocUnsafe(size) { return Buffer.alloc(size); }
    static isBuffer(value) { return value instanceof Buffer; }
    static isEncoding(value) { return typeof value === 'string' && Object.hasOwn(BUFFER_ENCODINGS, value.toLowerCase()); }
    static byteLength(value, encoding) {
      if (typeof value === 'string') return bytesFromString(value, bufferEncoding(encoding)).length;
      if (ArrayBuffer.isView(value) || value instanceof ArrayBuffer) return value.byteLength;
      throw new ReplError('Buffer.byteLength: pass a string, ArrayBuffer or typed array.', 'TypeError');
    }
    static concat(list, totalLength) {
      if (!Array.isArray(list)) throw new ReplError('Buffer.concat: pass an array of Buffers or Uint8Arrays.', 'TypeError');
      let total = 0;
      for (const item of list) {
        if (!(item instanceof Uint8Array)) throw new ReplError('Buffer.concat: every item must be a Buffer or Uint8Array.', 'TypeError');
        total += item.length;
      }
      if (totalLength !== undefined) total = Math.max(0, Math.floor(Number(totalLength) || 0));
      if (total > maxFileBytes) throw bufferTooBig();
      const out = new Buffer(total);
      let offset = 0;
      for (const item of list) {
        if (offset >= total) break;
        const part = byteView(item).subarray(0, total - offset);
        out.set(part, offset);
        offset += part.length;
      }
      return out;
    }
    static compare(a, b) {
      if (!(a instanceof Uint8Array) || !(b instanceof Uint8Array)) throw new ReplError('Buffer.compare: pass two Buffers or Uint8Arrays.', 'TypeError');
      const n = Math.min(a.length, b.length);
      for (let i = 0; i < n; i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
      return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
    }
    toString(encoding, start, end) {
      const kind = bufferEncoding(encoding);
      const from = Math.min(Math.max(Math.floor(Number(start)) || 0, 0), this.length);
      const to = end === undefined ? this.length : Math.min(Math.max(Math.floor(Number(end)) || 0, from), this.length);
      const view = new Uint8Array(this.buffer, this.byteOffset + from, to - from);
      if (kind === 'utf8') return new TextDecoder('utf-8', { ignoreBOM: true }).decode(view);
      if (kind === 'base64') return bytesToBase64(view);
      if (kind === 'base64url') return bytesToBase64(view).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
      let text = '';
      if (kind === 'hex') for (let i = 0; i < view.length; i++) text += HEX_PAIRS[view[i]];
      else for (let i = 0; i < view.length; i++) text += String.fromCharCode(kind === 'ascii' ? view[i] & 127 : view[i]);
      return text;
    }
    toJSON() { return { type: 'Buffer', data: Array.from(this) }; }
    equals(other) {
      if (!(other instanceof Uint8Array)) throw new ReplError('Buffer.equals: pass a Buffer or Uint8Array.', 'TypeError');
      return Buffer.compare(this, other) === 0;
    }
    compare(other) { return Buffer.compare(this, other); }
    slice(start, end) { return this.subarray(start, end); }   // a view on the same bytes, as in Node
    fill(value, start, end, encoding) {
      if (typeof start === 'string') { encoding = start; start = 0; end = this.length; }
      const from = start === undefined ? 0 : start, to = end === undefined ? this.length : end;
      if (typeof value === 'string' || value instanceof Uint8Array) {
        const pattern = typeof value === 'string' ? bytesFromString(value, bufferEncoding(encoding)) : value.slice();
        const lo = Math.max(0, Math.min(this.length, from)), hi = Math.max(lo, Math.min(this.length, to));
        for (let i = lo, j = 0; i < hi; i++, j++) this[i] = pattern.length ? pattern[j % pattern.length] : 0;
        return this;
      }
      return super.fill(Number(value) & 255, from, to);
    }
    copy(target, targetStart = 0, sourceStart = 0, sourceEnd = this.length) {
      if (!(target instanceof Uint8Array)) throw new ReplError('Buffer.copy: pass a Buffer or Uint8Array target.', 'TypeError');
      const s = Math.max(0, Math.min(this.length, sourceStart)), e = Math.max(s, Math.min(this.length, sourceEnd));
      const t = Math.max(0, Math.min(target.length, targetStart));
      const part = byteView(this).subarray(s, Math.min(e, s + target.length - t));
      byteView(target).set(part, t);
      return part.length;
    }
    [INSPECT]() {
      const shown = Array.from(this.subarray(0, 50), byte => HEX_PAIRS[byte]).join(' ');
      return '<Buffer' + (shown ? ' ' + shown : '') + (this.length > 50 ? ' ... ' + (this.length - 50) + ' more bytes' : '') + '>';
    }
  }
  fixed('Buffer', Buffer);
  fixed('installPageScript', async function installPageScript(skill, script, tab = current) {
    if (!running || !tab || !tabList.includes(tab) || tab._closed) throw new ReplError('Select an open session tab first.', 'TypeError');
    if (typeof skill !== 'string' || !skill || typeof script !== 'string' || !script) {
      throw new ReplError('Pass the skill name and its declared page script name.', 'TypeError');
    }
    const args = { t: tab.targetId, skill, script };
    const token = await call('skill.installPageScript', args);
    return async function readPage(options = {}) {
      if (!options || typeof options !== 'object' || Array.isArray(options) ||
          Object.keys(options).some(key => key !== 'index' || script !== 'table-data')) {
        throw new ReplError('Unsupported page script options.', 'TypeError');
      }
      const index = options.index ?? 0;
      if (!Number.isInteger(index) || index < 0 || index >= 64) throw new ReplError('Table index must be between 0 and 63.', 'RangeError');
      return call('skill.readPageScript', { ...args, token, index });
    };
  });

  fixed('__naruReply', onReply);
  fixed('__naruEvent', onEvent);
  fixed('__naruBeginRun', beginRun);
  fixed('__naruEndRun', endRun);
  fixed('__naruFormatError', formatError);
  fixed('__naruPrelude', Object.freeze({
    v: VERSION,
    // For tests and the host's own checks; model code has no use for these.
    internals: Object.freeze({ inspect, formatPrintValue, parseSelector, keySequence, functionSource, diffTrees, capTree, shortUrl, normalizeUrl, formatError }),
  }));
  return 'installed';
})();
//# sourceURL=naru-prelude.js
