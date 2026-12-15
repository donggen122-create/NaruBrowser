'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');
const F = require('../../cef-host/extension/shell-frame.js');

const settled = () => new Promise((resolve) => setImmediate(resolve));
const event = () => {
  const listeners = new Set();
  return {
    listeners,
    addListener(fn) { listeners.add(fn); },
    removeListener(fn) { listeners.delete(fn); },
    emit(...args) { for (const fn of listeners) fn(...args); },
  };
};

function mount({ ready = true, groups = false, siteWindows = false, bookmarks, zoom } = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  ctrl.start();
  const other = { id: 9, windowId: 2, index: 0, title: '다른 창' };
  const chat = { id: 4, windowId: 1, index: 0, title: '나루 대화', active: true };
  const initial = { id: 7, windowId: 1, index: 1, title: '참고 자료', url: 'https://example.test/references' };
  const chrome = D.fakeChrome();
  if (bookmarks) chrome.bookmarks = bookmarks;
  const browser = {
    all: [other, initial, chat],
    commands: [],
    rejectUpdate: false,
    async query(args) {
      browser.commands.push(['query', args]);
      return browser.all.filter((tab) => tab.windowId === args.windowId).map((tab) => ({ ...tab }));
    },
    async get(id) {
      return { ...browser.all.find((tab) => tab.id === id) };
    },
  };
  Object.assign(chrome.tabs, {
    getCurrent: async () => ({ ...chat }),
    query: (args) => browser.query(args),
    get: (id) => browser.get(id),
    update: async (id, options) => {
      browser.commands.push(['update', id, options]);
      if (browser.rejectUpdate) throw new Error('tab closed');
      const target = browser.all.find((tab) => tab.id === id);
      if (options.active) {
        for (const tab of browser.all) if (tab.windowId === target.windowId) tab.active = tab.id === id;
        chrome.tabs.onActivated.emit({ tabId: id, windowId: target.windowId });
      }
      if (typeof options.muted === 'boolean') {
        target.mutedInfo = { muted: options.muted };
        chrome.tabs.onUpdated.emit(id, { mutedInfo: target.mutedInfo }, target);
      }
      if (typeof options.pinned === 'boolean') {
        target.pinned = options.pinned;
        const neighbors = browser.all.filter((tab) => tab !== target && tab.windowId === target.windowId);
        const order = target.pinned ? [target, ...neighbors] : [...neighbors, target];
        order.forEach((tab, index) => { tab.index = index; });
        chrome.tabs.onUpdated.emit(id, { pinned: options.pinned }, target);
        chrome.tabs.onMoved.emit(id, { windowId: target.windowId });
      }
    },
    remove: async (id) => {
      browser.commands.push(['remove', id]);
      const target = browser.all.find((tab) => tab.id === id);
      browser.all = browser.all.filter((tab) => tab.id !== id);
      chrome.tabs.onRemoved.emit(id, { windowId: target.windowId });
    },
    duplicate: async (id) => {
      browser.commands.push(['duplicate', id]);
      if (browser.rejectUpdate) throw new Error('tab closed');
      const source = browser.all.find((tab) => tab.id === id);
      const tab = { ...source, id: 20, index: source.index + 1, active: false };
      for (const other of browser.all) if (other.windowId === tab.windowId && other.index >= tab.index) other.index += 1;
      browser.all.push(tab);
      chrome.tabs.onCreated.emit(tab);
      return { ...tab };
    },
    move: async (id, options) => {
      browser.commands.push(['move', id, options]);
      if (browser.rejectUpdate) throw new Error('tab closed');
      const group = browser.all.filter((tab) => tab.windowId === options.windowId).sort((a, b) => a.index - b.index);
      const target = group.find((tab) => tab.id === id);
      group.splice(group.indexOf(target), 1);
      group.splice(options.index, 0, target);
      group.forEach((tab, index) => { tab.index = index; });
      chrome.tabs.onMoved.emit(id, { windowId: options.windowId });
    },
    create: async (options) => {
      browser.commands.push(['create', options]);
      const tab = { id: 8, index: 2, title: '새 탭', ...options };
      browser.all.push(tab);
      chrome.tabs.onCreated.emit(tab);
    },
  });
  const events = ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced'];
  for (const name of events) chrome.tabs[name] = event();
  if (groups) {
    browser.groups = [{ id: 50, windowId: 1, title: '연구', collapsed: false }, { id: 60, windowId: 2, title: '다른 창 그룹' }];
    browser.rejectUpdateGroup = false;
    const groupEvents = ['onCreated', 'onUpdated', 'onRemoved', 'onMoved'];
    chrome.tabGroups = {
      query: async (args) => { browser.commands.push(['groups', args]); return browser.groups.filter((g) => g.windowId === args.windowId).map((g) => ({ ...g })); },
      get: async (id) => {
        const found = browser.groups.find((g) => g.id === id);
        if (!found) throw new Error('no group');
        return { ...found };
      },
      update: async (id, props) => {
        browser.commands.push(['group-update', id, props]);
        if (browser.rejectUpdateGroup) throw new Error('rename failed');
        Object.assign(browser.groups.find((g) => g.id === id), props);
        chrome.tabGroups.onUpdated.emit({ id });
      },
    };
    for (const name of groupEvents) chrome.tabGroups[name] = event();
    chrome.tabs.group = async (options) => {
      browser.commands.push(['group', options]);
      if (browser.rejectGroup) throw new Error('group failed');
      const target = browser.all.find((tab) => tab.id === options.tabIds[0]);
      let groupId = options.groupId;
      if (groupId === undefined) {
        groupId = 77;
        browser.groups.push({ id: 77, windowId: options.createProperties.windowId, title: '', collapsed: false });
        chrome.tabGroups.onCreated.emit({ id: 77 });
      }
      target.groupId = groupId;
      chrome.tabs.onUpdated.emit(target.id, { groupId }, target);
      return groupId;
    };
    chrome.tabs.ungroup = async (id) => {
      browser.commands.push(['ungroup', id]);
      const target = browser.all.find((tab) => tab.id === id);
      const old = target.groupId;
      target.groupId = -1;
      if (!browser.all.some((tab) => tab.groupId === old)) {
        browser.groups = browser.groups.filter((g) => g.id !== old);
        chrome.tabGroups.onRemoved.emit({ id: old });
      }
      chrome.tabs.onUpdated.emit(id, { groupId: -1 }, target);
    };
    const query = chrome.tabs.query;
    chrome.tabs.query = async (args) => (args.groupId !== undefined
      ? browser.all.filter((tab) => tab.groupId === args.groupId).map((tab) => ({ ...tab }))
      : query(args));
  }
  if (siteWindows) {
    browser.windowInfo = { 1: { id: 1, type: 'normal', incognito: false }, 2: { id: 2, type: 'normal', incognito: false } };
    chrome.windows.get = async (id) => ({ ...browser.windowInfo[id] });
  }
  if (zoom !== undefined) {
    browser.zoom = zoom;
    chrome.tabs.getZoom = async () => browser.zoom;
    chrome.tabs.setZoom = async (id, factor) => {
      browser.commands.push(['zoom', id, factor]);
      browser.zoom = factor || 1.25;
    };
  }
  const frame = F.createFrame(doc, ctrl, { win, chrome });
  doc.app.appendChild(frame.el);
  V.bind(ctrl, [frame]);
  if (ready) api.push(D.sampleAi());
  api.commands.length = 0;
  const one = (role) => D.one(doc.app, role);
  const tabs = () => one('browser-tab-list').children.map((row) => ({
    id: Number(row.getAttribute('data-tab-id')),
    label: row.children[0].getAttribute('title'),
    current: row.children[0].getAttribute('aria-current'),
    button: row.children[0],
    pin: D.one(row, 'browser-tab-pin'),
    close: D.one(row, 'browser-tab-close'),
    toggle: D.one(row, 'browser-tab-actions'),
    menu: D.one(row, 'browser-tab-action-menu'),
    duplicate: D.one(row, 'browser-tab-duplicate'),
    mute: D.one(row, 'browser-tab-mute'),
    up: D.one(row, 'browser-tab-move-up'),
    down: D.one(row, 'browser-tab-move-down'),
    group: groups ? {
      label: D.one(row, 'browser-tab-group-label'),
      name: D.one(row, 'browser-tab-group-name'),
      create: D.one(row, 'browser-tab-group-create'),
      rename: D.one(row, 'browser-tab-group-rename'),
      select: D.one(row, 'browser-tab-group-select'),
      join: D.one(row, 'browser-tab-group-join'),
      collapse: D.one(row, 'browser-tab-group-collapse'),
      ungroup: D.one(row, 'browser-tab-ungroup'),
    } : null,
  }));
  const fireWindow = (name) => { for (const fn of win.listeners[name] || []) fn(); };
  return { doc, win, chrome, api, ctrl, browser, events, one, tabs, fireWindow, initial, chat };
}

