'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { makeCommand, normalizePayload, isStartUrl, filterTabs, planMove, install } = require('../ui/shell.js');
const { makeFeatureCommand, normalizeFeatures, formatBytes, installFeatures } = require('../ui/features.js');

// A deliberately small DOM: innerHTML is forbidden so unsafe rendering fails immediately.
class Element {
  constructor(tag, doc) { this.tagName = tag; this.doc = doc; this.children = []; this.attributes = {}; this.listeners = {}; this.className = ''; this.style = {}; this.textContent = ''; this.value = ''; this.hidden = false; this.disabled = false; }
  set innerHTML(_) { throw new Error('HTML injection sink used'); }
  get classList() { return { toggle: (name, enabled) => { const classes = new Set(this.className.split(' ').filter(Boolean)); enabled ? classes.add(name) : classes.delete(name); this.className = [...classes].join(' '); } }; }
  appendChild(node) { if (node.parent) node.parent.removeChild(node); this.children.push(node); node.parent = this; return node; }
  contains(node) { return node === this || this.children.some(child => child.contains(node)); }
  removeChild(node) { const index = this.children.indexOf(node); assert.notEqual(index, -1); this.children.splice(index, 1); node.parent = null; if (node.contains(this.doc.activeElement)) this.doc.activeElement = null; return node; }
  insertBefore(node, reference) { if (node.parent) node.parent.removeChild(node); const index = reference === null ? this.children.length : this.children.indexOf(reference); assert.notEqual(index, -1); this.children.splice(index, 0, node); node.parent = this; return node; }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  removeAttribute(name) { delete this.attributes[name]; }
  addEventListener(name, listener) { (this.listeners[name] ||= []).push(listener); }
  fire(name, extra = {}) { const event = { preventDefault() { this.prevented = true; }, ...extra }; for (const handler of this.listeners[name] || []) handler(event); return event; }
  focus() { this.doc.activeElement = this; }
  blur() { if (this.doc.activeElement === this) this.doc.activeElement = null; }
  select() { this.selected = true; }
}
function setup(connected = true, viewport = null, winExtra = null) {
  const nodes = new Map();
  const doc = { activeElement: null, listeners: {}, getElementById(id) { if (!nodes.has(id)) nodes.set(id, new Element('div', doc)); return nodes.get(id); }, createElement(tag) { return new Element(tag, doc); }, createElementNS(_, tag) { return new Element(tag, doc); }, querySelector() { return this.getElementById('toolbar'); }, addEventListener(name, listener) { (this.listeners[name] ||= []).push(listener); }, fire(name, extra) { const event = { preventDefault() { this.prevented = true; }, ...extra }; for (const listener of this.listeners[name] || []) listener(event); return event; } };
  const messages = [], layouts = [];
  // shell_layout reports popup geometry to the host; tests that are not about it ignore it.
  const win = connected ? { ipc: { postMessage(message) { const command = JSON.parse(message); (command.type === 'shell_layout' ? layouts : messages).push(command); } } } : {};
  if (viewport) win.matchMedia = () => viewport;
  if (winExtra) Object.assign(win, winExtra);
  const ui = install(win, doc);
  return { nodes, doc, win, ui, messages, layouts, node: id => doc.getElementById(id) };
}
function payload(extra = {}) { return { state: { tabs: [{ id: 7, title: '예제', url: 'https://example.com/', pinned: false }], active_id: 7, bookmarks: [] }, can_back: true, can_forward: false, loading: false, ...extra }; }
function setupFeatures(connected = true) { const app = setup(connected); app.featureUI = installFeatures(app.win, app.doc); return app; }
function featurePayload(extra = {}) { return { panel: 'ai', ai: { provider: 'openai-codex', model: 'test-model', providers: [{ provider: 'openai-codex', available: true, connected: true, account: '사용자', detail: '' }, { provider: 'claude-code', available: true, connected: false, account: null, detail: '' }], models: [{ id: 'test-model', name: '시험 모델' }], login_url: null, login_busy: false, running: false, messages: [], context: null, error: '' }, extensions: [], extension_preview: null, extension_busy: false, extension_error: '', downloads: [], download_folder: 'C:\\Naru\\downloads', ...extra }; }
function workspacePayload() {
  const data = featurePayload();
  data.ai.workspace = {
    ready: true, error: '', active_id: 'active', project_id: 'project', query: '',
    projects: [{ id: 'project', name: '<img src=x>', instructions: '<script>프로젝트 지침</script>' }],
    conversations: [
      { id: 'active', title: '<img src=x onerror=alert(1)>', project_id: 'project', provider: 'openai-codex', model: 'test-model', archived: false, updated_at: 2 },
      { id: 'archived', title: '이전 대화', project_id: null, provider: 'claude-code', model: 'test-model', archived: true, updated_at: 1 }
    ]
  };
  data.ai.messages = [{ role: 'user', text: '저장된 질문', status: 'complete' }];
  return data;
}
function navigationPayload(tool = 'navigate') {
  const data = workspacePayload();
  const approval = {
    run_id: '10000000-0000-4000-8000-000000000001',
    call_id: '20000000-0000-4000-8000-000000000001',
    approval_id: '30000000-0000-4000-8000-000000000001',
    tool,
    current_url: tool === 'navigate' ? 'https://old.example/?q=<old>' : null,
    target_title: tool === 'navigate' ? '<img src=x onerror=alert(1)>' : null,
    destination_url: 'https://target.example:8443/path?q=<script>',
    expires_in_ms: 119200
  };
  data.ai.agent = { available: true, enabled: true, mode: 'navigate', running: true, run_id: approval.run_id, approval };
  return data;
}

test('commands serialize only the agreed IPC fields and reject invalid tab ids', () => {
  assert.deepEqual(makeCommand('navigate', { input: '  나루 브라우저  ', type: 'evil', unwanted: true }), { type: 'navigate', input: '나루 브라우저' });
  assert.deepEqual(makeCommand('activate', { id: 8, script: '<script>' }), { type: 'activate', id: 8 });
  assert.deepEqual(makeCommand('close_tab', { id: 0 }), { type: 'close_tab', id: 0 });
  for (const id of [-1, 1.2, '7', Infinity]) assert.equal(makeCommand('activate', { id }), null);
  assert.equal(makeCommand('eval', { input: 'alert(1)' }), null);
  assert.equal(makeCommand('navigate', { input: '  ' }), null);
  assert.deepEqual(makeCommand('open_bookmark', { url: 'https://example.com/?q="<script>' }), { type: 'open_bookmark', url: 'https://example.com/?q="<script>' });
});

test('without the native bridge, preview is explicit and controls send nothing', () => {
  const app = setup(false);
  app.ui.render(payload());
  assert.equal(app.node('preview').hidden, false);
  assert.equal(app.node('preview-label').hidden, false);
  for (const id of ['back', 'forward', 'reload', 'home', 'bookmark', 'pin', 'new-tab', 'go', 'address']) assert.equal(app.node(id).disabled, true);
  app.node('new-tab').fire('click');
  app.doc.fire('keydown', { key: 't', ctrlKey: true });
  assert.deepEqual(app.messages, []);
  app.ui.focusAddress();
  assert.equal(app.doc.activeElement, null);
});

test('native commands do not fabricate tabs or bookmarks before Rust renders state', () => {
  const app = setup();
  assert.deepEqual(app.messages, [{ type: 'ready' }]);
  app.ui.render(payload());
  assert.equal(app.node('preview').hidden, true);
  assert.equal(app.node('back').disabled, false);
  assert.equal(app.node('forward').disabled, true);
  app.node('new-tab').fire('click');
  app.node('bookmark').fire('click');
  app.node('pin').fire('click');
  assert.deepEqual(app.messages.slice(1), [{ type: 'new_tab' }, { type: 'toggle_bookmark' }, { type: 'toggle_pin' }]);
  assert.equal(app.node('tab-count').textContent, '1');
  assert.equal(app.node('bookmarks').children.length, 0);
  assert.equal(app.node('bookmark').attributes['aria-pressed'], 'false');
  app.node('address').value = '  https://example.org/?a=<b>  ';
  const submit = app.node('address-form').fire('submit');
  assert.equal(submit.prevented, true);
  assert.deepEqual(app.messages.at(-1), { type: 'navigate', input: 'https://example.org/?a=<b>' });
});

test('untrusted page titles, URLs and notices remain text and cannot create HTML', () => {
  const app = setup();
  const hostile = '"><img src=x onerror=alert(1)><script>alert(1)</script>';
  app.ui.render({ state: { tabs: [{ id: 9, title: hostile, url: 'https://example.com/' + hostile, pinned: true }], active_id: 9, bookmarks: [{ title: hostile, url: 'https://example.com/' + hostile }] }, notice: hostile, status: hostile });
  const row = app.node('tabs').children[0];
  const tab = row.children[0];
  assert.equal(tab.children[1].textContent, hostile);
  assert.equal(tab.children[1].children.length, 0);
  assert.equal(app.node('bookmarks').children[0].children[1].textContent, hostile);
  assert.equal(app.node('notice').textContent, hostile);
  assert.equal(app.node('status').textContent, hostile);
  assert.equal(app.node('address').value, 'https://example.com/' + hostile);
  assert.equal(app.node('bookmark').attributes['aria-pressed'], 'true');
  assert.equal(app.node('pin').attributes['aria-pressed'], 'true');
  tab.fire('click');
  row.children[1].fire('click');
  app.node('bookmarks').children[0].fire('click');
  assert.deepEqual(app.messages.slice(-2), [{ type: 'activate', id: 9 }, { type: 'open_bookmark', url: 'https://example.com/' + hostile }]);
});

test('local toolbar shortcuts and address editing preserve real native state', () => {
  const app = setup();
  app.ui.render(payload());
  const focusEvent = app.doc.fire('keydown', { key: 'L', ctrlKey: true });
  assert.equal(focusEvent.prevented, true);
  assert.equal(app.doc.activeElement, app.node('address'));
  assert.equal(app.node('address').selected, true);
  app.node('address').value = 'unfinished query';
  app.ui.render(payload({ loading: true }));
  assert.equal(app.node('address').value, 'unfinished query');
  app.node('address').fire('keydown', { key: 'Escape' });
  assert.equal(app.node('address').value, 'https://example.com/');
  assert.equal(app.doc.activeElement, null);
  for (const key of ['t', 'w', 'd', 'r']) assert.equal(app.doc.fire('keydown', { key, ctrlKey: true }).prevented, true);
  assert.deepEqual(app.messages.slice(-4), [{ type: 'new_tab' }, { type: 'close_tab', id: 7 }, { type: 'toggle_bookmark' }, { type: 'reload' }]);
  assert.equal(app.doc.fire('keydown', { key: 't', ctrlKey: true, shiftKey: true }).prevented, undefined);
});

test('narrow side chat moves secondary toolbar actions to the profile menu without replacing their controls', () => {
  const viewport = { matches: true, addEventListener(_, listener) { this.onchange = listener; } };
  const app = setup(true, viewport), { node } = app;
  const ids = ['home', 'bookmark', 'feature-downloads', 'feature-extensions', 'feature-history'];
  const tools = ids.map(node), ai = node('feature-ai');
  const toolbar = node('browser-tools'), profile = node('profile-menu'), menu = node('profile-browser-tools');
  [...tools, ai].forEach(tool => toolbar.appendChild(tool));
  profile.appendChild(menu);
  profile.hidden = true;
  app.featureUI = installFeatures(app.win, app.doc);
  app.ui.render(payload());

  assert.deepEqual(toolbar.children, [...tools, ai]);
  assert.equal(menu.hidden, true);
  node('bookmark').focus();
  app.featureUI.render(featurePayload());
  assert.deepEqual(toolbar.children, [ai]);
  assert.deepEqual(menu.children, tools);
  assert.equal(menu.hidden, false);
  assert.equal(app.doc.activeElement, node('profile-toggle'));
  assert.equal(node('address').disabled, false);
  assert.equal(node('feature-close').disabled, false);

  node('profile-toggle').fire('click');
  assert.equal(profile.hidden, false);
  node('bookmark').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'toggle_bookmark' });
  node('bookmark').focus();
  viewport.matches = false;
  viewport.onchange();
  assert.deepEqual(toolbar.children, [...tools, ai]);
  assert.equal(menu.hidden, true);
  assert.equal(app.doc.activeElement, node('bookmark'));
});

test('malformed payloads reset safely and internal tabs have no bookmark action', () => {
  assert.equal(isStartUrl('naru://newtab'), true);
  assert.equal(isStartUrl('https://example.com/'), false);
  assert.deepEqual(normalizePayload(null).tabs, []);
  const app = setup();
  app.ui.render({ state: { tabs: [{ id: 'bad' }, { id: 1, url: 'naru://newtab' }], active_id: 1, bookmarks: [null, { title: 'bad' }] } });
  assert.equal(app.node('tab-count').textContent, '1');
  assert.equal(app.node('bookmark').disabled, true);
  assert.equal(app.node('address').value, '');
  app.ui.render(null);
  assert.equal(app.node('tab-count').textContent, '0');
});

test('tab search matches normalized title and URL without treating the query as code or regex', () => {
  const tabs = [{ id: 1, title: '나루 GitHub', url: 'https://github.com/naru' }, { id: 2, title: '문서', url: 'https://developer.mozilla.org/ko/' }, { id: 3, title: '<script>.*</script>', url: 'https://example.org/' }];
  assert.deepEqual(filterTabs(tabs, '  GITHUB  ').map(tab => tab.id), [1]);
  assert.deepEqual(filterTabs(tabs, 'MOZILLA').map(tab => tab.id), [2]);
  assert.deepEqual(filterTabs(tabs, '나루'.normalize('NFD')).map(tab => tab.id), [1]);
  assert.deepEqual(filterTabs(tabs, '.*').map(tab => tab.id), [3]);
  assert.deepEqual(filterTabs(tabs, '['), []);
  assert.equal(filterTabs(tabs, ' '), tabs);
});

test('local tab filtering has clear empty states, does not navigate, and survives native state updates', () => {
  const app = setup();
  const state = { tabs: [{ id: 7, title: '예제', url: 'https://example.com/', pinned: false }, { id: 8, title: 'GitHub', url: 'https://github.com/', pinned: true }], active_id: 7, bookmarks: [] };
  app.ui.render(payload({ state }));
  const filter = app.node('tab-filter');
  filter.focus();
  filter.value = 'EXAMPLE';
  filter.fire('input');
  assert.equal(app.doc.activeElement, filter);
  assert.equal(app.node('tabs').children[0].hidden, true);
  assert.equal(app.node('tabs').children[1].hidden, false);
  assert.equal(app.node('filter-status').textContent, '1개 표시 · 전체 2개');
  assert.equal(app.node('clear-filter').hidden, false);
  assert.equal(app.node('filter-empty').hidden, true);
  app.ui.render(payload({ state, loading: true }));
  assert.equal(filter.value, 'EXAMPLE');
  assert.equal(app.doc.activeElement, filter);
  assert.equal(app.node('tabs').children[1].hidden, false);
  filter.value = '찾을 수 없는 탭';
  filter.fire('input');
  assert.equal(app.node('filter-empty').hidden, false);
  assert.equal(app.node('tabs-empty').hidden, true);
  assert.equal(app.node('tab-count').textContent, '2');
  app.node('reset-filter').fire('click');
  assert.equal(filter.value, '');
  assert.equal(app.node('filter-empty').hidden, true);
  assert.equal(app.node('filter-status').hidden, true);
  assert.equal(app.node('tabs').children.every(row => !row.hidden), true);
  filter.value = 'github';
  filter.fire('input');
  assert.equal(filter.fire('keydown', { key: 'Escape' }).prevented, true);
  assert.equal(filter.value, '');
  assert.deepEqual(app.messages, [{ type: 'ready' }]);
});

test('pinned tab close controls and local Ctrl W require unpinning first', () => {
  const app = setup();
  const state = { tabs: [{ id: 7, title: '고정한 탭', url: 'https://example.com/', pinned: true }], active_id: 7, bookmarks: [] };
  app.ui.render(payload({ state }));
  const row = app.node('tabs').children[0];
  assert.equal(row.children[1].disabled, true);
  assert.match(row.children[1].title, /고정을 해제한 뒤/);
  row.children[1].fire('click');
  assert.equal(app.doc.fire('keydown', { key: 'w', ctrlKey: true }).prevented, true);
  assert.match(app.node('notice').textContent, /고정을 해제한 뒤/);
  assert.deepEqual(app.messages, [{ type: 'ready' }]);
  app.node('pin').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'toggle_pin' });
  state.tabs[0].pinned = false;
  app.ui.render(payload({ state }));
  assert.equal(app.node('tabs').children[0], row);
  assert.equal(row.children[1].disabled, false);
  row.children[1].fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'close_tab', id: 7 });
});

