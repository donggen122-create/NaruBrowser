'use strict';
// A deliberately small DOM for the CEF extension pages. innerHTML is a throwing sink so any
// unsafe rendering fails immediately.
const assert = require('node:assert/strict');

class Element {
  constructor(tag, doc) {
    this.tagName = tag.toUpperCase(); this.doc = doc; this.children = []; this.parent = null;
    this.attributes = {}; this.listeners = {}; this.className = ''; this.textContent = '';
    this.value = ''; this.disabled = false; this.hidden = false;
    this.style = { setProperty(k, v) { this[k] = v; }, removeProperty(k) { delete this[k]; } }; this.scrollTop = 0; this.scrollHeight = 0; this.clientHeight = 0;
  }
  set innerHTML(_) { throw new Error('HTML injection sink used'); }
  get innerHTML() { throw new Error('HTML injection sink used'); }
  appendChild(node) { if (node.parent) node.parent.removeChild(node); this.children.push(node); node.parent = this; return node; }
  removeChild(node) { const i = this.children.indexOf(node); assert.notEqual(i, -1); this.children.splice(i, 1); node.parent = null; return node; }
  insertBefore(node, ref) {
    if (node.parent) node.parent.removeChild(node);
    const i = ref === null ? this.children.length : this.children.indexOf(ref);
    assert.notEqual(i, -1);
    this.children.splice(i, 0, node); node.parent = this; return node;
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return name in this.attributes ? this.attributes[name] : null; }
  addEventListener(name, fn) { (this.listeners[name] ||= []).push(fn); }
  removeAttribute(name) { delete this.attributes[name]; }
  get parentNode() { return this.parent; }
  contains(node) { for (let cur = node; cur; cur = cur.parent) if (cur === this) return true; return false; }
  focus() { this.doc.activeElement = this; }
  scrollIntoView(options) { this.scrolledIntoView = (this.scrolledIntoView || 0) + 1; this.scrollOptions = options; }
  setSelectionRange(start, end) { this.selection = [start, end]; }
  // Runs handlers and awaits any promise they return so tests can follow async flows.
  async fire(name, extra = {}) {
    const event = { preventDefault() { this.prevented = true; }, ...extra };
    for (const fn of this.listeners[name] || []) await fn(event);
    return event;
  }
  click() { return this.fire('click'); }
}

function makeDoc() {
  const doc = {
    activeElement: null,
    app: null,
    createElement: (tag) => new Element(tag, doc),
    createElementNS: (ns, tag) => { const el = new Element(tag, doc); el.tagName = tag; el.namespaceURI = ns; return el; },
    createTextNode: (value) => { const node = new Element('#text', doc); node.tagName = '#TEXT'; node.textContent = String(value); return node; },
    getElementById(id) { assert.equal(id, 'app'); return doc.app; },
    // The page's selection, as a test sets it: doc.setSelection({ anchor, focus, text, rect }) (anchor and focus are nodes);
    // doc.setSelection(null) clears it. It has what a browser's Selection has that the pages read.
    selected: null,
    getSelection() {
      const s = doc.selected;
      return {
        rangeCount: s ? 1 : 0, isCollapsed: !s, anchorNode: s ? s.anchor : null, focusNode: s ? s.focus : null,
        toString: () => (s ? s.text : ''),
        getRangeAt: () => ({ getBoundingClientRect: () => s.rect || { left: 10, top: 10, right: 60, bottom: 24 } }),
        removeAllRanges() { doc.selected = null; },
      };
    },
    setSelection(selected) { doc.selected = selected; },
    listeners: {},
    addEventListener(name, fn) { (doc.listeners[name] ||= []).push(fn); },
    async fire(name, event = {}) { for (const fn of doc.listeners[name] || []) await fn(event); },
  };
  doc.app = new Element('div', doc);
  // Outside the app root, as in a browser: what a page floats over its content (menus, popovers) goes here.
  doc.body = new Element('body', doc);
  return doc;
}