test('the sidebar lists tabs of this window above conversations and switches them independently', async () => {
  const m = mount();
  assert.match(m.one('browser-tab-status').textContent, /불러오는 중/);
  await settled();
  const sidebar = m.one('sidebar');
  assert.ok(sidebar.children.indexOf(m.one('browser-tabs')) < sidebar.children.indexOf(m.one('conversation-list')));
  assert.deepEqual(m.browser.commands, [['query', { windowId: 1 }]]);
  assert.deepEqual(m.tabs().map(({ id, label, current }) => [id, label, current]), [[4, '나루 대화', 'true'], [7, '참고 자료', 'false']]);

  await m.tabs()[1].button.click();
  await settled();
  assert.ok(m.browser.commands.some(([name, id, opts]) => name === 'update' && id === 7 && opts.active));
  assert.deepEqual(m.tabs().map(({ current }) => current), ['false', 'true']);
  assert.equal(m.ctrl.snapshot().ai.workspace.active_id, 'c1');
  assert.deepEqual(m.api.commands, []);

  const secondConversation = m.one('conversation-list').children[1].children[0];
  await secondConversation.click();
  assert.deepEqual(m.api.commands, [{ type: 'ai_select_conversation', id: 'c2' }]);
});

test('tab zoom writes precise Chromium factors, rounds the label, and reads the inherited default after reset', async () => {
  const m = mount({ zoom: 0.75 });
  await settled();
  const target = m.tabs()[1];
  await target.toggle.click();
  await settled();
  const down = D.one(target.menu, 'browser-tab-zoom-out');
  const label = D.one(target.menu, 'browser-tab-zoom-value');
  assert.equal(label.textContent, '확대/축소: 75%');
  for (const [factor, percent] of [[2 / 3, '67%'], [0.5, '50%'], [1 / 3, '33%']]) {
    await down.click();
    await settled();
    assert.deepEqual(m.browser.commands.at(-1), ['zoom', 7, factor]);
    assert.equal(label.textContent, '확대/축소: ' + percent);
  }
  await D.one(target.menu, 'browser-tab-zoom-reset').click();
  await settled();
  assert.deepEqual(m.browser.commands.at(-1), ['zoom', 7, 0]);
  assert.equal(label.textContent, '확대/축소: 125%');
});