test('title and loading renders reuse tab and bookmark DOM nodes and preserve focused controls', () => {
  const app = setup();
  const state = { tabs: [{ id: 7, title: '예제', url: 'https://example.com/', pinned: false }], active_id: 7, bookmarks: [{ title: '예제', url: 'https://example.com/' }] };
  app.ui.render(payload({ state }));
  const select = app.node('tabs').children[0].children[0];
  const bookmark = app.node('bookmarks').children[0];
  select.focus();
  state.tabs[0].title = '새 제목';
  app.ui.render(payload({ state, loading: true }));
  assert.equal(app.node('tabs').children[0].children[0], select);
  assert.equal(app.doc.activeElement, select);
  assert.equal(select.children[1].textContent, '새 제목');
  bookmark.focus();
  state.bookmarks[0].title = '북마크 이름 변경';
  app.ui.render(payload({ state }));
  assert.equal(app.node('bookmarks').children[0], bookmark);
  assert.equal(app.doc.activeElement, bookmark);
  assert.equal(bookmark.children[1].textContent, '북마크 이름 변경');
  app.ui.focusAddress();
  app.node('address').value = '아직 입력 중';
  app.ui.render(payload({ state, loading: true }));
  assert.equal(app.node('address').value, '아직 입력 중');
  assert.equal(app.doc.activeElement, app.node('address'));
});

test('embedded documents keep strict CSP, one replacement marker and no remote resources', () => {
  const uiPath = file => path.join(__dirname, '..', 'ui', file);
  const shell = fs.readFileSync(uiPath('shell.html'), 'utf8');
  const welcome = fs.readFileSync(uiPath('welcome.html'), 'utf8');
  const script = fs.readFileSync(uiPath('shell.js'), 'utf8');
  assert.equal(shell.split('/* NARU_STYLE */').length, 2);
  assert.equal(shell.split('/* NARU_SCRIPT */').length, 2);
  for (const html of [shell, welcome]) {
    assert.match(html, /default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; form-action 'none'; frame-src 'none'/);
    assert.doesNotMatch(html, /<(?:script|img|iframe)[^>]+src=|<link[^>]+href=/i);
  }
  assert.doesNotMatch(script, /\.innerHTML|insertAdjacentHTML|\beval\s*\(|\bfetch\s*\(/);
  assert.doesNotMatch(fs.readFileSync(uiPath('shell.css'), 'utf8'), /@import|url\(/);
  assert.match(welcome, /주소창에 주소 또는 검색어를 입력하세요/);
  assert.doesNotMatch(welcome, /href=["']https?:/i);
});

test('window drag sends IPC only from primary pointer on explicitly marked noninteractive toolbar space', () => {
  const app = setup();
  const toolbar = app.node('toolbar');
  const spacer = { closest: query => query === '[data-window-drag]' ? spacer : null };
  const button = { closest: query => query === '[data-window-drag]' ? spacer : button };
  const page = { closest: () => null };
  const initial = app.messages.length;
  for (const event of [
    { isTrusted: false, isPrimary: true, button: 0, target: spacer },
    { isTrusted: true, isPrimary: true, button: 0, target: button },
    { isTrusted: true, isPrimary: true, button: 0, target: page },
    { isTrusted: true, isPrimary: false, button: 0, target: spacer },
    { isTrusted: true, isPrimary: true, button: 1, target: spacer }
  ]) assert.equal(toolbar.fire('pointerdown', event).prevented, undefined);
  assert.equal(app.messages.length, initial);
  assert.equal(toolbar.fire('pointerdown', { isTrusted: true, isPrimary: true, button: 0, target: spacer }).prevented, true);
  assert.deepEqual(app.messages.at(-1), { type: 'window_drag' });
});

test('feature IPC commands retain the contract shape and reject unsupported or mistyped fields', () => {
  assert.deepEqual(makeFeatureCommand('feature_panel', { panel: null, unwanted: true }), { type: 'feature_panel', panel: null });
  assert.deepEqual(makeFeatureCommand('feature_panel', { panel: 'ai', full_page: true }), { type: 'feature_panel', panel: 'ai', full_page: true });
  assert.equal(makeFeatureCommand('feature_panel', { panel: 'ai', full_page: 'true' }), null);
  assert.deepEqual(makeFeatureCommand('ai_select', { provider: 'claude-code', model: '' }), { type: 'ai_select', provider: 'claude-code', model: '' });
  assert.deepEqual(makeFeatureCommand('ai_agent_mode', { enabled: false, mode: 'read', run_id: 'ignored' }), { type: 'ai_agent_mode', enabled: false, mode: 'read' });
  for (const data of [{ enabled: 'true', mode: 'read' }, { enabled: true }, { enabled: true, mode: 'execute' }]) {
    assert.equal(makeFeatureCommand('ai_agent_mode', data), null);
  }
  const { run_id, call_id, approval_id } = navigationPayload().ai.agent.approval;
  const decision = { run_id, call_id, approval_id, allow: false };
  assert.deepEqual(makeFeatureCommand('ai_agent_approval', { ...decision, destination_url: 'https://ignored.example/' }), { type: 'ai_agent_approval', ...decision });
  for (const field of ['run_id', 'call_id', 'approval_id', 'allow']) {
    assert.equal(makeFeatureCommand('ai_agent_approval', { ...decision, [field]: 'invalid' }), null);
  }
  assert.deepEqual(makeFeatureCommand('ai_send', { provider: 'openai-codex', model: 'model', prompt: '  질문  ', context: 'not sent by UI' }), { type: 'ai_send', provider: 'openai-codex', model: 'model', prompt: '질문' });
  assert.deepEqual(makeFeatureCommand('extension_install', { path: ' C:\\extension ' }), { type: 'extension_install', path: 'C:\\extension' });
  assert.deepEqual(makeFeatureCommand('extension_set_enabled', { id: 'ext', enabled: false }), { type: 'extension_set_enabled', id: 'ext', enabled: false });
  for (const [type, data] of [['feature_panel', { panel: 'fake' }], ['ai_connect', { provider: 'fake' }], ['ai_send', { provider: 'openai-codex', model: '', prompt: 'hi' }], ['extension_set_enabled', { id: 'ext', enabled: 'true' }], ['download_cancel', { id: '1' }], ['download_cancel', { id: -1 }], ['execute', { code: 'alert(1)' }]]) assert.equal(makeFeatureCommand(type, data), null);
  assert.equal(normalizeFeatures(null).panel, null);
});

test('feature drawers wait for host state, show accurate disconnected state and do no automatic page collection', () => {
  const app = setupFeatures();
  assert.equal(app.node('feature-drawer').hidden, true);
  assert.equal(app.node('ai-send').disabled, true);
  assert.match(app.node('ai-openai-status').textContent, /연결 상태 확인 전/);
  app.node('feature-ai').fire('click');
  assert.equal(app.node('feature-drawer').hidden, true);
  assert.deepEqual(app.messages.slice(-2), [{ type: 'feature_panel', panel: 'ai' }, { type: 'ai_status' }]);
  app.featureUI.render(featurePayload());
  assert.equal(app.node('feature-drawer').hidden, false);
  assert.equal(app.node('ai-panel').hidden, false);
  assert.equal(app.node('extensions-panel').hidden, true);
  assert.equal(app.node('feature-ai').attributes['aria-expanded'], 'true');
  assert.equal(app.messages.some(item => item.type === 'ai_read_page' || item.type === 'ai_send'), false);
  app.node('feature-close').fire('click');
  assert.equal(app.node('feature-drawer').hidden, false);
  assert.deepEqual(app.messages.at(-1), { type: 'feature_panel', panel: null });
  app.featureUI.render(featurePayload({ panel: null }));
  assert.equal(app.node('feature-drawer').hidden, true);
  const offline = setupFeatures(false);
  offline.featureUI.render(featurePayload());
  assert.equal(offline.node('feature-offline').hidden, false);
  for (const id of ['feature-ai', 'feature-extensions', 'feature-downloads', 'ai-send', 'ai-read-page', 'ai-connect', 'extension-inspect', 'downloads-open-folder']) assert.equal(offline.node(id).disabled, true);
  offline.node('ai-read-page').fire('click');
  offline.node('feature-downloads').fire('click');
  assert.deepEqual(offline.messages, []);
});

test('saved chat entries open the full conversation only after the host changes the surface', () => {
  const app = setupFeatures(), { node } = app;
  const data = workspacePayload();
  data.panel = null;
  data.ai.workspace.active_id = null;
  data.ai.workspace.project_id = null;
  data.ai.messages = [];
  app.featureUI.render(data);
  const [recent] = node('sidebar-recent-chats').children;
  const [card] = node('start-recent-chats').children;
  assert.equal(node('sidebar-recent-chats').children.length, 1);
  assert.equal(recent.attributes['data-id'], 'active');
  assert.equal(card.attributes['data-id'], 'active');
  assert.equal(card.children[1].textContent, data.ai.workspace.conversations[0].title);

  card.fire('click');
  assert.deepEqual(app.messages.slice(-2), [{ type: 'feature_panel', panel: 'ai', full_page: true }, { type: 'ai_status' }]);
  assert.equal(node('feature-drawer').hidden, true);
  assert.equal(app.messages.some(message => message.type === 'ai_select_conversation'), false);
  data.panel = 'ai';
  data.full_page = true;
  app.featureUI.render(data);
  assert.equal(node('ai-panel').hidden, false);
  assert.equal(node('feature-header').hidden, true);
  assert.deepEqual(app.messages.at(-1), { type: 'ai_select_conversation', id: 'active' });

  data.ai.workspace.active_id = 'active';
  app.featureUI.render(data);
  assert.equal(recent.attributes['aria-current'], 'page');
  data.ai.workspace.conversations.shift();
  data.ai.workspace.active_id = null;
  app.featureUI.render(data);
  const before = app.messages.length;
  recent.fire('click');
  assert.equal(app.messages.length, before);
});

test('dashboard Ask waits for the new conversation and preserves an unsent draft when disconnected', () => {
  for (const connected of [true, false]) {
    const app = setupFeatures();
    const data = workspacePayload();
    data.panel = null;
    data.ai.providers[0].connected = connected;
    app.featureUI.render(data);
    app.node('start-input').value = '  이 내용을 설명해 줘  ';
    app.node('start-ask').fire('click');
    assert.equal(app.messages.some(message => message.type === 'ai_send' || message.type === 'ai_new_conversation'), false);
    app.node('start-form').fire('submit');
    assert.equal(app.messages.at(-2).full_page, true);
    assert.equal(app.messages.some(message => message.type === 'ai_send'), false);
    data.panel = 'ai';
    data.full_page = true;
    app.featureUI.render(data);
    assert.deepEqual(app.messages.at(-1), { type: 'ai_new_conversation', project_id: null });
    app.featureUI.render(data);
    assert.equal(app.messages.some(message => message.type === 'ai_send'), false);
    data.ai.workspace.active_id = 'new';
    data.ai.workspace.project_id = null;
    data.ai.workspace.conversations.unshift({ id: 'new', title: '새 대화' });
    data.ai.messages = [];
    app.featureUI.render(data);
    assert.equal(app.node('ai-prompt').value, '이 내용을 설명해 줘');
    if (connected) {
      assert.deepEqual(app.messages.at(-1), { type: 'ai_send', provider: 'openai-codex', model: 'test-model', prompt: '이 내용을 설명해 줘' });
    } else {
      assert.equal(app.messages.some(message => message.type === 'ai_send'), false);
      assert.equal(app.node('ai-model-trigger-label').textContent, '모델 연결');
    }
  }
});

test('dashboard Ask keeps the original draft-only decision when host capabilities change before acknowledgement', () => {
  for (const initiallyUnavailable of ['disconnected', 'research-enabled']) {
    const app = setupFeatures(), { node } = app;
    const data = workspacePayload();
    data.panel = null;
    data.ai.providers[0].connected = initiallyUnavailable !== 'disconnected';
    data.ai.agent = { available: true, enabled: initiallyUnavailable === 'research-enabled', mode: 'navigate' };
    app.featureUI.render(data);
    node('start-input').value = '아직 보내지 않을 질문';
    node('start-ask').fire('click');
    node('start-form').fire('submit');

    data.ai.providers[0].connected = true;
    data.ai.agent.enabled = false;
    data.panel = 'ai';
    data.full_page = true;
    app.featureUI.render(data);
    assert.deepEqual(app.messages.at(-1), { type: 'ai_new_conversation', project_id: null });

    data.ai.workspace.active_id = 'new';
    data.ai.workspace.project_id = null;
    data.ai.messages = [];
    app.featureUI.render(data);
    assert.equal(node('ai-prompt').value, '아직 보내지 않을 질문');
    assert.equal(node('start-input').value, '');
    assert.equal(app.messages.some(message => message.type === 'ai_send'), false);
  }
});

test('a rejected panel request preserves the dashboard question and permits a retry', () => {
  const app = setupFeatures(), { node } = app;
  const data = workspacePayload();
  data.panel = null;
  const home = payload({ state: { tabs: [{ id: 7, title: '새 탭', url: 'about:blank' }], active_id: 7, bookmarks: [] } });
  app.ui.render(home);
  app.featureUI.render(data);
  node('start-input').value = '다시 열어 주세요';
  node('start-ask').fire('click');
  node('start-form').fire('submit');

  app.ui.render({ ...home, notice: '패널을 열 수 없습니다.' });
  app.featureUI.render(data);
  assert.equal(node('start-input').value, '다시 열어 주세요');
  assert.equal(node('sidebar-new-chat').disabled, false);
  assert.equal(app.messages.some(message => message.type === 'ai_send' || message.type === 'ai_new_conversation'), false);

  node('start-form').fire('submit');
  assert.equal(app.messages.filter(message => message.type === 'feature_panel').length, 2);
  assert.equal(app.doc.fire('keydown', { key: 'Escape' }).prevented, true);
  data.panel = 'ai';
  data.full_page = true;
  app.ui.render(home);
  app.featureUI.render(data);
  assert.equal(node('start-input').value, '다시 열어 주세요');
  assert.equal(app.messages.some(message => message.type === 'ai_send' || message.type === 'ai_new_conversation'), false);
});

test('model settings keep the browser sidebar and restore the chat after returning', () => {
  const app = setupFeatures(), { node } = app;
  const data = workspacePayload();
  app.featureUI.render(data);
  node('ai-model-toggle').fire('click');
  assert.equal(node('ai-model-menu').hidden, false);
  node('model-provider-openai').fire('click');
  assert.equal(node('model-controls').hidden, false);
  assert.equal(node('ai-model').value, 'test-model');
  node('ai-model-settings').fire('click');
  assert.deepEqual(app.messages.at(-2), { type: 'feature_panel', panel: 'ai', full_page: true });
  data.full_page = true;
  app.featureUI.render(data);
  assert.equal(node('settings-rail').hidden, false);
  assert.equal(node('sidebar').hidden, false);
  assert.equal(node('ai-service-settings').hidden, false);
  assert.equal(node('ai-panel').hidden, true);
  node('back').fire('click');
  assert.deepEqual(app.messages.at(-2), { type: 'feature_panel', panel: 'ai' });
  data.full_page = false;
  app.featureUI.render(data);
  assert.equal(node('settings-rail').hidden, true);
  assert.equal(node('ai-panel').hidden, false);
});

test('a tab change cannot leave a confirmed full-page browser setting without its category', () => {
  for (const [panel, title] of [['extensions', '확장 기능'], ['downloads', '다운로드'], ['history', '방문 기록']]) {
    const app = setupFeatures(), { node } = app;
    app.ui.render(payload());
    app.featureUI.render(featurePayload({ panel: null }));
    node('feature-' + panel).fire('click');
    assert.ok(app.messages.some(message => message.type === 'feature_panel' && message.panel === panel && message.full_page));

    // A single native update renders the changed active tab before the panel.
    app.ui.render(payload({ state: { tabs: [{ id: 8, title: '새 페이지', url: 'https://example.test/' }], active_id: 8 } }));
    app.featureUI.render(featurePayload({ panel, full_page: true }));
    assert.equal(node('settings-rail').hidden, false);
    assert.equal(node('settings-' + panel).attributes['aria-current'], 'page');
    assert.equal(node('settings-title').textContent, title);
    assert.equal(node('toolbar-context-title').textContent, '설정 › ' + title);
    assert.equal(node(panel + '-panel').hidden, false);
    assert.equal(node('address-form').hidden, true);

    node('back').fire('click');
    assert.deepEqual(app.messages.at(-1), { type: 'feature_panel', panel: null });
    app.featureUI.render(featurePayload({ panel: null }));
    assert.equal(node('address-form').hidden, false);
    assert.equal(node('settings-rail').hidden, true);
  }
});

test('changing a confirmed browser settings category keeps the previous chat surface', () => {
  const app = setupFeatures(), { node } = app;
  app.featureUI.render(featurePayload());
  node('profile-settings').fire('click');
  app.featureUI.render(featurePayload({ full_page: true }));
  app.featureUI.render(featurePayload({ panel: 'extensions', full_page: true }));
  assert.equal(node('settings-extensions').attributes['aria-current'], 'page');
  node('back').fire('click');
  assert.deepEqual(app.messages.at(-2), { type: 'feature_panel', panel: 'ai' });
  app.featureUI.render(featurePayload());
  assert.equal(node('ai-panel').hidden, false);
  assert.equal(node('settings-rail').hidden, true);
});

test('the current page label does not attach or enable research automatically', () => {
  const app = setupFeatures(), { node } = app;
  app.ui.render(payload());
  app.featureUI.render(workspacePayload());
  assert.equal(node('ai-current-page').hidden, false);
  assert.equal(node('ai-current-page-title').textContent, '예제');
  assert.equal(node('ai-current-page-domain').textContent, 'example.com');
  assert.match(node('ai-agent-target').textContent, /https:\/\/example\.com/);
  node('ai-current-page').fire('click');
  assert.equal(node('ai-add-menu').hidden, false);
  assert.equal(app.messages.some(message => message.type === 'ai_read_page' || message.type === 'ai_agent_mode'), false);
  node('ai-read-page').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_read_page' });
});

test('an empty start tab allows explicit tab work while reads and attachment require a loaded web page', () => {
  const app = setupFeatures(), { node } = app;
  const data = workspacePayload();
  data.ai.agent = { available: true, enabled: false, mode: 'read' };
  const home = payload({ state: { tabs: [{ id: 7, title: '새 탭', url: 'about:blank' }], active_id: 7, bookmarks: [] } });
  app.ui.render(home);
  app.featureUI.render(data);
  const toggle = node('ai-agent-mode'), access = node('ai-agent-access');
  assert.equal(toggle.disabled, true);
  assert.equal(node('ai-agent-access-label').hidden, false);
  assert.equal(access.disabled, false);
  assert.equal(access.value, '');
  assert.equal(node('ai-read-page').disabled, true);

  const before = app.messages.length;
  access.value = 'read';
  access.fire('change');
  node('ai-read-page').fire('click');
  assert.equal(app.messages.length, before);
  access.value = 'navigate';
  access.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: true, mode: 'navigate' });
  node('ai-prompt').value = '새 탭 열기';
  node('ai-form').fire('submit');
  assert.equal(app.messages.at(-1).type, 'ai_agent_mode');

  data.ai.agent = { available: true, enabled: true, mode: 'navigate' };
  app.featureUI.render(data);
  assert.equal(node('ai-send').disabled, false);
  node('ai-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_send', provider: 'openai-codex', model: 'test-model', prompt: '새 탭 열기' });

  data.ai.agent.mode = 'read';
  app.featureUI.render(data);
  assert.equal(node('ai-send').disabled, true);
  app.ui.render(payload({ loading: true }));
  assert.equal(node('ai-send').disabled, true);
  app.ui.render(payload());
  assert.equal(node('ai-send').disabled, false);
  data.ai.agent.enabled = false;
  app.featureUI.render(data);
  app.ui.render(payload({ loading: true }));
  assert.equal(node('ai-read-page').disabled, true);
  app.ui.render(payload());
  assert.equal(node('ai-read-page').disabled, false);
});

test('AI subscription login, cancellation, model selection and account release send explicit actions only', () => {
  const app = setupFeatures();
  const data = featurePayload();
  app.featureUI.render(data);
  assert.equal(app.node('ai-connect').hidden, true);
  assert.equal(app.node('ai-connect-claude').disabled, false);
  app.node('ai-connect-claude').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_connect', provider: 'claude-code' });
  data.ai.login_busy = true; data.ai.login_url = 'https://login.example.test/?code=fixture';
  app.featureUI.render(data);
  assert.equal(app.node('ai-login').hidden, false);
  assert.equal(app.node('ai-login-url').textContent, data.ai.login_url);
  assert.equal(app.node('ai-login-url').children.length, 0);
  assert.equal(app.node('ai-connect-claude').disabled, true);
  app.node('ai-cancel-login').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_cancel_login' });
  data.ai.login_busy = false; app.featureUI.render(data);
  app.node('ai-provider').value = 'claude-code'; app.node('ai-provider').fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_select', provider: 'claude-code', model: '' });
  app.node('ai-disconnect-openai').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_disconnect', provider: 'openai-codex' });
});

test('page context is previewed as text and is sent only after an explicit prompt submission', () => {
  const app = setupFeatures();
  const data = featurePayload();
  app.featureUI.render(data);
  app.node('ai-read-page').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_read_page' });
  const hostile = '<img src=x onerror=alert(1)><script>bad()</script>';
  data.ai.context = { title: hostile, url: 'https://example.com/' + hostile, text: hostile, truncated: true };
  app.featureUI.render(data);
  assert.equal(app.node('ai-context').hidden, false);
  for (const id of ['ai-context-title', 'ai-context-text']) { assert.equal(app.node(id).textContent, hostile); assert.equal(app.node(id).children.length, 0); }
  assert.equal(app.node('ai-context-truncated').hidden, false);
  assert.equal(app.messages.some(item => item.type === 'ai_send'), false);
  app.node('ai-prompt').value = '  설명해 줘  '; app.node('ai-prompt').focus(); app.node('ai-prompt').fire('input');
  assert.equal(app.node('ai-send').disabled, false);
  app.node('ai-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_send', provider: 'openai-codex', model: 'test-model', prompt: '설명해 줘' });
  assert.equal(app.node('ai-prompt').value, '  설명해 줘  ');
  assert.equal(app.node('ai-send').disabled, true);
  const previousCount = app.messages.length; app.node('ai-form').fire('submit'); assert.equal(app.messages.length, previousCount);
  data.ai.running = true; data.ai.messages = [{ role: 'user', text: '설명해 줘', status: 'complete' }, { role: 'assistant', text: hostile, status: 'streaming' }];
  app.featureUI.render(data);
  assert.equal(app.node('ai-prompt').value, '');
  const assistant = app.node('ai-messages').children[1];
  assert.equal(assistant.children[1].textContent, hostile);
  assert.equal(assistant.children[1].children.length, 0);
  data.ai.messages[1].text += ' 더'; app.featureUI.render(data);
  assert.equal(app.node('ai-messages').children[1], assistant);
  assert.equal(app.node('ai-cancel').hidden, false);
  app.node('ai-cancel').fire('click'); assert.deepEqual(app.messages.at(-1), { type: 'ai_cancel' });
  data.ai.running = false; data.ai.messages[1].status = 'cancelled'; app.featureUI.render(data);
  assert.match(assistant.children[2].textContent, /중지/);
  app.node('ai-clear-context').fire('click'); assert.deepEqual(app.messages.at(-1), { type: 'ai_clear_context' });
  app.node('ai-clear-conversation').fire('click');
  assert.equal(app.messages.at(-1).type, 'ai_clear_context');
  app.node('ai-conversation-confirm-yes').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_clear_conversation' });
});

test('current tab research waits for host mode and uses the existing send and cancel commands', () => {
  const app = setupFeatures();
  const data = workspacePayload();
  const { node } = app;
  const mode = node('ai-agent-mode');
  app.featureUI.render(data);
  assert.equal(mode.disabled, true);

  data.ai.agent = { available: true, enabled: false, running: false, run_id: null, status: '', tools: [] };
  app.featureUI.render(data);
  assert.equal(mode.disabled, false);
  assert.equal(mode.checked, false);
  assert.match(node('ai-agent-hint').textContent, /선택된 탭의 내용을 AI가 도구로 읽고/);
  node('ai-prompt').value = '  현재 탭을 요약해 줘  ';
  node('ai-prompt').fire('input');
  mode.checked = true;
  mode.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: true, mode: 'read' });
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, true);
  assert.equal(node('ai-send').textContent, '보내기');
  node('ai-form').fire('submit');
  assert.equal(app.messages.at(-1).type, 'ai_agent_mode');

  data.ai.agent.enabled = true;
  app.featureUI.render(data);
  assert.equal(mode.checked, true);
  assert.equal(node('ai-send').textContent, '조사 시작');
  assert.equal(node('ai-read-page').disabled, true);
  node('ai-read-page').fire('click');
  assert.equal(app.messages.at(-1).type, 'ai_agent_mode');
  node('ai-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_send', provider: 'openai-codex', model: 'test-model', prompt: '현재 탭을 요약해 줘' });
  assert.equal(mode.disabled, true);

  data.ai.messages.push({ role: 'user', text: '현재 탭을 요약해 줘', status: 'complete' });
  data.ai.agent.running = true;
  data.ai.agent.run_id = 'test-run';
  app.featureUI.render(data);
  assert.equal(node('ai-prompt').value, '');
  assert.equal(mode.disabled, true);
  mode.checked = false;
  mode.fire('change');
  assert.equal(mode.checked, true);
  assert.equal(app.messages.at(-1).type, 'ai_send');
  assert.equal(node('ai-cancel').textContent, '조사 중지');
  assert.equal(node('ai-cancel').disabled, false);
  node('ai-cancel').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_cancel' });

  data.ai.agent.running = false;
  data.ai.login_busy = true;
  app.featureUI.render(data);
  assert.equal(mode.disabled, true);
  data.ai.login_busy = false;
  app.featureUI.render(data);
  assert.equal(mode.disabled, false);
  node('ai-new-conversation').fire('click');
  assert.equal(mode.disabled, true);
  data.ai.workspace.active_id = 'new';
  app.featureUI.render(data);
  assert.equal(mode.disabled, false);
  mode.checked = false;
  mode.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: false, mode: 'read' });

  // An unavailable host mode clears any stale enabled flag.
  data.ai.provider = 'claude-code';
  data.ai.providers[1].connected = true;
  data.ai.agent.available = false;
  app.featureUI.render(data);
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, true);
  assert.equal(node('ai-agent-hint').textContent, '현재 탭 조사를 사용할 수 없습니다.');
  assert.equal(node('ai-send').textContent, '보내기');

  const offline = setupFeatures(false);
  data.ai.provider = 'openai-codex';
  data.ai.agent.available = true;
  offline.featureUI.render(data);
  assert.equal(offline.node('ai-agent-mode').disabled, true);
  assert.equal(offline.node('ai-agent-mode').checked, false);
  offline.node('ai-agent-mode').checked = false;
  offline.node('ai-agent-mode').fire('change');
  assert.deepEqual(offline.messages, []);
});