function walk(el, visit) { visit(el); for (const child of el.children) walk(child, visit); }
function all(root, pred) { const out = []; walk(root, (el) => { if (pred(el)) out.push(el); }); return out; }
function byRole(root, role) { return all(root, (el) => el.attributes['data-role'] === role); }
function one(root, role) { const found = byRole(root, role); assert.equal(found.length, 1, `expected one [data-role=${role}], found ${found.length}`); return found[0]; }
function text(el) { return [el.textContent, ...el.children.map(text)].filter(Boolean).join('\n'); }
function tags(root) { return all(root, () => true).map((el) => el.tagName); }

// Stand-in for naruApi: records commands, lets tests push states and flip connectivity.
function fakeApi(reply = () => ({ ok: true, revision: 1 })) {
  const subscribers = new Set();
  const api = { commands: [], onState: null, onConn: null, unsubscribed: false, subscribers };
  api.command = async (cmd) => { api.commands.push(cmd); return reply(cmd); };
  function updateCallbacks() {
    const active = [...subscribers];
    api.onState = active.at(-1)?.onState ?? null;
    api.onConn = active.findLast(({ onConn }) => typeof onConn === 'function')?.onConn ?? null;
  }
  api.subscribe = (onState, onConn) => {
    const subscriber = { onState, onConn };
    subscribers.add(subscriber);
    updateCallbacks();
    return () => {
      if (!subscribers.delete(subscriber)) return;
      api.unsubscribed = true;
      updateCallbacks();
    };
  };
  api.push = (ai, revision = 1) => {
    for (const subscriber of [...subscribers]) {
      if (!subscribers.has(subscriber)) continue;
      const { onState, onConn } = subscriber;
      if (typeof onConn === 'function') onConn(true);
      if (subscribers.has(subscriber)) onState({ ok: true, revision, ai });
    }
  };
  return api;
}

function fakeChrome({ tabId = 7 } = {}) {
  const log = { updated: [], created: [], searched: [], panels: [], messages: [], windows: [], queries: [] };
  const chrome = {
    log,
    openTabs: [],
    runtime: { getURL: (p) => `chrome-extension://naru/${p}`, sendMessage: async (m) => { log.messages.push(m); if (["naru:memory-source-open", "naru:search-match-open"].includes(m.type)) return { sourceTab: m.tab_id }; } },
    tabs: {
      getCurrent: async () => ({ id: tabId }),
      update: async (id, props) => { log.updated.push([id, props]); },
      create: async (props) => { log.created.push(props); },
      query: async (q) => { log.queries.push(q); return chrome.openTabs.filter((t) => t.url === q.url); },
    },
    search: { query: async (q) => { log.searched.push(q); } },
    windows: { getCurrent: async () => ({ id: 1 }), update: async (id, props) => { log.windows.push([id, props]); } },
    sidePanel: { open: async (o) => { log.panels.push(o); } },
  };
  return chrome;
}

function fakeWin() {
  const timers = []; let id = 0;
  const win = {
    location: { href: '', hash: '' },
    timers, listeners: {},
    addEventListener(name, fn) { (win.listeners[name] ||= []).push(fn); },
    // Sets the address fragment the way the browser does (with the #) and tells the listeners.
    async setHash(value) { win.location.hash = value ? '#' + value : ''; for (const fn of win.listeners.hashchange || []) await fn({}); },
    opened: [], popups: [], openReturns: undefined,
    open(url, target, features) { win.opened.push({ url, target, features }); if (win.openReturns !== undefined) return win.openReturns; const popup = { closed: false, close() { popup.closed = true; popup.closeCalled = true; } }; win.popups.push(popup); return popup; },
    setTimeout(fn) { timers.push({ id: ++id, fn }); return id; },
    clearTimeout(t) { const i = timers.findIndex((x) => x.id === t); if (i >= 0) timers.splice(i, 1); },
    runTimers() { const due = timers.splice(0); due.forEach((t) => t.fn()); },
  };
  return win;
}

const settingsOrigin = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok';