test('tab events and the new-tab button refresh rows while a focused row stays reachable', async () => {
  const m = mount();
  await settled();
  const button = m.tabs()[1].button;
  button.focus();
  m.initial.title = '<제목 변경>';
  m.initial.index = 0;
  m.chat.index = 1;
  m.chrome.tabs.onUpdated.emit(7, { title: m.initial.title }, m.initial);
  m.chrome.tabs.onMoved.emit(7, { windowId: 1 });
  await settled();
  assert.equal(m.tabs()[0].button, button);
  assert.equal(m.tabs()[0].label, '<제목 변경>');
  assert.equal(m.doc.activeElement, button);

  await m.one('browser-tab-new').click();
  await settled();
  assert.ok(m.browser.commands.some(([name, args]) => name === 'create' && args.windowId === 1));
  assert.deepEqual(m.tabs().map(({ id }) => id), [7, 4, 8]);

  m.browser.all = m.browser.all.filter((tab) => tab.id !== 7);
  m.chrome.tabs.onRemoved.emit(7, { windowId: 1 });
  await settled();
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 8]);
  assert.equal(m.doc.activeElement, m.tabs()[0].button);
});

test('pin toggles the individual tab, announces its state, and keeps keyboard focus when the row moves', async () => {
  const m = mount();
  await settled();
  const pin = m.tabs()[1].pin;
  assert.equal(pin.getAttribute('aria-label'), '탭 고정: 참고 자료');
  assert.equal(pin.getAttribute('aria-pressed'), 'false');
  pin.focus();
  await pin.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'update'), [['update', 7, { pinned: true }]]);
  assert.deepEqual(m.tabs().map(({ id }) => id), [7, 4]);
  assert.equal(m.doc.activeElement, pin);
  assert.equal(m.tabs()[0].pin, pin);
  assert.equal(pin.getAttribute('aria-pressed'), 'true');
  assert.match(pin.getAttribute('title'), /탭 고정 해제/);

  await pin.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'update').at(-1), ['update', 7, { pinned: false }]);
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 7]);
  assert.equal(m.doc.activeElement, pin);
  assert.equal(pin.getAttribute('aria-pressed'), 'false');
  assert.deepEqual(m.api.commands, []);
});

test('closing a tab calls the browser only and moves keyboard focus to a remaining tab', async () => {
  const m = mount();
  await settled();
  const close = m.tabs()[1].close;
  assert.equal(close.getAttribute('aria-label'), '탭 닫기: 참고 자료');
  close.focus();
  await close.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'remove'), [['remove', 7]]);
  assert.deepEqual(m.tabs().map(({ id }) => id), [4]);
  assert.equal(m.doc.activeElement, m.tabs()[0].button);
  assert.equal(m.ctrl.snapshot().ai.workspace.active_id, 'c1');
  assert.deepEqual(m.api.commands, []);
});

test('pin and close never act on a stale row if its tab or the conversation window moves', async () => {
  const m = mount();
  await settled();
  const row = m.tabs()[1];
  m.initial.windowId = 2; // The browser reports the move before the list receives its notification.
  await row.close.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'remove'), []);
  assert.equal(m.one('browser-tab-status').textContent, '탭을 닫지 못했습니다.');

  m.initial.windowId = 1;
  m.chrome.tabs.onAttached.emit(m.initial.id);
  await settled();
  const pin = m.tabs()[1].pin;
  let finish;
  m.browser.get = async () => new Promise((resolve) => { finish = resolve; });
  const pending = pin.click();
  await settled();
  m.chat.windowId = 2;
  m.chrome.tabs.onDetached.emit(m.chat.id);
  finish({ ...m.initial });
  await pending;
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'update'), []);
  assert.deepEqual(m.tabs().map(({ id }) => id), [9, 4]);
});

test('shared search filters titles and addresses locally, including while the conversation workspace is loading', async () => {
  const m = mount({ ready: false });
  await settled();
  const toggle = m.one('search-toggle');
  assert.equal(toggle.getAttribute('aria-label'), '탭 및 대화 검색');
  assert.equal(toggle.disabled, false);
  await toggle.click();
  const input = m.one('search');
  assert.equal(m.doc.activeElement, input);

  for (const term of ['REFERENCE', '참고']) {
    input.value = term;
    await input.fire('input');
    assert.deepEqual(m.tabs().map(({ id }) => id), [7]);
    assert.deepEqual(m.api.commands, []);
  }
  m.api.push(D.sampleAi());
  m.win.runTimers();
  await settled();
  assert.deepEqual(m.api.commands, [{ type: 'ai_search_conversations', query: '참고' }]);
  const reply = D.sampleAi();
  reply.workspace.query = '참고';
  reply.workspace.conversations = reply.workspace.conversations.slice(0, 1);
  m.api.push(reply);
  assert.equal(m.one('conversation-list').children.length, 1);

  input.value = '없는 검색어';
  await input.fire('input');
  assert.equal(m.one('browser-tab-status').textContent, '검색에 일치하는 탭이 없습니다.');
  await input.fire('keydown', { key: 'Escape' });
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 7]);
  assert.equal(m.doc.activeElement, toggle);
});