test('Claude research follows the host and a provider switch clears the previous mode', () => {
  const app = setupFeatures();
  const data = workspacePayload();
  const { node } = app;
  const mode = node('ai-agent-mode'), provider = node('ai-provider');
  data.ai.providers[1].connected = true;
  data.ai.agent = { available: true, enabled: true, status: '이전 조사 완료', tools: [{ name: 'list_tabs', status: 'ok' }] };
  app.featureUI.render(data);
  node('ai-prompt').value = '현재 탭을 조사해 줘';
  node('ai-prompt').fire('input');
  assert.equal(mode.checked, true);
  assert.equal(node('ai-send').disabled, false);

  provider.value = 'claude-code';
  provider.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_select', provider: 'claude-code', model: '' });
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, true);
  assert.equal(node('ai-send').disabled, true);
  node('ai-form').fire('submit');
  assert.equal(app.messages.at(-1).type, 'ai_select');

  data.ai.provider = 'claude-code';
  app.featureUI.render(data);
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, false);
  assert.equal(node('ai-send').textContent, '보내기');
  assert.equal(node('ai-agent-status').hidden, true);
  assert.equal(node('ai-agent-tools').children.length, 0);

  mode.checked = true;
  mode.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: true, mode: 'read' });
  data.ai.agent = { available: true, enabled: true };
  app.featureUI.render(data);
  assert.equal(node('ai-send').textContent, '조사 시작');
  assert.equal(node('ai-send-hint').textContent, 'Claude로 질문을 보내 현재 탭을 조사합니다.');
  assert.equal(node('ai-read-page').disabled, true);
  node('ai-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_send', provider: 'claude-code', model: 'test-model', prompt: '현재 탭을 조사해 줘' });

  data.ai.agent.running = true;
  data.ai.agent.tools = [{ name: 'inspect_tab', status: 'running' }];
  app.featureUI.render(data);
  assert.equal(mode.disabled, true);
  assert.equal(node('ai-agent-tools').children[0].textContent, '페이지 내용 읽기 · 진행 중');
  assert.equal(node('ai-cancel').textContent, '조사 중지');
  node('ai-cancel').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_cancel' });
});

test('research controls reflect connection and helper availability without blocking ordinary chat', () => {
  const app = setupFeatures();
  const data = workspacePayload();
  const { node } = app;
  const mode = node('ai-agent-mode'), claude = data.ai.providers[1];
  data.ai.provider = 'claude-code';
  data.ai.agent = { available: true, enabled: true };
  node('ai-prompt').value = '일반 질문';

  app.featureUI.render(data);
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, true);
  assert.match(node('ai-agent-hint').textContent, /서비스를 연결하세요/);
  assert.equal(node('ai-send').disabled, true);
  const commandsBefore = app.messages.length;
  mode.checked = true;
  mode.fire('change');
  assert.equal(app.messages.length, commandsBefore);

  claude.connected = true;
  claude.available = false;
  app.featureUI.render(data);
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, true);
  assert.equal(node('ai-agent-hint').textContent, '현재 탭 조사를 사용할 수 없습니다.');

  claude.available = true;
  data.ai.agent.available = false;
  app.featureUI.render(data);
  assert.equal(mode.checked, false);
  assert.equal(mode.disabled, true);
  assert.equal(node('ai-send').disabled, false);
  assert.equal(node('ai-send').textContent, '보내기');
});

test('tab work requires an explicit mode selection and waits for the host to acknowledge it', () => {
  const app = setupFeatures();
  const data = workspacePayload();
  const { node } = app;
  const access = node('ai-agent-access'), toggle = node('ai-agent-mode');
  data.ai.providers[1].connected = true;
  data.ai.agent = { available: true, enabled: true };
  app.featureUI.render(data);
  node('ai-prompt').value = '탭을 열어 줘';
  node('ai-prompt').fire('input');
  assert.equal(access.value, 'read');
  assert.equal(access.disabled, false);

  access.value = 'navigate';
  access.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: true, mode: 'navigate' });
  app.featureUI.render(data); // A render for an unrelated event still contains the old mode.
  assert.equal(access.value, 'read');
  for (const id of ['ai-agent-access', 'ai-agent-mode', 'ai-provider', 'ai-model', 'ai-send']) assert.equal(node(id).disabled, true);
  node('ai-form').fire('submit');
  node('ai-provider').value = 'claude-code';
  node('ai-provider').fire('change');
  assert.equal(app.messages.at(-1).type, 'ai_agent_mode');

  data.ai.agent.mode = 'navigate';
  app.featureUI.render(data);
  assert.equal(access.value, 'navigate');
  assert.equal(node('ai-send').textContent, '탭 작업 시작');
  assert.equal(node('ai-send').disabled, false);
  assert.match(node('ai-agent-hint').textContent, /승인할 때마다/);
  assert.equal(node('ai-read-page').disabled, true);

  toggle.checked = false;
  toggle.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: false, mode: 'read' });
  data.ai.agent = { available: true, enabled: false, mode: 'read' };
  app.featureUI.render(data);
  assert.equal(access.value, 'read');
  assert.equal(node('ai-agent-access-label').hidden, true);
  assert.equal(node('ai-read-page').disabled, false);
  assert.equal(node('ai-send').textContent, '보내기');

  toggle.checked = true;
  toggle.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_mode', enabled: true, mode: 'read' });
  data.ai.error = '모드를 바꿀 수 없습니다.';
  app.featureUI.render(data);
  assert.equal(toggle.checked, false);
  assert.equal(toggle.disabled, false);
  assert.equal(node('ai-send').disabled, false);
});

test('a navigation approval displays plain text and sends one decision until the host retires it', () => {
  const app = setupFeatures();
  const data = navigationPayload();
  const { node } = app;
  const { run_id, call_id, approval_id, current_url, destination_url, target_title } = data.ai.agent.approval;
  app.featureUI.render(data);
  const actions = node('ai-agent-approval-actions');
  const [deny, allow] = actions.children;
  assert.equal(node('ai-agent-approval').hidden, false);
  assert.equal(node('ai-agent-approval-target').hidden, false);
  assert.equal(node('ai-agent-approval-tool').textContent, '기존 탭 이동');
  assert.equal(node('ai-agent-approval-expiry').textContent, '마지막 갱신 기준 120초 남음');
  for (const [id, value] of [['title', target_title], ['current', current_url], ['destination', destination_url], ['origin', 'https://target.example:8443']]) {
    const field = node('ai-agent-approval-' + id);
    assert.equal(field.textContent, value);
    assert.equal(field.children.length, 0);
  }
  for (const id of ['ai-agent-access', 'ai-agent-mode', 'ai-provider', 'ai-send']) assert.equal(node(id).disabled, true);
  assert.equal(node('ai-cancel').textContent, '탭 작업 중지');
  assert.equal(node('ai-cancel').disabled, false);

  allow.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_approval', run_id, call_id, approval_id, allow: true });
  assert.equal(node('ai-agent-approval-pending').hidden, false);
  data.ai.agent.approval.expires_in_ms = 2530;
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval-expiry').textContent, '마지막 갱신 기준 3초 남음');
  assert.deepEqual(actions.children, [deny, allow]);
  assert.equal(deny.disabled, true);
  assert.equal(allow.disabled, true);
  const commands = app.messages.length;
  deny.fire('click');
  allow.fire('click');
  assert.equal(app.messages.length, commands);

  const first = data.ai.agent.approval;
  const next = { ...first, call_id: '20000000-0000-4000-8000-000000000002', approval_id: '30000000-0000-4000-8000-000000000002' };
  data.ai.agent.approval = next;
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval-pending').hidden, true);
  assert.equal(actions.children[0].disabled, false);
  deny.fire('click');
  allow.fire('click');
  assert.equal(app.messages.length, commands);

  const nextDeny = actions.children[0];
  nextDeny.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_agent_approval', run_id, call_id: next.call_id, approval_id: next.approval_id, allow: false });
  data.ai.agent.running = false;
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval').hidden, true);
  assert.equal(node('ai-agent-approval-destination').textContent, '');
  assert.equal(actions.children.length, 0);

  data.ai.agent.running = true;
  for (const stale of [first, next]) {
    data.ai.agent.approval = stale;
    app.featureUI.render(data);
    assert.equal(node('ai-agent-approval').hidden, true);
  }
  nextDeny.fire('click');
  assert.equal(app.messages.length, commands + 1);
});

