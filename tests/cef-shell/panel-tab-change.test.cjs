'use strict';
// "탭 전환 시 대화": keep the panel conversation (default) or give each tab its own unsaved 곁대화.
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const { PAGES, PANEL_TAB_KEY } = require('../../cef-host/extension/pages.js');

const flush = async () => { for (let i = 0; i < 8; i += 1) await new Promise(setImmediate); };
const KEY = 'naru.panel.tabChange';
const summary = (id, extra = {}) => ({ id, status: 'idle', last_row_id: 0, transcript_revision: 0, subagents: [], queued: [], todos: [], ...extra });
const model = { provider: 'openai-codex', model: 'gpt-x' };
const conv = (id, title, extra = {}) => ({ id, title, ...model, runtime: 'v1', ...extra });
function host(active, extra = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  ai.workspace.active_id = active;
  ai.workspace.conversations = [conv('p1', '부모'), conv('s1', '곁질문', { side_chat_parent_id: 'p1' })];
  return { ...ai, ...model, session: summary(active, extra) };
}

function fakeStorage(initial = {}) {
  const data = { ...initial };
  const listeners = new Set();
  const store = {
    data, listeners, sets: [], fail: false,
    local: {
      get: async (keys) => { if (store.fail) throw new Error('unavailable'); const out = {}; for (const k of [].concat(keys)) if (k in data) out[k] = data[k]; return out; },
      set: async (items) => {
        if (store.fail) throw new Error('unavailable');
        const changes = {};
        for (const [k, v] of Object.entries(items)) { changes[k] = { oldValue: data[k], newValue: v }; data[k] = v; }
        store.sets.push(items);
        for (const fn of listeners) fn(changes, 'local');
      },
    },
    onChanged: { addListener: (fn) => listeners.add(fn), removeListener: (fn) => listeners.delete(fn) },
  };
  return store;
}

function panelChrome({ storage, win = { id: 17, type: 'normal' } }) {
  const chrome = D.fakeChrome();
  if (storage) chrome.storage = storage;
  const activated = new Set();
  const removed = new Set();
  chrome.tabs.onActivated = { addListener: (fn) => activated.add(fn), removeListener: (fn) => activated.delete(fn) };
  chrome.tabs.onRemoved = { addListener: (fn) => removed.add(fn), removeListener: (fn) => removed.delete(fn) };
  chrome.windows.getCurrent = typeof win === 'function' ? win : async () => win;
  chrome.tabs.query = async (q) => (q.active === true && q.windowId === 17 ? [{ id: 3, windowId: 17, active: true }] : []);
  chrome.activate = async (tabId, windowId = 17) => { for (const fn of [...activated]) fn({ tabId, windowId }); await flush(); };
  return chrome;
}

async function mount({ pref, page = 'sidepanel', win, session, storage = fakeStorage(pref ? { [KEY]: pref } : {}) } = {}) {
  const doc = D.makeDoc();
  const w = D.fakeWin();
  const chrome = panelChrome({ storage, win });
  let saved = false;
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_side_chat_state') return { ok: true, ...model, side_chats: saved ? [{ id: 's1', title: '곁질문' }] : [], session: cmd.conversation_id ? summary(cmd.conversation_id) : null };
    if (cmd.type === 'ai_side_chat_send') { saved = true; return { ok: true, ...model, conversation_id: 's1', queued: false }; }
    if (cmd.type === 'ai_session_rows') return { ok: true, rows: [], more: false };
    return { ok: true };
  });
  PAGES[page]({ doc, win: w, chrome, api });
  const push = async (extra) => { api.push(host('p1', extra)); await flush(); };
  await push(session);
  const one = (role) => D.one(doc.app, role);
  // What the panel shows: the parent (its switcher) or the label of the 곁대화.
  // The switcher button lives in a holder (switcher.el) that the panel header hides, so read the holder.
  const shows = () => (one('switcher').parent.hidden ? one('side-chat-title').textContent : 'parent:' + D.text(one('switcher')));
  const type = async (text) => { const input = one('prompt'); input.value = text; await input.fire('input'); };
  return { doc, win: w, chrome, api, storage, push, one, shows, type };
}

const FORBIDDEN = ['ai_side_chat_send', 'ai_send', 'ai_select_conversation', 'ai_new_conversation', 'ai_cancel', 'ai_side_chat_stop'];
const sentAny = (api) => api.commands.some((cmd) => FORBIDDEN.includes(cmd.type));
const draftLookups = (api) => api.commands.filter((cmd) => cmd.type === 'ai_side_chat_state' && !cmd.conversation_id).length;