test('closing shared search clears a conversation search still in flight', async () => {
  const m = mount();
  await settled();
  let finish;
  const command = m.api.command;
  m.api.command = (args) => {
    if (args.type !== 'ai_search_conversations' || !args.query) return command(args);
    m.api.commands.push(args);
    return new Promise((resolve) => { finish = resolve; });
  };
  const toggle = m.one('search-toggle');
  await toggle.click();
  const input = m.one('search');
  input.value = '참고';
  await input.fire('input');
  m.win.runTimers();

  const close = toggle.click();
  assert.equal(m.one('search-box').hidden, true);
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 7]);
  assert.deepEqual(m.api.commands.map(({ query }) => query), ['참고']);
  const stale = D.sampleAi();
  stale.workspace.query = '참고';
  m.api.push(stale);
  assert.equal(m.one('search-box').hidden, true);
  finish({ ok: true });
  await close;
  assert.deepEqual(m.api.commands.map(({ query }) => query), ['참고', '']);
  m.api.push(D.sampleAi());
  assert.equal(m.one('search-box').hidden, true);
  assert.equal(m.one('conversation-list').children.length, 2);
});

test('leaving the page unsubscribes tab handlers and ignores an older refresh after return', async () => {
  const m = mount();
  await settled();
  let resolveOld;
  m.browser.query = () => new Promise((resolve) => { resolveOld = resolve; });
  m.chrome.tabs.onUpdated.emit(7, {}, m.initial);
  await settled();
  m.fireWindow('pagehide');
  for (const name of m.events) assert.equal(m.chrome.tabs[name].listeners.size, 0);

  m.browser.query = async () => [{ ...m.chat, title: '돌아온 탭' }];
  m.fireWindow('pageshow');
  m.fireWindow('pageshow');
  for (const name of m.events) assert.equal(m.chrome.tabs[name].listeners.size, 1);
  await settled();
  resolveOld([m.initial]);
  await settled();
  assert.deepEqual(m.tabs().map(({ label }) => label), ['돌아온 탭']);
});

test('a rejected tab switch gives inline feedback and keeps conversation navigation available', async () => {
  const m = mount();
  await settled();
  m.browser.rejectUpdate = true;
  await m.tabs()[1].button.click();
  await settled();
  assert.equal(m.one('browser-tab-status').textContent, '탭을 전환하지 못했습니다.');
  assert.equal(m.tabs().length, 2);
  assert.equal(m.one('conversation-list').children.length, 2);
  m.browser.rejectUpdate = false;
  await m.tabs()[1].button.click();
  await settled();
  assert.equal(m.one('browser-tab-status').hidden, true);
});

test('the per-tab actions menu is a labelled disclosure that closes with Escape', async () => {
  const m = mount();
  await settled();
  const row = m.tabs()[1];
  assert.equal(row.toggle.getAttribute('aria-label'), '탭 작업: 참고 자료');
  assert.equal(row.toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(row.menu.hidden, true);
  await row.toggle.click();
  assert.equal(row.toggle.getAttribute('aria-expanded'), 'true');
  assert.equal(row.menu.hidden, false);
  assert.equal(row.duplicate.getAttribute('aria-label'), '탭 복제: 참고 자료');
  row.up.focus();
  const item = m.one('browser-tab-list').children[1];
  await item.fire('keydown', { key: 'Escape' });
  assert.equal(row.menu.hidden, true);
  assert.equal(m.doc.activeElement, row.toggle);
});

test('tab audio shows live playback and mutes the chosen tab without activating it', async () => {
  const m = mount();
  m.initial.audible = true;
  m.initial.mutedInfo = { muted: false };
  await settled();
  const row = m.tabs().find(tab => tab.id === 7);
  assert.match(row.label, /소리 재생 중/);
  await row.toggle.click();
  await row.mute.click();
  await settled();
  assert.equal(row.mute.getAttribute('aria-pressed'), 'true');
  assert.match(m.tabs().find(tab => tab.id === 7).label, /음소거/);
  await row.mute.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'update'), [
    ['update', 7, { muted: true }], ['update', 7, { muted: false }],
  ]);
  assert.equal(m.tabs().find(tab => tab.id === 4).current, 'true');
});

test('duplicate stays in this window and the copy appears from the live native update', async () => {
  const m = mount();
  await settled();
  const row = m.tabs()[1];
  await row.toggle.click();
  await row.duplicate.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'duplicate'), [['duplicate', 7]]);
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 7, 20]);
  assert.equal(m.tabs()[1].menu.hidden, false);

  m.browser.rejectUpdate = true;
  await m.tabs()[1].duplicate.click();
  await settled();
  assert.equal(m.one('browser-tab-status').textContent, '탭을 복제하지 못했습니다.');
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 7, 20]);
});

test('split view switches only to the displayed peer in the same current pair', async () => {
  const m = mount();
  m.initial.splitViewId = 2;
  const peer = { id: 18, windowId: 1, index: 2, title: '비교 문서', splitViewId: 2 };
  m.browser.all.push(peer);
  await settled();
  const row = m.tabs().find(tab => tab.id === 7);
  const button = D.one(row.menu, 'browser-tab-split-peer');
  await row.toggle.click();
  assert.equal(button.hidden, false);
  assert.match(button.getAttribute('aria-label'), /비교 문서/);
  m.browser.commands.length = 0;
  await button.click(); await settled();
  assert.deepEqual(m.browser.commands.filter(([k]) => k === 'update'), [['update', 18, {active: true}]]);
  m.browser.commands.length = 0;
  peer.windowId = 2;
  await button.click(); await settled();
  assert.ok(!m.browser.commands.some(([k]) => k === 'update'));
  assert.equal(button.hidden, true);
});