test('approval cards require a live correlated write and close on cancellation or provider reset', () => {
  const app = setupFeatures();
  const data = navigationPayload('open_tab');
  const { node } = app;
  const agent = data.ai.agent, first = agent.approval;
  agent.approval = { ...first, run_id: '10000000-0000-4000-8000-000000000002' };
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval').hidden, true);
  agent.approval = { ...first, tool: 'inspect_tab' };
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval').hidden, true);
  agent.approval = { ...first, destination_url: 'javascript:alert(1)' };
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval').hidden, true);

  agent.approval = first;
  agent.mode = 'read';
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval').hidden, true);
  agent.mode = 'navigate';
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval').hidden, false);
  assert.equal(node('ai-agent-approval-tool').textContent, '백그라운드 탭 열기');
  assert.equal(node('ai-agent-approval-target').hidden, true);
  const [deny, allow] = node('ai-agent-approval-actions').children;
  agent.approval.expires_in_ms = 0;
  app.featureUI.render(data);
  assert.equal(node('ai-agent-approval-expiry').textContent, '마지막 갱신 기준 0초 남음');
  assert.equal(deny.disabled, true);
  assert.equal(allow.disabled, true);
  const before = app.messages.length;
  allow.fire('click');
  assert.equal(app.messages.length, before);
  node('ai-cancel').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_cancel' });
  assert.equal(node('ai-agent-approval').hidden, true);
  app.featureUI.render(data);
  deny.fire('click');
  assert.equal(app.messages.length, before + 1);

  agent.running = false;
  data.ai.provider = 'claude-code';
  data.ai.providers[1].connected = true;
  app.featureUI.render(data);
  assert.equal(node('ai-agent-mode').checked, false);
  assert.equal(node('ai-agent-access').value, 'read');
  assert.equal(node('ai-agent-approval').hidden, true);

  const offline = setupFeatures(false);
  offline.featureUI.render(navigationPayload('open_tab'));
  assert.equal(offline.node('ai-agent-approval').hidden, true);
  assert.deepEqual(offline.messages, []);
});

test('current tab research progress is bounded plain text separate from the final reply and its author', () => {
  const app = setupFeatures();
  const data = featurePayload();
  const { node } = app;
  const hostile = '<img src=x onerror=alert(1)>';
  data.ai.running = true;
  data.ai.messages = [{ role: 'assistant', text: '이전 답변', status: 'complete', author: { provider: 'claude-code', model: 'other-model' } }];
  data.ai.agent = { available: true, enabled: true, running: true, run_id: 'test-run', status: hostile, tools: [
    { name: 'list_tabs', status: 'ok', arguments: hostile }, { name: 'inspect_tab', status: 'running' },
    { name: hostile, status: 'running' }, { name: 'inspect_tab', status: hostile }
  ] };
  app.featureUI.render(data);
  assert.equal(node('ai-agent-status').textContent, hostile);
  assert.equal(node('ai-agent-status').children.length, 0);
  assert.deepEqual(node('ai-agent-tools').children.map(row => row.textContent), ['선택된 탭 확인 · 완료', '페이지 내용 읽기 · 진행 중']);
  assert.equal(node('ai-stream-status').textContent, '');
  assert.equal(node('ai-messages').children.length, 1);
  assert.equal(node('ai-messages').children[0].children[0].textContent, 'Claude');

  data.ai.running = false;
  data.ai.agent.running = false;
  data.ai.agent.status = '조사를 완료했습니다.';
  data.ai.agent.tools[1].status = 'ok';
  data.ai.messages.push({ role: 'assistant', text: '현재 탭의 요약입니다.', status: 'complete', author: { provider: 'openai-codex', model: 'test-model' } });
  app.featureUI.render(data);
  assert.equal(node('ai-agent-status').textContent, '조사를 완료했습니다.');
  assert.equal(node('ai-agent-tools').children[1].textContent, '페이지 내용 읽기 · 완료');
  assert.equal(node('ai-messages').children[1].children[0].textContent, 'ChatGPT');
  assert.equal(node('ai-messages').children[1].children[1].textContent, '현재 탭의 요약입니다.');

  data.ai.agent.status = '가'.repeat(500);
  data.ai.agent.tools = Array.from({ length: 100 }, () => ({ name: 'list_tabs', status: 'ok' }));
  app.featureUI.render(data);
  assert.equal(node('ai-agent-status').textContent.length, 160);
  assert.equal(node('ai-agent-tools').children.length, 24);
  data.ai.provider = 'claude-code';
  app.featureUI.render(data);
  assert.equal(node('ai-agent-status').hidden, true);
  assert.equal(node('ai-agent-tools').children.length, 0);
  assert.equal(node('ai-messages').children[1].children[0].textContent, 'ChatGPT');
});

test('workspace commands accept only contract fields and enforce text and ID limits', () => {
  const cases = [
    ['ai_new_conversation', { project_id: null }],
    ['ai_select_conversation', { id: 'a' }],
    ['ai_rename_conversation', { id: 'a', title: '제목' }],
    ['ai_archive_conversation', { id: 'a', archived: false }],
    ['ai_delete_conversation', { id: 'a' }],
    ['ai_assign_project', { id: 'a', project_id: 'p' }],
    ['ai_search_conversations', { query: '' }],
    ['ai_create_project', { name: '프로젝트', instructions: ' 첫 줄\n둘째 줄 ' }],
    ['ai_update_project', { id: 'p', name: '프로젝트', instructions: '' }],
    ['ai_delete_project', { id: 'p' }]
  ];
  for (const [type, fields] of cases) {
    assert.deepEqual(makeFeatureCommand(type, { ...fields, extras: '무시' }), { type, ...fields });
  }
  for (const [type, fields] of [
    ['ai_new_conversation', {}], ['ai_select_conversation', { id: 2 }], ['ai_delete_project', { id: ' ' }],
    ['ai_assign_project', { id: 'a', project_id: '' }], ['ai_archive_conversation', { id: 'a', archived: 'true' }],
    ['ai_search_conversations', { query: '가'.repeat(201) }], ['ai_rename_conversation', { id: 'a', title: '가'.repeat(121) }],
    ['ai_create_project', { name: '가'.repeat(81), instructions: '' }], ['ai_update_project', { id: 'p', name: '프로젝트', instructions: '가'.repeat(8001) }]
  ]) assert.equal(makeFeatureCommand(type, fields), null);
  assert.equal(normalizeFeatures(featurePayload()).ai.workspace.ready, false);
});

test('saved response authors survive service changes and legacy authors remain unknown', () => {
  const app = setupFeatures();
  const data = workspacePayload();
  data.ai.messages = [
    { role: 'assistant', text: 'First reply', status: 'complete', author: { provider: 'openai-codex', model: 'model-a' } },
    { role: 'assistant', text: 'Second reply', status: 'complete', author: { provider: 'claude-code', model: 'model-b' } },
    { role: 'assistant', text: 'Legacy reply', status: 'complete' }
  ];
  app.featureUI.render(data);
  const authors = () => app.node('ai-messages').children.map(row => row.children[0].textContent);
  assert.deepEqual(authors(), ['ChatGPT', 'Claude', 'AI']);
  assert.equal(app.node('ai-messages').children[0].children[0].title, 'model-a');
  data.ai.provider = 'claude-code';
  app.featureUI.render(data);
  assert.deepEqual(authors(), ['ChatGPT', 'Claude', 'AI']);
  data.ai.messages[2].author = { provider: '<img src=x>', model: 'untrusted' };
  app.featureUI.render(data);
  assert.deepEqual(authors(), ['ChatGPT', 'Claude', 'AI']);
});

test('workspace conversation list, edits, archive restoration and deletion follow the selected conversation', () => {
  const app = setupFeatures();
  const data = workspacePayload(), workspace = data.ai.workspace;
  const node = app.node;
  app.featureUI.render(data);
  const row = node('ai-conversation-list').children[0];
  assert.equal(node('ai-conversation-list').children.length, 1);
  assert.equal(row.children[0].attributes['aria-current'], 'true');
  assert.equal(row.children[0].children[0].textContent, workspace.conversations[0].title);
  assert.equal(row.children[0].children[0].children.length, 0);
  assert.equal(node('ai-conversation-title').textContent, workspace.conversations[0].title);
  assert.equal(node('ai-title-input').value, workspace.conversations[0].title);

  node('ai-title-input').value += ' ';
  node('ai-title-input').fire('input');
  app.featureUI.render(data);
  assert.equal(node('ai-title-input').value, workspace.conversations[0].title + ' ');
  node('ai-title-input').value = ' 수정한 제목 ';
  node('ai-title-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_rename_conversation', id: 'active', title: '수정한 제목' });
  node('ai-assign-project').value = '';
  node('ai-assign-project').fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_assign_project', id: 'active', project_id: null });
  node('ai-archive-conversation').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_archive_conversation', id: 'active', archived: true });
  node('ai-delete-conversation').fire('click');
  assert.equal(node('ai-conversation-confirm').hidden, false);
  node('ai-conversation-confirm-no').fire('click');
  assert.equal(node('ai-conversation-confirm').hidden, true);
  assert.equal(app.messages.at(-1).type, 'ai_archive_conversation');

  workspace.conversations[0].archived = true;
  workspace.active_id = null;
  workspace.project_id = null;
  data.ai.messages = [];
  app.featureUI.render(data);
  assert.equal(node('ai-delete-conversation').disabled, true);
  node('ai-conversation-filter').value = 'archived';
  node('ai-conversation-filter').fire('change');
  const archived = node('ai-conversation-list').children[1];
  assert.equal(archived.children[0].children[0].textContent, '이전 대화');
  assert.equal(archived.children[1].children[0].attributes['data-action'], 'restore');
  archived.children[1].children[0].fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_archive_conversation', id: 'archived', archived: false });
  const deleteArchived = node('ai-conversation-list').children[0];
  deleteArchived.children[1].children[1].fire('click');
  assert.equal(deleteArchived.children[2].hidden, false);
  deleteArchived.children[2].children[1].children[1].fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_delete_conversation', id: 'active' });

  workspace.conversations = [workspace.conversations[1]];
  workspace.conversations[0].archived = false;
  app.featureUI.render(data);
  node('ai-conversation-filter').value = 'normal';
  node('ai-conversation-filter').fire('change');
  node('ai-conversation-list').children[0].children[0].fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_select_conversation', id: 'archived' });
  assert.equal(node('ai-delete-conversation').disabled, true);
  workspace.active_id = 'archived';
  app.featureUI.render(data);
  assert.equal(node('ai-title-input').value, '이전 대화');
  assert.equal(node('ai-archive-conversation').textContent, '보관');
  node('ai-delete-conversation').fire('click');
  node('ai-conversation-confirm-yes').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_delete_conversation', id: 'archived' });
});

test('workspace projects preserve an edit across host updates and confirm deletion while retaining conversations', () => {
  const app = setupFeatures();
  const data = workspacePayload(), workspace = data.ai.workspace;
  const node = app.node;
  app.featureUI.render(data);
  assert.equal(node('ai-project-select').children[1].textContent, '<img src=x>');
  node('ai-project-select').value = 'project';
  node('ai-project-select').fire('change');
  assert.equal(node('ai-project-instructions').value, workspace.projects[0].instructions);
  node('ai-project-name').value = '수정할 이름';
  node('ai-project-instructions').value = '수정할 지침';
  app.featureUI.render(data);
  assert.equal(node('ai-project-name').value, '수정할 이름');
  assert.equal(node('ai-project-instructions').value, '수정할 지침');
  node('ai-project-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_update_project', id: 'project', name: '수정할 이름', instructions: '수정할 지침' });
  node('ai-delete-project').fire('click');
  assert.equal(node('ai-project-confirm').hidden, false);
  assert.equal(app.messages.at(-1).type, 'ai_update_project');
  node('ai-project-confirm-yes').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_delete_project', id: 'project' });
  workspace.projects = [];
  workspace.project_id = null;
  workspace.conversations[0].project_id = null;
  app.featureUI.render(data);
  assert.equal(node('ai-project-select').value, '');
  assert.equal(node('ai-assign-project').value, '');
  assert.equal(node('ai-conversation-list').children.length, 1);

  node('ai-create-project').fire('click');
  node('ai-project-name').value = '새 프로젝트';
  node('ai-project-instructions').value = '간결하게 답변';
  node('ai-project-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_create_project', name: '새 프로젝트', instructions: '간결하게 답변' });
  workspace.projects = [{ id: 'new', name: '새 프로젝트', instructions: '간결하게 답변' }];
  app.featureUI.render(data);
  assert.equal(node('ai-project-select').value, 'new');
  node('ai-new-conversation').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_new_conversation', project_id: 'new' });
});

test('workspace search is debounced, survives stale renders and stays available during an AI response', async () => {
  const app = setupFeatures();
  const data = workspacePayload(), workspace = data.ai.workspace;
  const node = app.node;
  data.ai.running = true;
  app.featureUI.render(data);
  assert.equal(node('ai-search').disabled, false);
  for (const id of ['ai-new-conversation', 'ai-create-project', 'ai-rename-conversation', 'ai-delete-conversation', 'ai-clear-conversation', 'ai-archive-conversation', 'ai-assign-project']) assert.equal(node(id).disabled, true);
  node('ai-search').value = '제';
  node('ai-search').fire('input');
  node('ai-search').value = '제목';
  node('ai-search').fire('input');
  app.featureUI.render(data);
  assert.equal(node('ai-search').value, '제목');
  assert.deepEqual(app.messages.filter(command => command.type !== 'ready'), []);
  await new Promise(resolve => setTimeout(resolve, 300));
  assert.deepEqual(app.messages.filter(command => command.type !== 'ready'), [{ type: 'ai_search_conversations', query: '제목' }]);

  node('ai-search').value = '본문';
  node('ai-search').fire('input');
  workspace.query = '제목';
  workspace.conversations = [];
  app.featureUI.render(data);
  assert.equal(node('ai-search').value, '본문');
  assert.match(node('ai-list-status').textContent, /검색하는 중/);
  node('ai-search-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'ai_search_conversations', query: '본문' });
  workspace.query = '본문';
  app.featureUI.render(data);
  assert.match(node('ai-list-status').textContent, /일치하는 대화가 없습니다/);
  assert.equal(node('ai-conversation-title').textContent, '<img src=x onerror=alert(1)>');
  workspace.ready = false;
  workspace.error = '<script>저장소 오류</script>';
  app.featureUI.render(data);
  assert.equal(node('ai-workspace-error').textContent, workspace.error);
  assert.equal(node('ai-workspace-error').children.length, 0);
  assert.equal(node('ai-search').disabled, true);
  assert.equal(node('ai-new-conversation').disabled, true);
  assert.equal(node('ai-prompt').disabled, true);
});

test('extension installation requires a returned permission preview for the current inspected path', () => {
  const app = setupFeatures();
  const data = featurePayload({ panel: 'extensions' });
  app.featureUI.render(data);
  const path = 'C:\\Extensions\\demo';
  app.node('extension-path').value = path; app.node('extension-path').fire('input');
  app.node('extension-install').fire('click');
  assert.equal(app.messages.some(item => item.type === 'extension_install'), false);
  app.node('extension-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'extension_inspect', path });
  assert.equal(app.node('extension-install').disabled, true);
  data.extension_preview = { path, name: '<script>evil</script>', version: '1.0', permissions: ['tabs', 'https://example.com/*'], popup: 'popup.html' };
  app.featureUI.render(data);
  assert.equal(app.node('extension-preview-name').textContent, '<script>evil</script>');
  assert.equal(app.node('extension-install').disabled, false);
  assert.equal(app.node('extension-preview-permissions').children[0].textContent, 'tabs');
  app.node('extension-path').value = path + '-changed'; app.node('extension-path').fire('input');
  assert.equal(app.node('extension-install').disabled, true);
  app.node('extension-install').fire('click');
  assert.equal(app.messages.some(item => item.type === 'extension_install'), false);
  app.node('extension-path').value = path; app.node('extension-path').fire('input');
  app.node('extension-install').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'extension_install', path });
  assert.equal(app.node('extension-install').disabled, true);
});

test('installed extension controls respect native enabled and metadata state without claiming missing permissions are empty', () => {
  const app = setupFeatures();
  const data = featurePayload({ panel: 'extensions', extensions: [{ id: 'demo', name: '시험 확장', enabled: false, popup_url: 'chrome-extension://demo/popup.html', permissions: [], source_folder: '', metadata_available: false }] });
  app.featureUI.render(data);
  const row = app.node('extension-list').children[0];
  assert.match(row.children[2].children[1].children[0].textContent, /권한 정보 확인 불가/);
  const actions = row.children[3], checkbox = actions.children[0].children[0], open = actions.children[1], remove = actions.children[2];
  assert.equal(open.disabled, true); open.fire('click');
  assert.equal(app.messages.some(item => item.type === 'extension_open'), false);
  checkbox.checked = true; checkbox.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'extension_set_enabled', id: 'demo', enabled: true });
  assert.equal(checkbox.checked, false);
  data.extensions[0].enabled = true; app.featureUI.render(data);
  assert.equal(app.node('extension-list').children[0], row);
  assert.equal(open.disabled, false); open.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'extension_open', id: 'demo' });
  remove.fire('click'); assert.deepEqual(app.messages.at(-1), { type: 'extension_remove', id: 'demo' });
});