function mountSettings({ hash = '', search = '', api = fakeApi(), chrome = fakeChrome(), privateTab = false,
  origin = settingsOrigin, crypto, storage = new Map() } = {}) {
  const doc = makeDoc();
  const win = fakeWin();
  const removeListener = (target) => (type, fn) => {
    target.listeners[type] = target.listeners[type]?.filter((listener) => listener !== fn) || [];
  };
  win.removeEventListener = removeListener(win);
  doc.getElementById = (id) => id === 'app' ? doc.app : all(doc.app, (node) => node.getAttribute('id') === id)[0] || null;
  const createElement = doc.createElement;
  doc.createElement = (tag) => {
    const element = createElement(tag);
    element.getBoundingClientRect = () => ({ top: 0 });
    element.removeEventListener = removeListener(element);
    element.classList = { toggle(name, on) {
      const classes = element.className.split(' ').filter((item) => item !== name);
      if (on) classes.push(name);
      element.className = classes.join(' ');
    } };
    element.querySelector = (sel) => {
      if (sel !== '[data-settings-row="clear-browsing-data"] button') return null;
      const [row] = all(element, (node) => node.getAttribute('data-settings-row') === 'clear-browsing-data');
      return row ? all(row, (node) => node.tagName === 'BUTTON')[0] ?? null : null;
    };
    return element;
  };
  const fire = async (name, event = {}) => {
    for (const fn of [...(win.listeners[name] || [])]) await fn(event);
  };
  const assigned = [];
  const replaced = [];
  win.localStorage = win.sessionStorage = { getItem: (key) => storage.get(key) ?? null,
    setItem: (key, value) => storage.set(key, value), removeItem: (key) => storage.delete(key) };
  win.top = win;
  win.crypto = crypto;
  win.location = { pathname: '/settings.html', origin, hash, search,
    replace: (href) => assigned.push(['replace', href]), assign: (href) => assigned.push(['assign', href]) };
  const entries = [{ url: new URL('/settings.html' + search + hash, origin), state: null }];
  let index = 0;
  function apply() {
    const { url, state } = entries[index];
    Object.assign(win.location, { hash: url.hash, search: url.search, href: url.href });
    win.history.state = state;
  }
  win.history = {
    state: null,
    pushState(state, _unused, path) {
      entries.splice(++index, Infinity, { url: new URL(path, entries[index - 1].url), state });
      apply();
    },
    replaceState(state, _unused, path) {
      replaced.push(path);
      entries[index] = { url: new URL(path, entries[index].url), state };
      apply();
    },
    async move(delta) { index += delta; apply(); await fire('popstate'); await fire('hashchange'); },
  };
  apply();
  chrome.tabs.getCurrent = async () => ({ id: 7, windowId: 5, incognito: privateTab, url: win.location.href });
  const P = require('../../cef-host/extension/pages.js');
  const page = P.PAGES.settings({ doc, win, chrome, api });
  return { doc, root: doc.app, api, chrome, win, page, fire, assigned, replaced };
}

function sampleAi(over = {}) {
  return {
    provider: 'openai-codex', model: 'gpt-x',
    providers: [
      { provider: 'openai-codex', available: true, connected: true, account: 'me@example.com', detail: '' },
      { provider: 'claude-code', available: true, connected: false, account: null, detail: '' },
    ],
    models: [{ id: 'gpt-x', name: 'GPT X' }, { id: 'gpt-y', name: 'GPT Y' }],
    login_url: null, login_busy: false, running: false,
    messages: [
      { id: 'm1', role: 'user', text: '안녕', status: 'complete', author: null },
      { id: 'm2', role: 'assistant', text: '반가워요', status: 'complete', author: { provider: 'openai-codex', model: 'gpt-x' } },
    ],
    error: '',
    workspace: {
      ready: true, error: '', active_id: 'c1', project_id: 'p1', query: '',
      projects: [{ id: 'p1', name: '연구', instructions: '간결하게' }],
      conversations: [
        { id: 'c1', title: '첫 대화', project_id: 'p1', provider: 'openai-codex', model: 'gpt-x', archived: false, updated_at: 2 },
        { id: 'c2', title: '둘째', project_id: null, provider: 'claude-code', model: 'm', archived: false, updated_at: 1 },
        { id: 'c3', title: '보관된 것', project_id: null, provider: 'openai-codex', model: 'm', archived: true, updated_at: 0 },
      ],
    },
    agent: { available: false },
    ...over,
  };
}

module.exports = { Element, makeDoc, byRole, one, all, text, tags, fakeApi, fakeChrome, fakeWin, mountSettings, sampleAi };