test('site permissions open Chromium settings for the bare origin in a new active tab of this window', async () => {
  const m = mount({ siteWindows: true });
  m.initial.url = 'https://user:pw@example.test:8443/private/path?token=1#frag';
  await settled();
  let row = m.tabs().find(tab => tab.id === 7);
  const site = D.one(row.menu, 'browser-tab-site-settings');
  assert.equal(site.textContent, '사이트 권한');
  assert.match(site.getAttribute('aria-label'), /사이트 권한 열기: /);
  await row.toggle.click();
  m.browser.commands.length = 0;
  m.initial.url = 'http://new.example.test:81/other?x=1'; // newer than the drawn list
  await site.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'create'), [['create', {
    windowId: 1, active: true,
    url: 'chrome://settings/content/siteDetails?site=' + encodeURIComponent('http://new.example.test:81'),
  }]]);
  assert.ok(!m.browser.commands.some(([kind]) => kind === 'update'));
  assert.equal(m.one('browser-tab-status').textContent, '사이트 권한 설정을 새 탭에서 열었습니다.');
  const sent = JSON.stringify(m.browser.commands);
  assert.ok(!/user|pw|private|token|frag|other/.test(sent));
  assert.ok(m.tabs().find(tab => tab.id === 7).menu.hidden === false);
});

test('site permissions do nothing for internal, file, private-window or vanished tabs', async () => {
  const m = mount({ siteWindows: true });
  await settled();
  const click = async () => {
    m.browser.commands.length = 0;
    await D.one(m.tabs().find(tab => tab.id === 7).menu, 'browser-tab-site-settings').click();
    await settled();
    return m.browser.commands.filter(([kind]) => kind === 'create').length;
  };
  for (const url of ['chrome://settings/', 'file:///C:/a.txt', 'about:blank', 'chrome-extension://x/y.html']) {
    m.initial.url = url;
    assert.equal(await click(), 0, url);
  }
  m.initial.url = 'https://example.test/';
  m.initial.incognito = true;
  assert.equal(await click(), 0);
  m.initial.incognito = false;
  m.browser.windowInfo[1].incognito = true;
  assert.equal(await click(), 0);
  assert.equal(m.one('browser-tab-status').textContent, '사이트 권한을 열지 못했습니다.');
  m.browser.windowInfo[1].incognito = false;
  const button = D.one(m.tabs().find(tab => tab.id === 7).menu, 'browser-tab-site-settings');
  m.browser.all = m.browser.all.filter(tab => tab.id !== 7);
  await button.click();
  await settled();
  assert.equal(m.browser.commands.filter(([kind]) => kind === 'create').length, 0);
});

test('bookmark saves the background tab’s fresh title and exact address only once', async () => {
  const saved = [{ id: '1', url: 'https://example.test/page?tag=1' }];
  const url = 'https://example.test/page?tag=1#here';
  const searches = [];
  const creates = [];
  let finishSearch;
  let rejectCreate = false;
  const m = mount({ siteWindows: true, bookmarks: {
    search: async (query) => {
      searches.push(query);
      if (searches.length === 1) await new Promise((resolve) => { finishSearch = resolve; });
      return saved;
    },
    create: async (item) => {
      if (rejectCreate) throw new Error('Bookmark store unavailable');
      creates.push(item);
      saved.push({ id: '2', ...item });
    },
  } });
  m.chat.url = url;
  await settled();
  const row = m.tabs().find((tab) => tab.id === 7);
  await row.toggle.click();
  const button = D.one(row.menu, 'browser-tab-bookmark');
  assert.equal(button.textContent, '북마크에 추가');
  assert.equal(button.hidden, false);
  Object.assign(m.initial, { url, pendingUrl: 'https://next.example.test/', title: '새 제목' });
  const first = button.click();
  await settled();
  await button.click();
  const other = m.tabs().find((tab) => tab.id === 4);
  await other.toggle.click();
  await D.one(other.menu, 'browser-tab-bookmark').click();
  finishSearch();
  await first;
  await settled();
  assert.deepEqual(searches, [{ url }]);
  assert.deepEqual(creates, [{ title: '새 제목', url }]);
  assert.equal(m.one('browser-tab-status').textContent, '북마크에 추가했습니다.');
  await button.click();
  await settled();
  assert.equal(creates.length, 1);
  assert.equal(m.one('browser-tab-status').textContent, '이미 북마크에 저장되어 있습니다.');
  rejectCreate = true;
  m.initial.url = 'https://example.test/pages/2';
  await button.click();
  await settled();
  assert.equal(m.one('browser-tab-status').textContent, '북마크에 추가하지 못했습니다.');
  assert.ok(!m.browser.commands.some(([kind]) => kind === 'update' || kind === 'create'));
});

test('bookmark checks the fresh tab and owner window and refuses a tab moved during lookup', async () => {
  const searches = [];
  const creates = [];
  let finishSearch;
  const m = mount({ siteWindows: true, bookmarks: {
    search: (query) => { searches.push(query); return new Promise((resolve) => { finishSearch = resolve; }); },
    create: async (item) => { creates.push(item); },
  } });
  await settled();
  const row = m.tabs().find((tab) => tab.id === 7);
  await row.toggle.click();
  const button = D.one(row.menu, 'browser-tab-bookmark');
  for (const url of ['chrome://settings/', 'file:///C:/a.txt', 'https://user:pw@example.test/', 'https://@example.test/']) {
    m.initial.url = url;
    await button.click();
    await settled();
    assert.equal(button.disabled, true, url);
    m.initial.url = 'https://example.test/';
    m.chrome.tabs.onUpdated.emit(7, { url: m.initial.url }, m.initial);
    await settled();
  }
  m.initial.incognito = true;
  await button.click();
  await settled();
  m.initial.incognito = false;
  m.browser.windowInfo[1].incognito = true;
  m.chrome.tabs.onUpdated.emit(7, {}, m.initial);
  await settled();
  await button.click();
  assert.equal(m.one('browser-tab-status').textContent, '북마크에 추가하지 못했습니다.');
  assert.deepEqual(searches, []);

  m.browser.windowInfo[1].incognito = false;
  const pending = button.click();
  await settled();
  m.initial.windowId = 2;
  m.chrome.tabs.onDetached.emit(7, { oldWindowId: 1 });
  finishSearch([]);
  await pending;
  await settled();
  assert.deepEqual(creates, []);
  assert.equal(m.one('browser-tab-status').textContent, '북마크에 추가하지 못했습니다.');
});