const DOWNLOAD_RUN = '10000000-0000-4000-8000-000000000001';
const OTHER_DOWNLOAD_RUN = '10000000-0000-4000-8000-000000000002';
const DOWNLOAD_RECORD = '20000000-0000-4000-8000-000000000001';
const OTHER_DOWNLOAD_RECORD = '20000000-0000-4000-8000-000000000002';

function downloadPayload() {
  return featurePayload({
    panel: 'downloads', full_page: true, download_error: '', download_folder_busy: false,
    downloads: [{
      run_id: DOWNLOAD_RUN, id: 4, record_id: DOWNLOAD_RECORD,
      filename: '<img src=x>', url: 'https://example.test/file', path: 'C:/Naru/downloads/file',
      state: 'receiving', received: 512, total: 1024, error: null, diagnostic: null,
      can_pause: true, can_resume: false, can_cancel: true
    }],
    download_history: { ready: true, busy: false, error: '', query: '', offset: 0, total: 0, entries: [] }
  });
}

test('download IPC validates run and record UUIDs, UTF-16 search limits and page offsets', () => {
  for (const type of ['download_pause', 'download_resume', 'download_cancel']) {
    assert.deepEqual(makeFeatureCommand(type, { run_id: DOWNLOAD_RUN, id: 4, other: 1 }), { type, run_id: DOWNLOAD_RUN, id: 4 });
    for (const data of [{ run_id: DOWNLOAD_RUN, id: 0 }, { run_id: DOWNLOAD_RUN, id: '4' }, { id: 4 },
      { run_id: DOWNLOAD_RUN.replace('-4000-', '-1000-'), id: 4 }]) assert.equal(makeFeatureCommand(type, data), null);
  }
  assert.deepEqual(makeFeatureCommand('downloads_search', { query: ' 파일 ', offset: 100 }), { type: 'downloads_search', query: '파일', offset: 100 });
  assert.equal(makeFeatureCommand('downloads_search', { query: '😀'.repeat(100), offset: 1900 }).query.length, 200);
  for (const [query, offset] of [['😀'.repeat(101), 0], ['파일', 1], ['파일', 2000]]) {
    assert.equal(makeFeatureCommand('downloads_search', { query, offset }), null);
  }
  assert.deepEqual(makeFeatureCommand('downloads_delete', { record_ids: [DOWNLOAD_RECORD, DOWNLOAD_RECORD, OTHER_DOWNLOAD_RECORD] }),
    { type: 'downloads_delete', record_ids: [DOWNLOAD_RECORD, OTHER_DOWNLOAD_RECORD] });
  for (const record_ids of [[], [DOWNLOAD_RECORD, 'invalid'], Array(101).fill(DOWNLOAD_RECORD)]) {
    assert.equal(makeFeatureCommand('downloads_delete', { record_ids }), null);
  }
  assert.deepEqual(makeFeatureCommand('downloads_choose_folder', { path: 'C:/untrusted' }), { type: 'downloads_choose_folder' });
});

test('active download controls use confirmed rights and reject an old run even when its numeric ID is reused', () => {
  const app = setupFeatures(), data = downloadPayload();
  const { node } = app;
  app.featureUI.render(data);
  const live = data.downloads[0], row = node('download-list').children[0];
  const [pause, resume, cancel] = row.children[6].children;
  const [heading, progress, meta, , error, diagnostic] = row.children;
  assert.equal(heading.children[0].textContent, '<img src=x>');
  assert.equal(heading.children[0].children.length, 0);
  assert.equal(row.attributes['data-run-id'], DOWNLOAD_RUN);
  assert.equal(row.attributes['data-record-id'], DOWNLOAD_RECORD);
  assert.equal(progress.max, 1024);
  assert.equal(progress.attributes.value, '512');
  assert.equal(resume.hidden, true);

  pause.fire('click');
  pause.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'download_pause', run_id: DOWNLOAD_RUN, id: 4 });
  assert.equal(app.messages.filter(message => message.type === 'download_pause').length, 1);
  assert.equal(heading.children[1].textContent, '다운로드 중');

  Object.assign(live, { state: 'paused', total: null, can_pause: false, can_resume: false, diagnostic: '<script>CanResume</script>' });
  app.featureUI.render(data);
  assert.equal(heading.children[1].textContent, '일시중지');
  assert.equal(progress.attributes.value, undefined);
  assert.match(meta.textContent, /전체 크기 확인 중/);
  assert.equal(resume.hidden, true);
  assert.equal(cancel.disabled, false);
  assert.equal(diagnostic.textContent, '<script>CanResume</script>');
  assert.equal(diagnostic.children.length, 0);
  assert.equal(node('download-count').textContent, '1');

  live.diagnostic = null;
  app.featureUI.render(data);
  assert.equal(diagnostic.textContent, '현재 재개할 수 없습니다.');
  Object.assign(live, { state: 'interrupted_resumable', can_resume: true });
  app.featureUI.render(data);
  assert.equal(resume.disabled, false);
  resume.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'download_resume', run_id: DOWNLOAD_RUN, id: 4 });
  assert.equal(heading.children[1].textContent, '중단 · 재개 가능');

  Object.assign(live, { state: 'receiving', received: 32, can_pause: true, can_resume: false, total: 1024 });
  app.featureUI.render(data);
  assert.equal(progress.attributes.value, '32');
  cancel.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'download_cancel', run_id: DOWNLOAD_RUN, id: 4 });
  assert.equal(heading.children[1].textContent, '다운로드 중');

  Object.assign(live, { state: 'interrupted', error: '<b>저장 실패</b>' });
  app.featureUI.render(data);
  assert.equal(node('download-list').children[0], row);
  assert.equal(cancel.hidden, true);
  assert.equal(error.textContent, '<b>저장 실패</b>');
  assert.equal(node('download-count').hidden, true);
  data.downloads = [{ ...live, run_id: OTHER_DOWNLOAD_RUN, state: 'receiving', can_pause: true }];
  app.featureUI.render(data);
  assert.notEqual(node('download-list').children[0], row);
  const before = app.messages.length;
  cancel.fire('click');
  pause.fire('click');
  assert.equal(app.messages.length, before);
  assert.equal(formatBytes(1024), '1.0 KB');
});

test('confirmed history deletion sends only selected record IDs and cannot re-create history from live progress', () => {
  const app = setupFeatures(), data = downloadPayload(), { node } = app;
  const live = data.downloads[0], history = data.download_history;
  const current = { ...live, started_at_ms: 1735689600000, updated_at_ms: 1735689600001 };
  const restarted = {
    ...current, run_id: OTHER_DOWNLOAD_RUN, record_id: OTHER_DOWNLOAD_RECORD,
    filename: '이전 파일', state: 'interrupted', error: '브라우저 재시작으로 다운로드가 중단되었습니다.'
  };
  Object.assign(history, { entries: [current, restarted], total: 2 });
  app.featureUI.render(data);
  const list = node('downloads-history-list');
  const [activeRecord, oldRecord] = list.children;
  assert.equal(oldRecord.attributes['data-record-id'], OTHER_DOWNLOAD_RECORD);
  assert.equal(oldRecord.attributes['data-run-id'], OTHER_DOWNLOAD_RUN);
  assert.equal(oldRecord.children[5].textContent, restarted.error);
  assert.equal(oldRecord.children.length, 6);
  for (const row of [activeRecord, oldRecord]) {
    const checkbox = row.children[0].children[0].children[0];
    checkbox.checked = true;
    checkbox.fire('change');
  }
  node('downloads-history-delete').fire('click');
  assert.match(node('downloads-history-delete-count').textContent, /2개\n<img src=x>\n이전 파일/);
  node('downloads-history-delete-apply').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'downloads_delete', record_ids: [DOWNLOAD_RECORD, OTHER_DOWNLOAD_RECORD] });
  assert.equal(list.children.length, 2);
  assert.equal(node('downloads-history-search').disabled, true);
  assert.equal(node('download-list').children.length, 1);

  history.busy = true;
  app.featureUI.render(data);
  assert.equal(node('downloads-history-next').disabled, true);
  assert.equal(list.children.length, 2);

  Object.assign(history, { busy: false, total: 1, entries: [restarted], error: '기록 저장 실패' });
  app.featureUI.render(data);
  assert.match(node('downloads-history-status').textContent, /기록 저장 실패/);
  assert.deepEqual(list.children, [oldRecord]);
  assert.equal(node('downloads-history-delete').disabled, false);

  live.received = 768;
  app.featureUI.render(data);
  assert.deepEqual(list.children, [oldRecord]);
  assert.equal(node('download-list').children[0].children[1].attributes.value, '768');
  assert.equal(app.messages.some(message => message.type === 'download_cancel'), false);
});

test('history search, pagination and folder selection follow host state', () => {
  const app = setupFeatures(), data = downloadPayload(), { node } = app;
  const history = data.download_history;
  history.ready = false;
  app.featureUI.render(data);
  assert.equal(node('downloads-history-search').disabled, true);
  assert.equal(node('downloads-history-delete').disabled, true);

  history.ready = true;
  app.featureUI.render(data);
  node('downloads-history-search').value = ' 파일 ';
  app.featureUI.render(data);
  assert.equal(node('downloads-history-search').value, ' 파일 ');
  node('downloads-history-search-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'downloads_search', query: '파일', offset: 0 });
  Object.assign(history, { query: '파일', total: 101, entries: [data.downloads[0]] });
  app.featureUI.render(data);
  const checkbox = node('downloads-history-list').children[0].children[0].children[0].children[0];
  checkbox.checked = true;
  checkbox.fire('change');
  node('downloads-history-next').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'downloads_search', query: '파일', offset: 100 });
  history.offset = 100;
  app.featureUI.render(data);
  assert.equal(checkbox.checked, false);
  assert.equal(node('downloads-history-prev').disabled, false);
  assert.equal(node('downloads-history-next').disabled, true);

  const folder = node('download-folder'), choose = node('downloads-choose-folder'), open = node('downloads-open-folder');
  const original = data.download_folder;
  choose.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'downloads_choose_folder' });
  assert.equal(folder.textContent, original);
  data.download_folder_busy = true;
  app.featureUI.render(data);
  assert.equal(choose.disabled, true);
  assert.equal(open.disabled, true);
  data.download_folder_busy = false;
  app.featureUI.render(data);
  assert.equal(folder.textContent, original);
  assert.equal(node('downloads-error').hidden, true);
  assert.equal(choose.disabled, false);

  choose.fire('click');
  data.download_error = '폴더 설정을 저장하지 못했습니다.';
  app.featureUI.render(data);
  assert.equal(folder.textContent, original);
  assert.equal(node('downloads-error').textContent, data.download_error);

  choose.fire('click');
  data.download_error = '';
  data.download_folder = 'D:/Archive';
  app.featureUI.render(data);
  assert.equal(folder.textContent, 'D:/Archive');
  open.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'downloads_open_folder' });
});

function historyPayload() {
  return featurePayload({
    panel: 'history',
    history: {
      ready: true, error: '', query: '', total: 12, bookmark_import: null, bookmark_result: '',
      entries: [
        { url: 'https://example.test/visited', title: '<img src=x onerror=alert(1)>', last_visited: 1735689600000, visit_count: 3 },
        { url: 'https://example.test/older', title: '이전 페이지', last_visited: 1735689600000, visit_count: 1 }
      ]
    }
  });
}

test('history and bookmark commands validate HTTP URLs, deletion ranges and absolute Windows paths', () => {
  for (const [type, fields] of [
    ['feature_panel', { panel: 'history' }], ['history_open', { url: 'https://example.test/' }],
    ['history_remove', { url: 'http://example.test/' }], ['history_clear', { range: 'hour' }],
    ['history_search', { query: '가'.repeat(200) }], ['bookmarks_import_preview', { path: 'C:\\Bookmarks\\input.html' }],
    ['bookmarks_import_apply', {}], ['bookmarks_export', { path: '\\\\server\\share\\out.html' }]
  ]) assert.deepEqual(makeFeatureCommand(type, { ...fields, extra: '무시' }), { type, ...fields });
  for (const [type, fields] of [
    ['history_open', { url: 'javascript:alert(1)' }], ['history_open', { url: 'https://user:pass@example.test/' }],
    ['history_remove', { url: 'https://' }], ['history_clear', { range: 'week' }],
    ['history_search', { query: '가'.repeat(201) }], ['bookmarks_import_preview', { path: '.\\bookmarks.html' }],
    ['bookmarks_export', { path: 'C:bookmarks.html' }], ['bookmarks_export', { path: 12 }]
  ]) assert.equal(makeFeatureCommand(type, fields), null);
  assert.equal(normalizeFeatures({}).history.ready, false);
});

test('history lists safe titles and visit metadata and confirms the chosen bulk deletion range', () => {
  const app = setupFeatures(), data = historyPayload(), node = app.node;
  node('feature-history').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'feature_panel', panel: 'history', full_page: true });
  data.full_page = true;
  data.history.entries.push({ url: 'javascript:alert(1)', title: '제외' });
  app.featureUI.render(data);
  assert.equal(node('history-panel').hidden, false);
  assert.equal(node('feature-history').attributes['aria-expanded'], 'true');
  assert.equal(node('history-list').children.length, 2);
  const row = node('history-list').children[0];
  const [open, remove] = row.children[0].children;
  assert.equal(open.textContent, data.history.entries[0].title);
  assert.equal(open.children.length, 0);
  assert.equal(row.children[1].textContent, data.history.entries[0].url);
  assert.equal(row.children[2].children[0].attributes.datetime, '2025-01-01T00:00:00.000Z');
  assert.equal(row.children[2].children[1].textContent, '방문 3회');
  open.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'history_open', url: data.history.entries[0].url });
  remove.fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'history_remove', url: data.history.entries[0].url });
  assert.equal(node('history-list').children[0], row);
  node('history-clear').fire('click');
  assert.equal(node('history-clear-confirm').hidden, false);
  assert.match(node('history-clear-confirm-text').textContent, /24시간/);
  assert.equal(app.messages.at(-1).type, 'history_remove');
  node('history-clear-range').value = 'hour';
  node('history-clear-range').fire('change');
  assert.equal(node('history-clear-confirm').hidden, true);
  node('history-clear-confirm-yes').fire('click');
  assert.equal(app.messages.at(-1).type, 'history_remove');
  node('history-clear').fire('click');
  node('history-clear-confirm-yes').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'history_clear', range: 'hour' });
  assert.equal(node('history-clear-confirm').hidden, true);

  data.history.ready = false;
  data.history.error = '<script>저장소 손상</script>';
  app.featureUI.render(data);
  assert.equal(node('history-error').textContent, data.history.error);
  assert.equal(node('history-list').children.length, 0);
  assert.equal(node('history-search').disabled, true);
  assert.equal(node('history-clear').disabled, true);
  assert.equal(node('bookmarks-import-path').disabled, false);
  assert.equal(app.messages.some(command => command.type.startsWith('ai_')), false);
});

test('history search preserves draft text across unrelated updates and submits only the latest query', async () => {
  const app = setupFeatures(), data = historyPayload(), node = app.node;
  app.featureUI.render(data);
  node('history-search').value = '이전';
  node('history-search').fire('input');
  node('history-search').value = '이전 페이지';
  node('history-search').fire('input');
  app.featureUI.render(data);
  assert.equal(node('history-search').value, '이전 페이지');
  assert.equal(node('history-list').children.length, 0);
  assert.match(node('history-list-status').textContent, /검색하는 중/);
  await new Promise(resolve => setTimeout(resolve, 300));
  assert.deepEqual(app.messages.filter(command => command.type === 'history_search'), [{ type: 'history_search', query: '이전 페이지' }]);
  data.history.query = '이전 페이지';
  data.history.entries = [data.history.entries[1]];
  app.featureUI.render(data);
  assert.equal(node('history-list').children.length, 1);
  assert.equal(node('history-search').value, '이전 페이지');
});