test('panel tab change: the default keeps the panel conversation', async () => {
  assert.equal(PANEL_TAB_KEY, KEY);
  for (const pref of [undefined, 'keep', 'bogus']) {
    const m = await mount({ pref });
    await m.chrome.activate(4);
    assert.equal(m.shows(), 'parent:부모', String(pref));
    assert.equal(draftLookups(m.api), 0);
    assert.equal(sentAny(m.api), false);
  }
});

test('panel tab change: "new" gives each tab its own unsaved 곁대화 and restores it on return', async () => {
  const m = await mount({ pref: 'new' });
  await m.chrome.activate(4);
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  assert.ok(draftLookups(m.api) >= 1, 'the panel reads the unsaved draft state, nothing more');
  await m.chrome.activate(3);
  assert.equal(m.shows(), 'parent:부모');
  await m.chrome.activate(4);
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  await m.chrome.activate(9, 18); // another window
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  assert.equal(sentAny(m.api), false, 'browsing creates nothing and sends nothing');

  // Only the user's own send saves the 곁대화; the tab then comes back to it.
  await m.type('이 페이지 요약');
  await m.one('composer').fire('submit');
  await flush();
  assert.deepEqual(m.api.commands.filter((cmd) => cmd.type === 'ai_side_chat_send'), [{ type: 'ai_side_chat_send', parent_id: 'p1', prompt: '이 페이지 요약' }]);
  assert.equal(m.shows(), '곁질문');
  await m.type('');
  await m.chrome.activate(3);
  assert.equal(m.shows(), 'parent:부모');
  await m.chrome.activate(4);
  assert.equal(m.shows(), '곁질문');
  await m.chrome.activate(5);
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  assert.equal(m.api.commands.filter((cmd) => cmd.type === 'ai_side_chat_send').length, 1);
});

test('panel tab change: unsent text, a running or waiting conversation and a hidden 곁대화 draft keep the panel as is', async () => {
  const m = await mount({ pref: 'new' });
  await m.chrome.activate(4);
  await m.type('보내지 않은 글');
  await m.chrome.activate(3);
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  assert.equal(m.one('prompt').value, '보내지 않은 글');
  assert.equal(m.one('panel-tab-hold').hidden, false, 'the user is told why the panel stayed');
  await m.type('');
  assert.equal(m.one('panel-tab-hold').hidden, true);
  await m.chrome.activate(3);
  assert.equal(m.shows(), 'parent:부모');
  assert.equal(m.one('panel-tab-hold').hidden, true);

  for (const status of ['running', 'suspended']) {
    await m.push({ status });
    await m.chrome.activate(6);
    assert.equal(m.shows(), 'parent:부모', status);
  }
  await m.push();

  // A 곁대화 draft typed in this tab and left through "상위 대화로" never comes up in another tab.
  await m.one('side-chat-menu-button').click();
  await m.one('side-chat-new').click();
  await flush();
  await m.type('이 탭의 메모');
  await m.one('side-chat-back').click();
  await flush();
  assert.equal(m.shows(), 'parent:부모');
  await m.chrome.activate(7);
  assert.equal(m.shows(), 'parent:부모');
  assert.equal(m.one('prompt').value, '');
  assert.equal(sentAny(m.api), false);
});

test('panel tab change: a hidden or unloaded panel, private or popup windows and early events do nothing', async () => {
  const hidden = await mount({ pref: 'new' });
  hidden.doc.visibilityState = 'hidden';
  await hidden.chrome.activate(4);
  assert.equal(hidden.shows(), 'parent:부모');
  hidden.doc.visibilityState = 'visible';
  for (const fn of hidden.win.listeners.pagehide || []) fn({});
  await hidden.chrome.activate(5);
  assert.equal(hidden.shows(), 'parent:부모');

  for (const win of [{ id: 17, incognito: true }, { id: 17, type: 'popup' }, null]) {
    const m = await mount({ pref: 'new', win });
    await m.chrome.activate(4);
    assert.equal(m.shows(), 'parent:부모', JSON.stringify(win));
  }

  let resolveWin;
  const late = await mount({ pref: 'new', win: () => new Promise((resolve) => { resolveWin = resolve; }) });
  await late.chrome.activate(4);
  assert.equal(late.shows(), 'parent:부모', 'before its window is known');
  resolveWin({ id: 17, type: 'normal' });
  await flush();
  assert.equal(late.shows(), 'parent:부모', 'learning the window changes nothing');
  await late.chrome.activate(4);
  assert.equal(late.shows(), '이 탭의 새 곁대화');
});