test('move swaps with the neighbour only inside the same window, keeping focus and disabling the ends', async () => {
  const m = mount();
  await settled();
  let rows = m.tabs();
  assert.equal(rows[0].up.disabled, true);
  assert.equal(rows[1].down.disabled, true);
  assert.equal(rows[1].up.disabled, false);
  await rows[1].toggle.click();
  rows[1].up.focus();
  await rows[1].up.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'move'), [['move', 7, { windowId: 1, index: 0 }]]);
  rows = m.tabs();
  assert.deepEqual(rows.map(({ id }) => id), [7, 4]);
  assert.equal(rows[0].up.disabled, true);
  assert.equal(m.doc.activeElement, rows[0].toggle);
  assert.equal(m.browser.all.find((tab) => tab.id === 9).index, 0);
});

test('move never crosses the pinned or group boundary and reports a failed move', async () => {
  const m = mount();
  m.chat.pinned = true;
  await settled();
  let rows = m.tabs();
  assert.equal(rows[1].up.disabled, true);
  assert.equal(rows[0].down.disabled, true);

  m.chat.pinned = false;
  m.chat.groupId = 5;
  m.initial.groupId = -1;
  m.chrome.tabs.onUpdated.emit(4, {}, m.chat);
  await settled();
  rows = m.tabs();
  assert.equal(rows[1].up.disabled, true);

  // A stale enabled button must still be refused when the fresh tab list has a boundary.
  m.chat.groupId = -1;
  m.chrome.tabs.onUpdated.emit(4, {}, m.chat);
  await settled();
  m.chat.pinned = true;
  await m.tabs()[1].up.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'move'), []);
  assert.equal(m.one('browser-tab-status').textContent, '탭을 앞으로 옮기지 못했습니다.');
});

test('group controls stay hidden without the tab group APIs', async () => {
  const m = mount();
  await settled();
  const row = m.tabs()[1];
  for (const role of ['browser-tab-group-create', 'browser-tab-group-select', 'browser-tab-ungroup', 'browser-tab-group-collapse']) {
    assert.equal(D.one(m.one('browser-tab-list').children[1], role).hidden, true);
  }
  assert.equal(row.toggle.hidden, false);
});

test('a normal tab gets a named native group in its own window, and a failed naming removes only that new group', async () => {
  const m = mount({ groups: true });
  await settled();
  assert.equal(m.browser.commands.filter(([kind]) => kind === 'groups').length, 1);
  let row = m.tabs()[1];
  assert.equal(row.group.label.textContent, '그룹 없음');
  await row.toggle.click();
  await row.group.create.click();
  assert.equal(m.one('browser-tab-status').textContent, '그룹 이름을 입력해 주세요.');
  assert.equal(m.doc.activeElement, row.group.name);
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group'), []);

  m.browser.rejectUpdateGroup = true;
  row.group.name.value = '  읽을 것  ';
  await row.group.name.fire('input');
  await row.group.create.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group'), [['group', { tabIds: [7], createProperties: { windowId: 1 } }]]);
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'ungroup'), [['ungroup', 7]]);
  assert.equal(m.one('browser-tab-status').textContent, '그룹을 만들지 못했습니다.');
  assert.equal(m.initial.groupId, -1);
  assert.equal(m.browser.groups.some((g) => g.id === 77), false);
  assert.equal(m.tabs()[1].group.name.value, '  읽을 것  ');

  m.browser.rejectUpdateGroup = false;
  await m.tabs()[1].group.create.click();
  await settled();
  row = m.tabs()[1];
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group-update').at(-1), ['group-update', 77, { title: '읽을 것' }]);
  assert.equal(row.group.label.textContent, '그룹: 읽을 것');
  assert.equal(row.toggle.getAttribute('aria-label'), '탭 작업: 참고 자료 (그룹: 읽을 것)');
  assert.equal(row.group.create.disabled, true);
  assert.equal(row.group.name.value, '읽을 것');
  assert.match(m.one('browser-tab-status').textContent, /새 그룹 "읽을 것"/);
  assert.equal(row.menu.hidden, false);
});