test('bookmark HTML requires a current reviewed path and keeps native results as text', () => {
  const app = setupFeatures(), data = historyPayload(), node = app.node;
  const source = 'C:\\A&BC\\bookmarks.html';
  app.featureUI.render(data);
  assert.equal(node('bookmarks-import-apply').disabled, true);
  node('bookmarks-import-path').value = 'bookmarks.html';
  node('bookmarks-import-form').fire('submit');
  assert.match(node('bookmarks-import-error').textContent, /전체 파일 경로/);
  assert.equal(app.messages.at(-1).type, 'ready');
  node('bookmarks-import-path').value = source;
  node('bookmarks-import-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'bookmarks_import_preview', path: source });
  assert.equal(node('bookmarks-import-apply').disabled, true);
  app.featureUI.render(data);
  assert.equal(node('bookmarks-import-apply').disabled, true);
  data.history.bookmark_import = { path: source, count: 4 };
  app.featureUI.render(data);
  assert.equal(node('bookmarks-import-source').textContent, source);
  assert.match(node('bookmarks-import-count').textContent, /4개/);
  assert.equal(node('bookmarks-import-apply').disabled, false);
  node('bookmarks-import-path').value = 'C:\\other.html';
  node('bookmarks-import-path').fire('input');
  node('bookmarks-import-path').value = source;
  node('bookmarks-import-path').fire('input');
  node('bookmarks-import-apply').fire('click');
  assert.equal(node('bookmarks-import-apply').disabled, true);
  assert.equal(app.messages.at(-1).type, 'bookmarks_import_preview');
  node('bookmarks-import-form').fire('submit');
  app.featureUI.render(data);
  node('bookmarks-import-apply').fire('click');
  assert.deepEqual(app.messages.at(-1), { type: 'bookmarks_import_apply' });
  data.history.bookmark_import = null;
  data.history.bookmark_result = '4개를 가져왔습니다.';
  app.featureUI.render(data);
  assert.equal(node('bookmarks-result').textContent, data.history.bookmark_result);

  const destination = 'D:\\new-bookmarks.html';
  node('bookmarks-export-path').value = destination;
  node('bookmarks-export-form').fire('submit');
  assert.deepEqual(app.messages.at(-1), { type: 'bookmarks_export', path: destination });
  data.history.bookmark_result = '<img src=x onerror=alert(1)> 기존 파일이 있습니다.';
  app.featureUI.render(data);
  assert.equal(node('bookmarks-result').textContent, data.history.bookmark_result);
  assert.equal(node('bookmarks-result').children.length, 0);
  assert.equal(node('bookmarks-export-path').value, destination);
  assert.equal(app.messages.some(command => command.type.startsWith('ai_')), false);
});

test('feature assets remain self contained, safe and independently embeddable', () => {
  const base = path.join(__dirname, '..', 'ui');
  const html = fs.readFileSync(path.join(base, 'shell.html'), 'utf8');
  for (const marker of ['/* NARU_FEATURE_STYLE */', '/* NARU_FEATURE_SCRIPT */']) assert.equal(html.split(marker).length, 2);
  const js = fs.readFileSync(path.join(base, 'features.js'), 'utf8');
  const css = fs.readFileSync(path.join(base, 'features.css'), 'utf8');
  assert.doesNotMatch(js, /\.innerHTML|insertAdjacentHTML|\beval\s*\(|\bfetch\s*\(|window\.open/);
  assert.doesNotMatch(css, /@import|url\(/);
  const ids = Array.from(html.matchAll(/\bid="([^"]+)"/g), match => match[1]);
  assert.equal(new Set(ids).size, ids.length, 'shared chat and settings controls keep unique IDs');
  assert.doesNotMatch(html, /type="password"|api.?key/i);
});

// ---- 0.8 browser core -------------------------------------------------------------------------
function timerWin() {
  const timers = [];
  return { timers, setTimeout(fn, ms) { timers.push({ fn, ms, live: true }); return timers.length; }, clearTimeout(handle) { if (timers[handle - 1]) timers[handle - 1].live = false; },
    flush() { const pending = timers.filter(item => item.live); pending.forEach(item => { item.live = false; item.fn(); }); return pending.length; } };
}
function setup08() {
  const t = timerWin();
  const app = setup(true, null, { setTimeout: t.setTimeout, clearTimeout: t.clearTimeout });
  app.t = t;
  app.doc.body = new Element('body', app.doc);
  return app;
}
function groupPayload(extra = {}, groupExtra = {}) {
  return {
    state: {
      tabs: [
        { id: 1, title: '고정', url: 'https://pin.example/', pinned: true },
        { id: 2, title: '일반', url: 'https://plain.example/', pinned: false },
        { id: 3, title: '그룹 첫째', url: 'https://g1.example/', pinned: false, group_id: 10 },
        { id: 4, title: '그룹 둘째', url: 'https://g2.example/', pinned: false, group_id: 10 },
        { id: 5, title: '마지막', url: 'https://last.example/', pinned: false }
      ],
      groups: [{ id: 10, title: '작업', color: 'blue', collapsed: false, ...groupExtra }], closed: [], active_id: 2, bookmarks: []
    }, can_back: true, ...extra
  };
}
function menuLabels(app) { return app.node('tab-context-menu').children.filter(node => node.tagName === 'button').map(node => node.children.at(-1).textContent); }
function clickMenu(app, label) { app.node('tab-context-menu').children.find(node => node.tagName === 'button' && node.children.at(-1).textContent === label).fire('click'); }
function layoutRows(app) { app.node('tabs').children.forEach((row, index) => { row.getBoundingClientRect = () => ({ top: index * 30, bottom: index * 30 + 30, height: 30 }); }); }
const sent = app => app.messages.slice(1);

test('0.8 commands validate every field and return null for anything invalid', () => {
  for (const type of ['restore_closed_tab', 'find_next', 'find_previous', 'find_stop', 'print', 'print_pdf']) assert.deepEqual(makeCommand(type, { junk: 1 }), { type });
  assert.deepEqual(makeCommand('move_tab', { id: 3, before: 5, x: 1 }), { type: 'move_tab', id: 3, before: 5 });
  assert.deepEqual(makeCommand('move_tab', { id: 3, before: null }), { type: 'move_tab', id: 3, before: null });
  assert.deepEqual(makeCommand('move_tab', { id: 3 }), { type: 'move_tab', id: 3, before: null });
  for (const bad of [{ id: -1, before: null }, { id: 1.5, before: null }, { id: 1, before: '2' }, { id: 1, before: -3 }, { id: 2 ** 60, before: null }, {}]) assert.equal(makeCommand('move_tab', bad), null);
  for (const type of ['duplicate_tab', 'toggle_group_collapsed', 'ungroup', 'close_group']) {
    assert.deepEqual(makeCommand(type, { id: 4, extra: true }), { type, id: 4 });
    for (const id of [-1, 0.5, '4', NaN, undefined]) assert.equal(makeCommand(type, { id }), null);
  }
  assert.deepEqual(makeCommand('create_group', { tab_ids: [1, 2], title: '  묶음  ', color: 'cyan', z: 1 }), { type: 'create_group', tab_ids: [1, 2], title: '묶음', color: 'cyan' });
  assert.notEqual(makeCommand('create_group', { tab_ids: Array.from({ length: 32 }, (_, i) => i), title: '', color: 'red' }), null);
  for (const bad of [{ tab_ids: [], title: '', color: 'red' }, { tab_ids: Array.from({ length: 33 }, (_, i) => i), title: '', color: 'red' }, { tab_ids: [1, 1], title: '', color: 'red' },
    { tab_ids: [1.5], title: '', color: 'red' }, { tab_ids: 'x', title: '', color: 'red' }, { tab_ids: [1], title: 5, color: 'red' }, { tab_ids: [1], title: '', color: 'orange' }, { tab_ids: [1], title: '', color: 'Red' },
    { tab_ids: [1], title: 'a'.repeat(65), color: 'red' }, { tab_ids: [1], title: '' }]) assert.equal(makeCommand('create_group', bad), null);
  assert.notEqual(makeCommand('create_group', { tab_ids: [1], title: '가'.repeat(64), color: 'red' }), null);
  assert.deepEqual(makeCommand('rename_group', { id: 2, title: ' 새 ' }), { type: 'rename_group', id: 2, title: '새' });
  assert.equal(makeCommand('rename_group', { id: 2, title: 'x'.repeat(65) }), null);
  assert.equal(makeCommand('rename_group', { id: 2 }), null);
  for (const color of ['grey', 'blue', 'red', 'yellow', 'green', 'pink', 'purple', 'cyan']) assert.deepEqual(makeCommand('set_group_color', { id: 1, color }), { type: 'set_group_color', id: 1, color });
  assert.equal(makeCommand('set_group_color', { id: 1, color: 'black' }), null);
  assert.equal(makeCommand('set_group_color', { id: -1, color: 'red' }), null);
  assert.deepEqual(makeCommand('omnibox_query', { input: '', generation: 0 }), { type: 'omnibox_query', input: '', generation: 0 });
  assert.deepEqual(makeCommand('omnibox_query', { input: '나루', generation: 12, q: 1 }), { type: 'omnibox_query', input: '나루', generation: 12 });
  assert.equal(makeCommand('omnibox_query', { input: 'a'.repeat(8193), generation: 1 }), null);
  assert.equal(makeCommand('omnibox_query', { input: '가'.repeat(2731), generation: 1 }), null);
  assert.notEqual(makeCommand('omnibox_query', { input: '가'.repeat(2730), generation: 1 }), null);
  for (const generation of [-1, 1.5, '1', undefined, 2 ** 60]) assert.equal(makeCommand('omnibox_query', { input: 'a', generation }), null);
  assert.deepEqual(makeCommand('navigate_search', { query: '  고양이 ' }), { type: 'navigate_search', query: '고양이' });
  assert.equal(makeCommand('navigate_search', { query: '   ' }), null);
  assert.equal(makeCommand('navigate_search', {}), null);
  assert.deepEqual(makeCommand('set_search_engine', { id: 'google' }), { type: 'set_search_engine', id: 'google' });
  for (const id of ['', 5, undefined, 'x'.repeat(65)]) assert.equal(makeCommand('set_search_engine', { id }), null);
  assert.deepEqual(makeCommand('find_start', { query: '찾기', match_case: true, z: 1 }), { type: 'find_start', query: '찾기', match_case: true });
  assert.notEqual(makeCommand('find_start', { query: 'a'.repeat(1024), match_case: false }), null);
  for (const bad of [{ query: '', match_case: false }, { query: 'a'.repeat(1025), match_case: false }, { query: 'a', match_case: 'yes' }, { query: 'a' }, { match_case: true }]) assert.equal(makeCommand('find_start', bad), null);
  for (const step of [-1, 0, 1]) assert.deepEqual(makeCommand('zoom', { step }), { type: 'zoom', step });
  for (const step of [2, -2, 0.5, '1', null, undefined, NaN]) assert.equal(makeCommand('zoom', { step }), null);
  assert.equal(makeCommand('move_tab', null), null);
  assert.equal(makeCommand('zoom'), null);
});

test('0.8 normalizePayload tolerates missing and garbage fields from older hosts', () => {
  const old = normalizePayload(payload());
  assert.deepEqual(old.groups, []);
  assert.deepEqual(old.closed, []);
  assert.equal(old.omnibox, null);
  assert.deepEqual(old.page, { zoom: 1, find: { query: '', active: 0, matches: 0 }, fullscreen: false });
  assert.deepEqual(old.browserSettings, { searchEngine: '', engines: [], error: '' });
  assert.equal(old.tabs[0].groupId, null);
  const garbage = normalizePayload({
    state: { tabs: [{ id: 1, group_id: 99 }, { id: 2, group_id: 'x' }, { id: 3, group_id: 5, pinned: true }, { id: 4, group_id: 5 }, null, { id: -1 }], groups: [null, { id: 5, title: 7, color: 'chartreuse', collapsed: 'yes' }, { id: 5, title: 'dup' }, { id: 'a' }, 4], closed: ['x', null, { title: 3, url: 4 }, { title: '닫음', url: 'https://c/', pinned: true }], active_id: 4 },
    omnibox: { generation: 'x', input: 5, suggestions: [null, 3, { kind: 'search' }, { kind: 'navigate' }, { kind: 'switch' }, { kind: 'navigate', url: 'https://ok/' }] },
    browser_settings: { search_engine: 4, engines: [null, { id: '' }, { id: 'g' }, { id: 'b', name: 'Bing' }], error: [] },
    page: { zoom: 'big', find: 'no', fullscreen: 'true' }
  });
  assert.deepEqual(garbage.tabs.map(tab => tab.groupId), [null, null, null, 5]);
  assert.deepEqual(garbage.groups, [{ id: 5, title: '', color: 'grey', collapsed: false }]);
  assert.equal(garbage.closed.length, 2);
  assert.equal(garbage.closed[1].pinned, true);
  assert.equal(garbage.omnibox.generation, null);
  assert.equal(garbage.omnibox.input, '');
  assert.deepEqual(garbage.omnibox.suggestions.map(item => item.url), ['https://ok/']);
  assert.deepEqual(garbage.browserSettings, { searchEngine: '', engines: [{ id: 'g', name: 'g' }, { id: 'b', name: 'Bing' }], error: '' });
  assert.deepEqual(garbage.page, { zoom: 1, find: { query: '', active: 0, matches: 0 }, fullscreen: false });
  for (const bad of [null, 5, 'x', [], { state: 3, page: [], omnibox: 'x', browser_settings: null }]) assert.doesNotThrow(() => normalizePayload(bad));
  const good = normalizePayload({ page: { zoom: 1.25, find: { query: 'a', active: 2, matches: 9 }, fullscreen: true } });
  assert.deepEqual(good.page, { zoom: 1.25, find: { query: 'a', active: 2, matches: 9 }, fullscreen: true });
  const rows = normalizePayload({ omnibox: { generation: 3, input: 'x', suggestions: [
    { action: 'Navigate', url: 'https://a/', title: 'A', source: 'bookmark' }, { kind: 'search', query: 'x', engine: 'google' }, { kind: 'switch_to_tab', id: 7, url: 'https://t/', title: 'T' }, { id: 8, url: 'https://u/' }] } }).omnibox.suggestions;
  assert.deepEqual(rows.map(item => [item.action, item.source]), [['navigate', 'bookmark'], ['search', 'default'], ['switch', 'tab'], ['switch', 'tab']]);
  assert.equal(rows[2].id, 7);
});

test('groups render as header rows with indented tabs, collapse hides members and pinned tabs come first', () => {
  const app = setup08();
  app.ui.render(groupPayload());
  const rows = app.node('tabs').children;
  assert.equal(rows.length, 6);
  assert.match(rows[0].children[0].attributes['aria-label'], /고정/);
  assert.match(rows[2].className, /group-row/);
  assert.equal(rows[2].attributes['data-group-color'], 'blue');
  assert.equal(rows[2].children[0].children[2].textContent, '작업');
  assert.equal(rows[2].children[0].children[3].textContent, '2');
  assert.equal(rows[2].children[0].attributes['aria-expanded'], 'true');
  assert.match(rows[3].className, /in-group/);
  assert.match(rows[4].className, /in-group/);
  assert.doesNotMatch(rows[5].className, /in-group/);
  assert.equal(rows[3].attributes['data-group-color'], 'blue');
  assert.match(rows[3].children[0].attributes['aria-label'], /작업 그룹/);
  rows[2].children[0].fire('click');
  assert.deepEqual(sent(app), [{ type: 'toggle_group_collapsed', id: 10 }]);
  assert.equal(rows[2].children[0].attributes['aria-expanded'], 'true', 'no optimistic flip: the host decides');
  const header = rows[2], member = rows[3];
  app.ui.render(groupPayload({}, { collapsed: true }));
  assert.equal(app.node('tabs').children[2], header);
  assert.equal(app.node('tabs').children[3], member);
  assert.equal(member.hidden, true);
  assert.equal(app.node('tabs').children[4].hidden, true);
  assert.equal(header.hidden, false);
  assert.equal(header.children[0].attributes['aria-expanded'], 'false');
  assert.match(header.className, /is-collapsed/);
  assert.equal(app.node('tabs').children[5].hidden, false);
  app.node('tab-filter').value = '그룹 둘째';
  app.node('tab-filter').fire('input');
  assert.equal(app.node('tabs').children[4].hidden, false);
  assert.equal(header.hidden, false);
  app.node('tab-filter').value = '마지막';
  app.node('tab-filter').fire('input');
  assert.equal(header.hidden, true);
  const reordered = groupPayload();
  reordered.state.tabs.push({ id: 6, title: '뒤늦게 고정', url: 'https://late.example/', pinned: true });
  app.node('tab-filter').value = '';
  app.ui.render(reordered);
  const order = app.node('tabs').children;
  assert.match(order[1].children[0].attributes['aria-label'], /뒤늦게 고정/);
  assert.equal(order.filter(row => /group-row/.test(row.className)).length, 1);
  app.ui.render(groupPayload({}, { title: '<img src=x onerror=alert(1)>' }));
  assert.equal(app.node('tabs').children[2].children[0].children[2].textContent, '<img src=x onerror=alert(1)>');
  app.ui.render(groupPayload({}, { title: '' }));
  assert.equal(app.node('tabs').children[2].children[0].children[2].textContent, '이름 없는 그룹');
});

test('tab and group context menus work from the keyboard button and right click', () => {
  const app = setup08();
  app.ui.render(groupPayload());
  const rows = app.node('tabs').children;
  const more = rows[1].children[2];
  assert.equal(more.attributes['aria-haspopup'], 'menu');
  assert.match(more.attributes['aria-label'], /탭 메뉴/);
  more.fire('click');
  assert.equal(app.node('tab-context-menu').hidden, false);
  assert.equal(more.attributes['aria-expanded'], 'true');
  assert.deepEqual(menuLabels(app), ['복제', '새 그룹에 추가', '고정', '닫기']);
  assert.equal(app.doc.activeElement, app.node('tab-context-menu').children[0]);
  assert.equal(app.node('tab-context-menu').fire('keydown', { key: 'ArrowDown' }).prevented, true);
  assert.equal(app.doc.activeElement, app.node('tab-context-menu').children[1]);
  app.node('tab-context-menu').fire('keydown', { key: 'ArrowUp' });
  app.node('tab-context-menu').fire('keydown', { key: 'ArrowUp' });
  assert.equal(app.doc.activeElement, app.node('tab-context-menu').children.at(-1));
  app.node('tab-context-menu').fire('keydown', { key: 'Escape' });
  assert.equal(app.node('tab-context-menu').hidden, true);
  assert.equal(app.doc.activeElement, more);
  assert.equal(more.attributes['aria-expanded'], 'false');
  more.fire('click');
  clickMenu(app, '복제');
  assert.deepEqual(sent(app).at(-1), { type: 'duplicate_tab', id: 2 });
  assert.equal(app.node('tab-context-menu').hidden, true);
  assert.equal(rows[1].fire('contextmenu', { clientX: 20, clientY: 30 }).prevented, true);
  assert.equal(app.node('tab-context-menu').hidden, false);
  clickMenu(app, '새 그룹에 추가');
  assert.deepEqual(sent(app).at(-1), { type: 'create_group', tab_ids: [2], title: '새 그룹', color: 'blue' });
  rows[1].fire('contextmenu', {});
  clickMenu(app, '닫기');
  assert.deepEqual(sent(app).at(-1), { type: 'close_tab', id: 2 });
  rows[2].fire('contextmenu', {});
  assert.equal(menuLabels(app)[0], '이름 바꾸기');
  rows[3].fire('contextmenu', {});
  assert.ok(menuLabels(app).includes('그룹에서 빼기'));
  clickMenu(app, '그룹에서 빼기');
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 3, before: 5 });
  rows[4].children[2].fire('click');
  clickMenu(app, '그룹에서 빼기');
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 4, before: 5 });
  rows[0].fire('contextmenu', {});
  assert.deepEqual(menuLabels(app), ['복제', '새 그룹에 추가', '고정 해제', '닫기']);
  const items = app.node('tab-context-menu').children;
  assert.equal(items[1].disabled, true);
  assert.equal(items[3].disabled, true);
  app.doc.fire('pointerdown', { target: new Element('div', app.doc) });
  assert.equal(app.node('tab-context-menu').hidden, true);
});