test('panel tab change: follows the stored choice live, and switching it off keeps the unsent draft', async () => {
  const m = await mount();
  await m.chrome.activate(4);
  assert.equal(m.shows(), 'parent:부모');
  await m.storage.local.set({ [KEY]: 'new' });
  await m.chrome.activate(3);
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  await m.type('남겨 둘 글');
  await m.storage.local.set({ [KEY]: 'keep' });
  await flush();
  await m.chrome.activate(4);
  assert.equal(m.shows(), '이 탭의 새 곁대화');
  assert.equal(m.one('prompt').value, '남겨 둘 글');
});

test('panel tab change: the mini chat never follows tabs', async () => {
  const m = await mount({ pref: 'new', page: 'minichat' });
  await m.chrome.activate(4);
  assert.equal(m.shows(), 'parent:부모');
  assert.equal(draftLookups(m.api), 0);
});

test('panel tab change: settings show, write and restore the choice per profile', async () => {
  const mountSettings = async (storage = fakeStorage()) => {
    const chrome = D.fakeChrome();
    chrome.storage = storage;
    const api = D.fakeApi(() => ({ ok: true, settings: {} }));
    const settings = D.mountSettings({ hash: '#agents', chrome, api });
    await flush();
    assert.equal(settings.api.subscribers.size, 0);
    const [row] = D.all(settings.root, (el) => el.getAttribute('data-settings-row') === 'tab-change-chat');
    assert.ok(row, '#agents mounted the tab change setting');
    const [group] = D.all(row, (el) => el.getAttribute('role') === 'radiogroup');
    assert.equal(group.getAttribute('aria-label'), '탭 전환 시 대화');
    assert.deepEqual(group.children.map((el) => [el.getAttribute('role'), el.textContent]), [
      ['radio', '현재 대화 유지'], ['radio', '탭마다 새 대화'],
    ]);
    const [keep, newChat] = group.children;
    const checked = () => {
      const selected = group.children.filter((el) => el.getAttribute('aria-checked') === 'true');
      assert.equal(selected.length, 1);
      return selected[0] === keep ? 'keep' : 'new';
    };
    const choose = async (el) => { assert.equal(el.disabled, false); await el.click(); await flush(); };
    return { ...settings, row, keep, newChat, checked, choose };
  };
  const defaults = await mountSettings();
  assert.equal(defaults.checked(), 'keep');
  await defaults.fire('pagehide');

  const storage = fakeStorage({ [KEY]: 'new' });
  const panel = await mount({ storage });
  const panelListeners = new Set(storage.listeners);
  const m = await mountSettings(storage);
  const settingsListeners = [...storage.listeners].filter((listener) => !panelListeners.has(listener));
  assert.equal(settingsListeners.length, 1);
  assert.equal(m.checked(), 'new');
  await m.choose(m.keep);
  assert.deepEqual(storage.sets, [{ [KEY]: 'keep' }]);
  assert.equal(m.checked(), 'keep');
  await panel.chrome.activate(4);
  assert.equal(panel.shows(), 'parent:부모');

  const reopened = await mountSettings(storage);
  assert.equal(reopened.checked(), 'keep', 'reopening settings reads the stored value');
  await reopened.fire('pagehide');
  storage.fail = true;
  await m.choose(m.newChat);
  assert.match(D.text(m.row), /탭 전환 설정을 저장하지 못했습니다\./);
  assert.deepEqual(storage.sets, [{ [KEY]: 'keep' }]);
  assert.equal(m.checked(), 'keep');

  storage.fail = false;
  const otherWindow = await mountSettings(storage);
  await otherWindow.choose(otherWindow.newChat);
  assert.deepEqual(storage.sets, [{ [KEY]: 'keep' }, { [KEY]: 'new' }]);
  assert.equal(m.checked(), 'new');
  await panel.chrome.activate(5);
  assert.equal(panel.shows(), '이 탭의 새 곁대화');
  assert.equal(sentAny(panel.api), false);
  await otherWindow.fire('pagehide');

  m.win.location.hash = '#general';
  await m.fire('hashchange');
  assert.equal(storage.listeners.has(settingsListeners[0]), false);
  assert.equal(m.root.contains(m.row), false);
  await storage.local.set({ [KEY]: 'keep' });
  assert.equal(m.checked(), 'new', 'the detached control no longer receives updates');
});