test('a tab joins only a live group of the same window, and leaving a group never closes anything', async () => {
  const m = mount({ groups: true });
  await settled();
  let row = m.tabs()[1];
  assert.deepEqual(row.group.select.children.map((o) => o.value), ['', '50']);
  await row.group.join.click();
  assert.equal(m.one('browser-tab-status').textContent, '이동할 그룹을 선택해 주세요.');

  // The group moved to another window after the list was drawn: refuse and leave the tab alone.
  row.group.select.value = '50';
  m.browser.groups.find((g) => g.id === 50).windowId = 2;
  await row.group.join.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group'), []);
  assert.equal(m.one('browser-tab-status').textContent, '탭을 그룹으로 옮기지 못했습니다.');
  assert.equal(m.tabs()[1].group.select.children.length, 1);

  m.browser.groups.find((g) => g.id === 50).windowId = 1;
  m.chrome.tabGroups.onMoved.emit({ id: 50 });
  await settled();
  row = m.tabs()[1];
  row.group.select.value = '50';
  await row.group.join.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group'), [['group', { tabIds: [7], groupId: 50 }]]);
  row = m.tabs()[1];
  assert.equal(row.group.label.textContent, '그룹: 연구');
  assert.equal(row.group.ungroup.disabled, false);

  row.group.ungroup.focus();
  await row.group.ungroup.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'ungroup'), [['ungroup', 7]]);
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'remove'), []);
  assert.deepEqual(m.tabs().map(({ id }) => id), [4, 7]);
  assert.equal(m.tabs()[1].group.label.textContent, '그룹 없음');
  assert.equal(m.doc.activeElement, m.tabs()[1].toggle);
});

test('pinned and agent-managed tabs are not offered group changes', async () => {
  const m = mount({ groups: true });
  m.initial.pinned = true;
  m.browser.groups.push({ id: 70, windowId: 1, title: '에이전트 탭' });
  m.chat.groupId = 70;
  await settled();
  const [chat, pinned] = m.tabs();
  assert.equal(pinned.group.create.disabled, true);
  assert.equal(pinned.group.join.disabled, true);
  assert.equal(pinned.group.select.disabled, true);
  assert.deepEqual(chat.group.select.children.map((o) => o.value), ['', '50']);
  for (const control of [chat.group.rename, chat.group.ungroup, chat.group.collapse, chat.group.join]) assert.equal(control.disabled, true);
  await chat.group.ungroup.click();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'ungroup'), []);
});

test('rename and collapse are explicit, keep drafts, and never collapse the active tab', async () => {
  const m = mount({ groups: true });
  m.initial.groupId = 50;
  m.chat.groupId = 50;
  await settled();
  let row = m.tabs()[1];
  assert.equal(row.group.name.value, '연구');
  assert.equal(row.group.collapse.disabled, true); // The conversation tab is active inside it.
  assert.match(row.group.collapse.getAttribute('title'), /활성 탭/);

  row.group.name.focus();
  row.group.name.value = '새 이름 초안';
  await row.group.name.fire('input');
  m.chrome.tabs.onUpdated.emit(7, { title: '변경' }, m.initial);
  m.chrome.tabGroups.onUpdated.emit({ id: 50 });
  await settled();
  assert.equal(m.tabs()[1].group.name.value, '새 이름 초안');
  assert.equal(m.doc.activeElement, row.group.name);

  await row.group.name.fire('keydown', { key: 'Enter' });
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group-update'), [['group-update', 50, { title: '새 이름 초안' }]]);
  assert.equal(m.tabs()[1].group.label.textContent, '그룹: 새 이름 초안');

  m.chat.active = false;
  m.chat.groupId = -1; // The page tab itself is never hidden by a collapse.
  m.chrome.tabs.onUpdated.emit(4, {}, m.chat);
  await settled();
  row = m.tabs()[1];
  assert.equal(row.group.collapse.disabled, false);
  await row.group.collapse.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group-update').at(-1), ['group-update', 50, { collapsed: true }]);
  assert.equal(m.tabs()[1].group.collapse.textContent, '그룹 펼치기');
  await m.tabs()[1].group.collapse.click();
  await settled();
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group-update').at(-1), ['group-update', 50, { collapsed: false }]);
});

test('group events refresh the list and are unsubscribed on leaving the page', async () => {
  const m = mount({ groups: true });
  await settled();
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onMoved']) assert.equal(m.chrome.tabGroups[name].listeners.size, 1);
  m.browser.groups.find((g) => g.id === 50).title = '이름 바뀜';
  m.chrome.tabGroups.onUpdated.emit({ id: 50 });
  await settled();
  assert.equal(m.tabs()[1].group.select.children[1].textContent, '이름 바뀜');
  m.fireWindow('pagehide');
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onMoved']) assert.equal(m.chrome.tabGroups[name].listeners.size, 0);
});

async function selectionMount() {
  const m = mount({ groups: true });
  await settled();
  for (const tab of [
    { id: 11, windowId: 1, index: 2, title: '가' },
    { id: 12, windowId: 1, index: 3, title: '나' },
    { id: 13, windowId: 1, index: 4, title: '고정', pinned: true },
  ]) { m.browser.all.push(tab); m.chrome.tabs.onCreated.emit(tab); }
  await settled();
  const check = (id) => D.one(m.tabs().find((row) => row.id === id).button.parent, 'browser-tab-select-check');
  const pick = async (id, on = true) => { const box = check(id); box.checked = on; await box.fire('change'); };
  const groupCalls = () => m.browser.commands.filter(([kind]) => kind === 'group');
  m.chrome.tabs.group = async (options) => {
    m.browser.commands.push(['group', options]);
    if (m.browser.rejectGroup) throw new Error('group failed');
    m.browser.groups.push({ id: 77, windowId: options.createProperties.windowId, title: '', collapsed: false });
    for (const id of options.tabIds) m.browser.all.find((tab) => tab.id === id).groupId = 77;
    m.chrome.tabs.onUpdated.emit(options.tabIds[0], { groupId: 77 }, {});
    return 77;
  };
  return { m, check, pick, groupCalls };
}