test('pinning from the menu activates a background tab first, then toggles', () => {
  const app = setup08();
  app.ui.render(groupPayload());
  app.node('tabs').children[5].fire('contextmenu', {});
  clickMenu(app, '고정');
  assert.deepEqual(sent(app), [{ type: 'activate', id: 5 }, { type: 'toggle_pin' }]);
  app.node('tabs').children[1].fire('contextmenu', {});
  clickMenu(app, '고정');
  assert.deepEqual(sent(app).slice(2), [{ type: 'toggle_pin' }]);
});

test('group menu renames, recolors, ungroups and closes', () => {
  const app = setup08();
  app.ui.render(groupPayload());
  const header = app.node('tabs').children[2];
  assert.match(header.children[2].attributes['aria-label'], /작업 그룹 메뉴/);
  header.children[2].fire('click');
  assert.deepEqual(menuLabels(app), ['이름 바꾸기', '회색', '파랑 ✓', '빨강', '노랑', '초록', '분홍', '보라', '청록', '그룹 해제', '그룹 닫기']);
  const radios = app.node('tab-context-menu').children.filter(node => node.attributes.role === 'menuitemradio');
  assert.equal(radios.length, 8);
  assert.equal(radios[1].attributes['aria-checked'], 'true');
  assert.equal(radios[0].attributes['aria-checked'], 'false');
  radios[2].fire('click');
  assert.deepEqual(sent(app).at(-1), { type: 'set_group_color', id: 10, color: 'red' });
  header.fire('contextmenu', {});
  clickMenu(app, '그룹 해제');
  assert.deepEqual(sent(app).at(-1), { type: 'ungroup', id: 10 });
  header.fire('contextmenu', {});
  clickMenu(app, '그룹 닫기');
  assert.deepEqual(sent(app).at(-1), { type: 'close_group', id: 10 });
  header.fire('contextmenu', {});
  clickMenu(app, '이름 바꾸기');
  const input = header.children[1];
  assert.equal(input.hidden, false);
  assert.equal(header.children[0].hidden, true);
  assert.equal(input.value, '작업');
  assert.equal(app.doc.activeElement, input);
  app.ui.render(groupPayload());
  assert.equal(input.hidden, false);
  input.value = '  새 이름 ';
  input.fire('keydown', { key: 'Enter', isComposing: true });
  assert.equal(sent(app).at(-1).type, 'close_group');
  input.fire('keydown', { key: 'Enter' });
  assert.deepEqual(sent(app).at(-1), { type: 'rename_group', id: 10, title: '새 이름' });
  assert.equal(input.hidden, true);
  assert.equal(header.children[0].hidden, false);
  header.fire('contextmenu', {});
  clickMenu(app, '이름 바꾸기');
  input.fire('keydown', { key: 'Escape' });
  assert.equal(input.hidden, true);
  assert.equal(sent(app).at(-1).type, 'rename_group');
  assert.equal(sent(app).filter(item => item.type === 'rename_group').length, 1);
});

test('planMove only reports real changes and predicts group joining', () => {
  const tabs = normalizePayload(groupPayload()).tabs;
  assert.equal(planMove(tabs, 99, null), null);
  assert.equal(planMove(tabs, 2, 2), null);
  assert.equal(planMove(tabs, 2, 12345), null);
  assert.deepEqual(planMove(tabs, 2, 3), { id: 2, before: 3, changed: false });
  assert.equal(planMove(tabs, 2, 4).changed, true);
  assert.equal(planMove(tabs, 3, 4).changed, false);
  assert.equal(planMove(tabs, 3, 5).changed, true);
  assert.equal(planMove(tabs, 5, null).changed, false);
  assert.equal(planMove(tabs, 2, null).changed, true);
});

test('dragging a tab sends move_tab with the next tab as before and suppresses the click', () => {
  const app = setup08();
  app.ui.render({ state: { tabs: [1, 2, 3].map(id => ({ id, title: 'T' + id, url: 'https://t' + id + '/', pinned: false })), active_id: 1, bookmarks: [] } });
  layoutRows(app);
  const [r1, r2, r3] = app.node('tabs').children;
  r1.fire('pointerdown', { button: 0, clientY: 15 });
  app.doc.fire('pointermove', { clientY: 17 });
  assert.equal(app.doc.body.attributes['data-dragging'], undefined);
  app.doc.fire('pointermove', { clientY: 50 });
  assert.equal(app.doc.body.attributes['data-dragging'], 'true');
  assert.match(r3.className, /drop-before/);
  assert.match(r1.className, /is-dragging/);
  app.doc.fire('pointerup', { clientY: 50 });
  assert.deepEqual(sent(app), [{ type: 'move_tab', id: 1, before: 3 }]);
  assert.equal(app.doc.body.attributes['data-dragging'], undefined);
  assert.doesNotMatch(r3.className, /drop-before/);
  r1.children[0].fire('click');
  assert.equal(sent(app).length, 1, 'the click that ends a drag must not activate the tab');
  r1.children[0].fire('click');
  assert.deepEqual(sent(app).at(-1), { type: 'activate', id: 1 });
  r1.fire('pointerdown', { button: 0, clientY: 15 });
  app.doc.fire('pointermove', { clientY: 200 });
  assert.match(r3.className, /drop-after/);
  app.doc.fire('pointerup', { clientY: 200 });
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 1, before: null });
  const count = sent(app).length;
  r2.fire('pointerdown', { button: 0, clientY: 45 });
  app.doc.fire('pointermove', { clientY: 50 });
  app.doc.fire('pointerup', { clientY: 50 });
  r2.fire('pointerdown', { button: 0, clientY: 45 });
  app.doc.fire('pointermove', { clientY: 46 });
  app.doc.fire('pointerup', { clientY: 46 });
  r2.fire('pointerdown', { button: 2, clientY: 45 });
  app.doc.fire('pointermove', { clientY: 200 });
  app.doc.fire('pointerup', { clientY: 200 });
  r2.fire('pointerdown', { button: 0, clientY: 45, target: { closest: () => ({}) } });
  app.doc.fire('pointermove', { clientY: 200 });
  app.doc.fire('pointerup', { clientY: 200 });
  assert.equal(sent(app).length, count);
  r1.fire('pointerdown', { button: 0, clientY: 15 });
  app.doc.fire('pointermove', { clientY: 80 });
  app.doc.fire('keydown', { key: 'Escape' });
  app.doc.fire('pointerup', { clientY: 80 });
  assert.equal(sent(app).length, count);
  assert.equal(r2.children[0].fire('keydown', { key: 'ArrowUp', altKey: true }).prevented, true);
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 2, before: 1 });
  r2.children[0].fire('keydown', { key: 'ArrowDown', altKey: true });
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 2, before: null });
  const n = sent(app).length;
  r3.children[0].fire('keydown', { key: 'ArrowDown', altKey: true });
  assert.equal(sent(app).length, n);
});

test('dragging respects pinned zones and group boundaries', () => {
  const app = setup08();
  app.ui.render(groupPayload());
  layoutRows(app);
  const rows = app.node('tabs').children;
  rows[0].fire('pointerdown', { button: 0, clientY: 10 });
  app.doc.fire('pointermove', { clientY: 500 });
  app.doc.fire('pointerup', { clientY: 500 });
  assert.equal(sent(app).length, 0);
  rows[5].fire('pointerdown', { button: 0, clientY: 165 });
  app.doc.fire('pointermove', { clientY: 65 });
  app.doc.fire('pointerup', { clientY: 65 });
  assert.deepEqual(sent(app), [{ type: 'move_tab', id: 5, before: 3 }]);
  rows[1].fire('pointerdown', { button: 0, clientY: 45 });
  app.doc.fire('pointermove', { clientY: 130 });
  app.doc.fire('pointerup', { clientY: 130 });
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 2, before: 4 });
  rows[4].fire('pointerdown', { button: 0, clientY: 135 });
  app.doc.fire('pointermove', { clientY: 400 });
  app.doc.fire('pointerup', { clientY: 400 });
  assert.deepEqual(sent(app).at(-1), { type: 'move_tab', id: 4, before: null });
  const count = sent(app).length;
  app.node('tab-filter').value = '일반';
  rows[1].fire('pointerdown', { button: 0, clientY: 45 });
  app.doc.fire('pointermove', { clientY: 300 });
  app.doc.fire('pointerup', { clientY: 300 });
  assert.equal(sent(app).length, count);
});

function omniRows() {
  return [
    { kind: 'navigate', url: 'https://ex.com/', title: 'https://ex.com/', source: 'default' },
    { kind: 'search', query: 'ex', source: 'default' },
    { kind: 'switch', id: 7, url: 'https://example.com/', title: '예제', source: 'tab' }
  ];
}
function typeInto(app, value) {
  const address = app.node('address');
  address.focus();
  address.value = value;
  address.fire('input');
}
function answer(app, generation, input, suggestions = omniRows()) { app.ui.render(payload({ omnibox: { generation, input, suggestions } })); }

test('omnibox debounces 120 ms, increments generation and renders an accessible listbox', () => {
  const app = setup08();
  app.ui.render(payload());
  typeInto(app, 'e');
  typeInto(app, 'ex');
  assert.deepEqual(app.t.timers.map(item => [item.ms, item.live]), [[120, false], [120, true]]);
  assert.equal(sent(app).length, 0);
  app.t.flush();
  assert.deepEqual(sent(app), [{ type: 'omnibox_query', input: 'ex', generation: 1 }]);
  typeInto(app, 'exa');
  app.t.flush();
  assert.deepEqual(sent(app).at(-1), { type: 'omnibox_query', input: 'exa', generation: 2 });
  answer(app, 2, 'exa');
  const list = app.node('omnibox-list');
  assert.equal(list.hidden, false);
  assert.equal(list.children.length, 3);
  assert.deepEqual(list.children.map(option => option.attributes.role), ['option', 'option', 'option']);
  assert.deepEqual(list.children.map(option => option.id), ['omnibox-option-0', 'omnibox-option-1', 'omnibox-option-2']);
  assert.equal(app.node('address').attributes['aria-expanded'], 'true');
  assert.equal(list.children[1].children[1].textContent, '"ex" 검색');
  assert.equal(list.children[2].children.at(-1).textContent, '탭으로 전환');
  typeInto(app, '   ');
  assert.equal(app.t.flush(), 0);
  assert.equal(list.hidden, true);
  typeInto(app, '');
  assert.equal(list.hidden, true);
  assert.equal(sent(app).length, 2);
});

test('omnibox rejects stale generations and results for text that is no longer in the field', () => {
  const app = setup08();
  app.ui.render(payload());
  typeInto(app, 'ex');
  app.t.flush();
  answer(app, 0, 'ex');
  assert.equal(app.node('omnibox-list').hidden, true, 'older generation');
  answer(app, 2, 'ex');
  assert.equal(app.node('omnibox-list').hidden, true, 'newer than anything sent');
  answer(app, 1, 'e');
  assert.equal(app.node('omnibox-list').hidden, true, 'input differs from the field');
  answer(app, 1, 'ex');
  assert.equal(app.node('omnibox-list').hidden, false);
  typeInto(app, 'exa');
  assert.equal(app.node('omnibox-list').hidden, true);
  answer(app, 1, 'ex');
  assert.equal(app.node('omnibox-list').hidden, true);
  app.t.flush();
  answer(app, 1, 'exa');
  assert.equal(app.node('omnibox-list').hidden, true, 'reply to an earlier request');
  answer(app, 2, 'exa');
  assert.equal(app.node('omnibox-list').hidden, false);
  typeInto(app, 'exam');
  answer(app, 2, 'exa');
  assert.equal(app.node('omnibox-list').hidden, true);
  app.t.flush();
  app.node('address-form').fire('submit');
  answer(app, 3, 'exam');
  assert.equal(app.node('omnibox-list').hidden, true);
  const other = setup08();
  other.ui.render(payload());
  other.node('address').value = 'ex';
  other.node('address').fire('input');
  other.t.flush();
  answer(other, 1, 'ex');
  assert.equal(other.node('omnibox-list').hidden, true, 'unfocused field');
  other.node('address').focus();
  other.ui.render(payload({ omnibox: { generation: 1, input: 'ex', suggestions: 'nope' } }));
  assert.equal(other.node('omnibox-list').hidden, true);
});

test('omnibox arrow keys stop at both ends and Enter runs the selected row', () => {
  const app = setup08();
  app.ui.render(payload());
  typeInto(app, 'ex');
  app.t.flush();
  answer(app, 1, 'ex');
  const address = app.node('address'), list = app.node('omnibox-list');
  const key = (name, extra = {}) => address.fire('keydown', { key: name, ...extra });
  assert.equal(address.attributes['aria-activedescendant'], undefined);
  assert.equal(key('ArrowDown').prevented, true);
  assert.equal(address.attributes['aria-activedescendant'], 'omnibox-option-0');
  key('ArrowDown'); key('ArrowDown'); key('ArrowDown'); key('ArrowDown');
  assert.equal(address.attributes['aria-activedescendant'], 'omnibox-option-2');
  assert.deepEqual(list.children.map(option => option.attributes['aria-selected']), ['false', 'false', 'true']);
  key('ArrowUp'); key('ArrowUp'); key('ArrowUp'); key('ArrowUp');
  assert.equal(address.attributes['aria-activedescendant'], undefined);
  assert.deepEqual(list.children.map(option => option.attributes['aria-selected']), ['false', 'false', 'false']);
  key('ArrowDown'); key('ArrowDown');
  assert.equal(key('Enter').prevented, true);
  assert.deepEqual(sent(app).at(-1), { type: 'navigate_search', query: 'ex' });
  assert.equal(list.hidden, true);
  assert.equal(app.doc.activeElement, null);
  typeInto(app, 'ex'); app.t.flush(); answer(app, 3, 'ex');
  key('ArrowDown'); key('ArrowDown'); key('ArrowDown');
  key('Enter');
  assert.deepEqual(sent(app).at(-1), { type: 'activate', id: 7 });
  typeInto(app, 'ex'); app.t.flush(); answer(app, 5, 'ex');
  key('ArrowDown');
  key('Enter');
  assert.deepEqual(sent(app).at(-1), { type: 'navigate', input: 'https://ex.com/' });
  typeInto(app, 'ex'); app.t.flush(); answer(app, 7, 'ex');
  const option = list.children[2];
  assert.equal(option.fire('pointerdown').prevented, true);
  option.fire('click');
  assert.deepEqual(sent(app).at(-1), { type: 'activate', id: 7 });
});

test('omnibox Enter without a selection keeps the existing navigate flow and the selected index is re-checked', () => {
  const app = setup08();
  app.ui.render(payload());
  typeInto(app, 'ex');
  app.t.flush();
  answer(app, 1, 'ex');
  const address = app.node('address');
  const before = sent(app).length;
  assert.equal(address.fire('keydown', { key: 'Enter' }).prevented, undefined);
  assert.equal(sent(app).length, before);
  address.value = ' ex ';
  assert.equal(app.node('address-form').fire('submit').prevented, true);
  assert.deepEqual(sent(app).at(-1), { type: 'navigate', input: 'ex' });
  typeInto(app, 'ex'); app.t.flush(); answer(app, 3, 'ex');
  address.fire('keydown', { key: 'ArrowDown' }); address.fire('keydown', { key: 'ArrowDown' }); address.fire('keydown', { key: 'ArrowDown' });
  assert.equal(address.attributes['aria-activedescendant'], 'omnibox-option-2');
  typeInto(app, 'exa');
  const count = sent(app).length;
  assert.equal(address.fire('keydown', { key: 'Enter' }).prevented, undefined);
  assert.equal(sent(app).length, count);
  app.t.flush(); answer(app, 4, 'exa', omniRows().slice(0, 1));
  assert.equal(address.attributes['aria-activedescendant'], undefined);
  address.fire('keydown', { key: 'Enter' });
  assert.equal(sent(app).length, count + 1);
  assert.equal(sent(app).at(-1).type, 'omnibox_query');
});

test('omnibox ignores Enter and arrows while an IME is composing', () => {
  const app = setup08();
  app.ui.render(payload());
  typeInto(app, '나루');
  app.t.flush();
  answer(app, 1, '나루');
  const address = app.node('address');
  address.fire('keydown', { key: 'ArrowDown' });
  const count = sent(app).length;
  assert.equal(address.fire('keydown', { key: 'Enter', isComposing: true }).prevented, undefined);
  assert.equal(address.fire('keydown', { key: 'Enter', keyCode: 229 }).prevented, undefined);
  address.fire('keydown', { key: 'ArrowDown', isComposing: true });
  address.fire('keydown', { key: 'Escape', isComposing: true });
  assert.equal(sent(app).length, count);
  assert.equal(address.attributes['aria-activedescendant'], 'omnibox-option-0');
  assert.equal(app.node('omnibox-list').hidden, false);
  address.fire('compositionstart');
  app.node('address-form').fire('submit');
  assert.equal(sent(app).length, count, 'a submit during composition is ignored');
  address.fire('compositionend');
  address.fire('keydown', { key: 'Enter' });
  assert.deepEqual(sent(app).at(-1), { type: 'navigate', input: 'https://ex.com/' });
});

test('omnibox Escape closes the list first, then restores the address; Tab accepts the first row', () => {
  const app = setup08();
  app.ui.render(payload());
  typeInto(app, 'ex');
  app.t.flush();
  answer(app, 1, 'ex');
  const address = app.node('address');
  address.fire('keydown', { key: 'Escape' });
  assert.equal(app.node('omnibox-list').hidden, true);
  assert.equal(address.value, 'ex');
  assert.equal(app.doc.activeElement, address);
  address.fire('keydown', { key: 'ArrowDown' });
  assert.equal(app.node('omnibox-list').hidden, false);
  address.fire('keydown', { key: 'Escape' });
  address.fire('keydown', { key: 'Escape' });
  assert.equal(address.value, 'https://example.com/');
  assert.equal(app.doc.activeElement, null);
  typeInto(app, 'ex'); app.t.flush(); answer(app, 3, 'ex');
  assert.equal(address.fire('keydown', { key: 'Tab' }).prevented, true);
  assert.equal(address.value, 'https://ex.com/');
  assert.equal(app.doc.activeElement, address);
  assert.equal(app.t.flush(), 1);
  assert.deepEqual(sent(app).at(-1), { type: 'omnibox_query', input: 'https://ex.com/', generation: 4 });
  assert.equal(address.fire('keydown', { key: 'Tab', shiftKey: true }).prevented, undefined);
});

test('find bar opens with Ctrl+F, searches, steps with Enter and F3, toggles case and closes with Escape', () => {
  const app = setup08();
  app.ui.render(payload());
  assert.equal(app.node('find-bar').hidden, true);
  assert.equal(app.doc.fire('keydown', { key: 'f', ctrlKey: true }).prevented, true);
  assert.equal(app.node('find-bar').hidden, false);
  assert.equal(app.doc.activeElement, app.node('find-input'));
  assert.equal(app.node('find-input').selected, true);
  const input = app.node('find-input');
  input.value = 'abc';
  input.fire('input');
  assert.deepEqual(sent(app), [{ type: 'find_start', query: 'abc', match_case: false }]);
  assert.equal(input.fire('keydown', { key: 'Enter' }).prevented, true);
  assert.equal(sent(app).at(-1).type, 'find_next');
  input.fire('keydown', { key: 'Enter', shiftKey: true });
  assert.equal(sent(app).at(-1).type, 'find_previous');
  input.fire('keydown', { key: 'Enter', isComposing: true });
  assert.equal(sent(app).length, 3);
  assert.equal(app.doc.fire('keydown', { key: 'F3' }).prevented, true);
  assert.equal(sent(app).at(-1).type, 'find_next');
  app.doc.fire('keydown', { key: 'F3', shiftKey: true });
  assert.equal(sent(app).at(-1).type, 'find_previous');
  app.node('find-next').fire('click');
  assert.equal(sent(app).at(-1).type, 'find_next');
  app.node('find-prev').fire('click');
  assert.equal(sent(app).at(-1).type, 'find_previous');
  input.value = 'abcd';
  input.fire('keydown', { key: 'Enter' });
  assert.deepEqual(sent(app).at(-1), { type: 'find_start', query: 'abcd', match_case: false });
  app.node('find-case').fire('click');
  assert.equal(app.node('find-case').attributes['aria-pressed'], 'true');
  assert.deepEqual(sent(app).at(-1), { type: 'find_start', query: 'abcd', match_case: true });
  app.ui.render(payload({ page: { find: { query: 'abcd', active: 2, matches: 5 } } }));
  assert.equal(app.node('find-count').textContent, '2/5');
  app.ui.render(payload({ page: { find: { query: 'abcd', active: 0, matches: 0 } } }));
  assert.equal(app.node('find-count').textContent, '결과 없음');
  app.ui.render(payload({ page: { find: { query: 'old', active: 1, matches: 4 } } }));
  assert.equal(app.node('find-count').textContent, '');
  input.selected = false;
  app.doc.fire('keydown', { key: 'F', ctrlKey: true });
  assert.equal(input.selected, true);
  input.value = '';
  input.fire('input');
  assert.equal(sent(app).at(-1).type, 'find_stop');
  assert.equal(app.node('find-bar').hidden, false);
  input.value = 'x';
  input.fire('input');
  assert.equal(app.doc.fire('keydown', { key: 'Escape', target: input }).prevented, true);
  assert.equal(sent(app).at(-1).type, 'find_stop');
  assert.equal(app.node('find-bar').hidden, true);
  const count = sent(app).length;
  app.doc.fire('keydown', { key: 'F3' });
  app.doc.fire('keydown', { key: 'Escape' });
  assert.equal(sent(app).length, count, 'F3 and Esc do nothing while the bar is closed');
  app.doc.fire('keydown', { key: 'f', ctrlKey: true });
  app.node('find-close').fire('click');
  assert.equal(sent(app).at(-1).type, 'find_stop');
  assert.equal(app.node('find-bar').hidden, true);
});

test('find bar closes quietly when the tab changes and exposes host hooks', () => {
  const app = setup08();
  app.ui.render(payload());
  app.ui.openFind();
  app.node('find-input').value = 'abc';
  app.node('find-input').fire('input');
  const count = sent(app).length;
  const two = id => ({ state: { tabs: [{ id: 7, title: '예제', url: 'https://example.com/' }, { id: 8, title: '다른', url: id }], active_id: 8 } });
  app.ui.render(two('https://other.example/'));
  assert.equal(app.node('find-bar').hidden, true);
  assert.equal(sent(app).length, count, 'the host already stopped; nothing is sent');
  app.ui.openFind();
  app.node('find-input').value = 'abc';
  app.node('find-input').fire('input');
  app.ui.render(two('https://moved.example/'));
  assert.equal(app.node('find-bar').hidden, false);
  app.node('find-input').fire('keydown', { key: 'Enter' });
  assert.equal(sent(app).at(-1).type, 'find_start');
  const n0 = sent(app).length;
  app.ui.closeFind();
  assert.equal(app.node('find-bar').hidden, true);
  assert.equal(sent(app).length, n0);
  const offline = setup(false);
  offline.ui.render(payload());
  assert.equal(offline.ui.openFind(), false);
  assert.equal(offline.node('find-bar').hidden, true);
  app.ui.setSurface('full', '설정');
  const n = sent(app).length;
  app.doc.fire('keydown', { key: 'f', ctrlKey: true });
  app.doc.fire('keydown', { key: 'p', ctrlKey: true });
  app.doc.fire('keydown', { key: '=', ctrlKey: true });
  assert.equal(sent(app).length, n);
  assert.equal(app.node('find-bar').hidden, true);
});

test('zoom badge appears off 100 percent, resets on click, and zoom shortcuts send steps', () => {
  const app = setup08();
  app.ui.render(payload());
  assert.equal(app.node('zoom-badge').hidden, true);
  app.ui.render(payload({ page: { zoom: 1.25 } }));
  assert.equal(app.node('zoom-badge').hidden, false);
  assert.equal(app.node('zoom-badge').textContent, '125%');
  assert.match(app.node('zoom-badge').attributes['aria-label'], /125%/);
  app.ui.render(payload({ page: { zoom: 0.5 } }));
  assert.equal(app.node('zoom-badge').textContent, '50%');
  app.node('zoom-badge').fire('click');
  assert.deepEqual(sent(app), [{ type: 'zoom', step: 0 }]);
  app.ui.render(payload({ page: { zoom: 1.00001 } }));
  assert.equal(app.node('zoom-badge').hidden, true);
  const keys = [[{ key: '=', ctrlKey: true }, 1], [{ key: '+', ctrlKey: true, shiftKey: true }, 1], [{ key: '+', ctrlKey: true }, 1], [{ key: '-', ctrlKey: true }, -1], [{ key: '0', ctrlKey: true }, 0]];
  for (const [event, step] of keys) {
    assert.equal(app.doc.fire('keydown', event).prevented, true);
    assert.deepEqual(sent(app).at(-1), { type: 'zoom', step });
  }
  assert.equal(app.doc.fire('keydown', { key: '-', ctrlKey: true, shiftKey: true }).prevented, undefined);
  assert.equal(app.doc.fire('keydown', { key: '=', ctrlKey: true, altKey: true }).prevented, undefined);
  assert.equal(app.doc.fire('keydown', { key: '=' }).prevented, undefined);
  const offline = setup(false);
  offline.ui.render(payload({ page: { zoom: 2 } }));
  assert.equal(offline.node('zoom-badge').disabled, true);
});

test('print shortcuts and the profile menu items send print and print_pdf', () => {
  const app = setup08();
  app.ui.render(payload());
  assert.equal(app.node('print').disabled, false);
  assert.equal(app.node('print-pdf').disabled, false);
  assert.equal(app.doc.fire('keydown', { key: 'p', ctrlKey: true }).prevented, true);
  app.node('print').fire('click');
  app.node('print-pdf').fire('click');
  assert.deepEqual(sent(app), [{ type: 'print' }, { type: 'print' }, { type: 'print_pdf' }]);
  app.ui.render({ state: { tabs: [{ id: 1, title: '시작', url: 'naru://start' }], active_id: 1 } });
  assert.equal(app.node('print').disabled, true);
  assert.equal(app.node('print-pdf').disabled, true);
  const n = sent(app).length;
  app.doc.fire('keydown', { key: 'p', ctrlKey: true });
  assert.equal(sent(app).length, n);
  assert.equal(setup(false).node('print').disabled, true);
});

test('closed-tab button follows state.closed and Ctrl+Shift+T restores', () => {
  const app = setup08();
  app.ui.render(payload());
  const button = app.node('restore-closed-tab');
  assert.equal(button.disabled, true);
  assert.equal(button.attributes['aria-label'], '최근 닫은 탭 다시 열기');
  const before = sent(app).length;
  assert.equal(app.doc.fire('keydown', { key: 'T', ctrlKey: true, shiftKey: true }).prevented, undefined);
  assert.equal(sent(app).length, before, 'nothing to restore, nothing sent');
  const withClosed = payload();
  withClosed.state.closed = [{ title: '오래됨', url: 'https://old/' }, { title: '방금 닫음', url: 'https://new/', pinned: false, index: 2, group_id: null, closed_at_ms: 5 }];
  app.ui.render(withClosed);
  assert.equal(button.disabled, false);
  assert.match(button.attributes['aria-label'], /방금 닫음/);
  assert.match(button.title, /방금 닫음/);
  button.fire('click');
  assert.deepEqual(sent(app).at(-1), { type: 'restore_closed_tab' });
  assert.equal(app.doc.fire('keydown', { key: 'T', ctrlKey: true, shiftKey: true }).prevented, true);
  assert.deepEqual(sent(app).slice(-2), [{ type: 'restore_closed_tab' }, { type: 'restore_closed_tab' }]);
  app.ui.render(payload());
  assert.equal(button.disabled, true);
  assert.equal(setup(false).node('restore-closed-tab').disabled, true);
});

test('page fullscreen hides the toolbar, sidebar and panels, and shows them again afterwards', () => {
  const app = setup08();
  app.ui.render(payload());
  app.ui.openFind();
  assert.equal(app.node('toolbar').hidden, false);
  assert.equal(app.node('sidebar').hidden, false);
  app.ui.render(payload({ page: { fullscreen: true } }));
  assert.equal(app.doc.body.attributes['data-page-fullscreen'], 'true');
  assert.equal(app.node('toolbar').hidden, true);
  assert.equal(app.node('sidebar').hidden, true);
  assert.equal(app.node('start-dashboard').hidden, true);
  assert.equal(app.node('find-bar').hidden, true);
  app.ui.render(payload({ page: { fullscreen: false } }));
  assert.equal(app.doc.body.attributes['data-page-fullscreen'], 'false');
  assert.equal(app.node('toolbar').hidden, false);
  assert.equal(app.node('sidebar').hidden, false);
  assert.equal(app.node('find-bar').hidden, false);
  const css = fs.readFileSync(path.join(__dirname, '..', 'ui', 'shell.css'), 'utf8');
  assert.match(css, /data-page-fullscreen="true"\][^{]*\.toolbar/);
});

test('browser settings expose the search engine selector and the new settings category', () => {
  const app = setupFeatures();
  const engines = [{ id: 'duckduckgo', name: 'DuckDuckGo' }, { id: 'google', name: 'Google' }, { id: 'naver', name: '네이버' }];
  app.ui.render(payload({ browser_settings: { search_engine: 'google', engines, error: '' } }));
  const select = app.node('search-engine');
  assert.deepEqual(select.children.map(option => [option.value, option.textContent]), [['duckduckgo', 'DuckDuckGo'], ['google', 'Google'], ['naver', '네이버']]);
  assert.equal(select.value, 'google');
  assert.equal(select.disabled, false);
  assert.equal(app.node('search-engine-error').hidden, true);
  select.value = 'naver';
  select.fire('change');
  assert.deepEqual(app.messages.at(-1), { type: 'set_search_engine', id: 'naver' });
  app.ui.render(payload({ browser_settings: { search_engine: 'google', engines, error: '저장하지 못했습니다.' } }));
  assert.equal(select.value, 'google');
  assert.equal(app.node('search-engine-error').textContent, '저장하지 못했습니다.');
  assert.equal(app.node('search-engine-error').hidden, false);
  assert.equal(select.children.length, 3);
  app.ui.render(payload());
  assert.equal(select.disabled, true);
  app.node('settings-browser').fire('click');
  assert.deepEqual(app.messages.slice(-2), [{ type: 'feature_panel', panel: 'ai', full_page: true }, { type: 'ai_status' }]);
  app.featureUI.render(featurePayload({ full_page: true }));
  assert.equal(app.node('settings-title').textContent, '브라우저');
  assert.equal(app.node('browser-settings').hidden, false);
  assert.equal(app.node('settings-browser').attributes['aria-current'], 'page');
  assert.equal(app.node('ai-service-settings').hidden, true);
  app.node('settings-models').fire('click');
  app.featureUI.render(featurePayload({ full_page: true }));
  assert.equal(app.node('browser-settings').hidden, true);
});

test('shell.html carries the 0.8 controls with accessible names', () => {
  const html = fs.readFileSync(path.join(__dirname, '..', 'ui', 'shell.html'), 'utf8');
  for (const id of ['omnibox-list', 'zoom-badge', 'find-bar', 'find-input', 'find-count', 'find-prev', 'find-next', 'find-case', 'find-close', 'restore-closed-tab', 'tab-context-menu', 'print', 'print-pdf', 'search-engine', 'browser-settings', 'settings-browser']) assert.match(html, new RegExp('id="' + id + '"'), id);
  assert.match(html, /id="omnibox-list"[^>]*role="listbox"/);
  assert.match(html, /id="address"[^>]*role="combobox"[^>]*aria-controls="omnibox-list"/);
  for (const id of ['zoom-badge', 'find-prev', 'find-next', 'find-case', 'find-close', 'restore-closed-tab', 'print', 'print-pdf']) assert.match(html, new RegExp('id="' + id + '"[^>]*aria-label="[^"]+"'), id);
  assert.match(html, /id="find-bar"[^>]*role="search"/);
  assert.match(html, /id="find-input"[^>]*aria-label=/);
  assert.match(html, /id="search-engine"[^>]*aria-labelledby=/);
});

test('shell_layout tells the host when shell popups reach into the page area', () => {
  const app = setup08();
  app.ui.render(payload());
  assert.deepEqual(app.layouts, [], 'nothing is sent while no popup is open');
  typeInto(app, 'ex');
  app.t.flush();
  answer(app, 1, 'ex');
  assert.equal(app.node('omnibox-list').hidden, false);
  assert.deepEqual(app.layouts.at(-1), { type: 'shell_layout', overlay: true, top_inset: 0 });
  typeInto(app, '');
  assert.deepEqual(app.layouts.at(-1), { type: 'shell_layout', overlay: false, top_inset: 0 });
  const count = app.layouts.length;
  app.ui.render(payload());
  assert.equal(app.layouts.length, count, 'unchanged layouts are not resent');
  assert.equal(app.ui.openFind(), true);
  assert.equal(app.layouts.at(-1).overlay, false);
  assert.ok(app.layouts.at(-1).top_inset > 0 && app.layouts.at(-1).top_inset <= 160, 'the find bar pushes the page down');
  assert.deepEqual(makeCommand('shell_layout', { overlay: true, top_inset: 161 }), null);
  assert.deepEqual(makeCommand('shell_layout', { overlay: 'yes', top_inset: 0 }), null);
});