test('tab selection marks ordinary tabs locally without navigating, then groups them once in tab order', async () => {
  const { m, check, pick, groupCalls } = await selectionMount();
  assert.equal(m.one('browser-tab-select-bar').hidden, true);
  await m.one('browser-tab-select-mode').click();
  assert.equal(m.one('browser-tab-select-bar').hidden, false);
  assert.match(m.one('browser-tab-select-count').textContent, /0개/);
  assert.equal(m.one('browser-tab-select-group').disabled, true);
  assert.equal(check(13).disabled, true); // pinned tabs are not offered
  await m.tabs().find((row) => row.id === 12).button.click(); // row click selects, never switches
  assert.equal(m.browser.commands.some(([kind]) => kind === 'update'), false);
  await pick(7);
  assert.match(m.one('browser-tab-select-count').textContent, /2개/);
  await pick(13);
  assert.match(m.one('browser-tab-select-count').textContent, /2개/);
  await m.one('browser-tab-select-cancel').click();
  assert.equal(m.one('browser-tab-select-bar').hidden, true);
  assert.deepEqual(groupCalls(), []);

  await m.one('browser-tab-select-mode').click();
  await pick(12);
  await pick(7);
  m.one('browser-tab-select-name').value = ' 묶음 ';
  await m.one('browser-tab-select-group').click();
  await settled();
  assert.deepEqual(groupCalls(), [['group', { tabIds: [7, 12], createProperties: { windowId: 1 } }]]);
  assert.deepEqual(m.browser.commands.filter(([kind]) => kind === 'group-update').at(-1), ['group-update', 77, { title: '묶음' }]);
  assert.equal(m.one('browser-tab-select-bar').hidden, true);
  assert.match(m.one('browser-tab-status').textContent, /탭 2개를 새 그룹 "묶음"/);
});

test('tab selection prunes disappearing tabs, refuses changed picks, and keeps picks after a failed group', async () => {
  const { m, pick, groupCalls } = await selectionMount();
  await m.one('browser-tab-select-mode').click();
  await pick(7); await pick(11); await pick(12);
  assert.match(m.one('browser-tab-select-count').textContent, /3개/);
  m.browser.all = m.browser.all.filter((tab) => tab.id !== 11);
  m.chrome.tabs.onRemoved.emit(11, { windowId: 1 });
  await settled();
  assert.match(m.one('browser-tab-select-count').textContent, /2개/);
  m.browser.all.find((tab) => tab.id === 12).pinned = true;
  m.chrome.tabs.onUpdated.emit(12, { pinned: true }, {});
  await settled();
  assert.match(m.one('browser-tab-select-count').textContent, /1개/);
  await m.one('browser-tab-select-group').click();
  assert.match(m.one('browser-tab-status').textContent, /2개 이상/);
  assert.deepEqual(groupCalls(), []);

  // A tab vanishes without any event reaching the page: nothing is grouped.
  m.browser.all.find((tab) => tab.id === 12).pinned = false;
  m.chrome.tabs.onUpdated.emit(12, { pinned: false }, {});
  await settled();
  await pick(12);
  m.browser.all = m.browser.all.filter((tab) => tab.id !== 12);
  await m.one('browser-tab-select-group').click();
  await settled();
  assert.deepEqual(groupCalls(), []);
  assert.match(m.one('browser-tab-status').textContent, /바뀌어 묶지 않았습니다/);
  assert.match(m.one('browser-tab-select-count').textContent, /1개/);

  // A rejected native call reports, changes nothing, and keeps the selection for a retry.
  const extra = { id: 14, windowId: 1, index: 5, title: '다' };
  m.browser.all.push(extra); m.chrome.tabs.onCreated.emit(extra);
  await settled();
  await pick(14);
  m.browser.rejectGroup = true;
  await m.one('browser-tab-select-group').click();
  await settled();
  assert.equal(groupCalls().length, 1);
  assert.match(m.one('browser-tab-status').textContent, /묶지 못했습니다/);
  assert.match(m.one('browser-tab-select-count').textContent, /2개/);
  assert.equal(m.browser.all.some((tab) => tab.groupId === 77), false);
  assert.equal(m.one('browser-tab-select-bar').hidden, false);
});

test('P3 sidebar-tabs: group name IME Enter guard and ArrowDown/ArrowUp/Home/End row traversal', async () => {
  const { m, pick, groupCalls } = await selectionMount();
  await m.one('browser-tab-select-mode').click();
  await pick(7);
  await pick(11);
  const nameIn = m.one('browser-tab-select-name');
  nameIn.value = '작업그룹';
  await nameIn.fire('compositionstart');
  await nameIn.fire('keydown', { key: 'Enter', isComposing: true, keyCode: 229 });
  assert.deepEqual(groupCalls(), [], 'IME composing Enter must not commit group');
  await nameIn.fire('compositionend');
  await nameIn.fire('keydown', { key: 'Enter' });
  await settled();
  assert.equal(groupCalls().length, 1);

  const tabList = m.one('browser-tab-list');
  const rows = m.tabs().map((t) => t.button);
  assert.ok(rows.length >= 3);
  rows[0].focus();
  await tabList.fire('keydown', { key: 'ArrowDown', target: rows[0] });
  assert.equal(m.doc.activeElement, rows[1]);
  await tabList.fire('keydown', { key: 'End', target: rows[1] });
  assert.equal(m.doc.activeElement, rows.at(-1));
  await tabList.fire('keydown', { key: 'Home', target: rows.at(-1) });
  assert.equal(m.doc.activeElement, rows[0]);
  await tabList.fire('keydown', { key: 'ArrowUp', target: rows[0] });
  assert.equal(m.doc.activeElement, rows.at(-1));
});
