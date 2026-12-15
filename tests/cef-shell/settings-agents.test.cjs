'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const D = require('./fake-dom.cjs');
const C = require('../../cef-host/extension/settings-catalog.js');
const UI = require('../../cef-host/extension/settings-ui.js');
const { mountPage } = require('../../cef-host/extension/settings-agents.js');

const tick = () => new Promise((resolve) => setImmediate(resolve));
const stored = { follow_up_behavior: 'queue', default_permission_mode: 'guard', readable_roots: ['D:\\자료'],
  writable_roots: [], tool_rules: [{ pattern: 'read_file', action: 'allow' }], completion_sound: false };
const reply = (fields = {}) => ({ ok: true, ...fields });
const fixed = (provider, model, unavailable = false) => reply({ mode: 'fixed', provider, model, unavailable });

function fixture(pageId, respond, storageValue = 'new') {
  const doc = D.makeDoc();
  const create = doc.createElement;
  doc.createElement = (tag) => {
    const el = create(tag);
    el.removeEventListener = (name, fn) => { el.listeners[name] = el.listeners[name]?.filter((entry) => entry !== fn) || []; };
    return el;
  };
  doc.removeEventListener = (name, fn) => { doc.listeners[name] = doc.listeners[name]?.filter((entry) => entry !== fn) || []; };
  const scope = new AbortController();
  const cleanup = [];
  const context = {
    doc, main: doc.app, signal: scope.signal, own: (dispose) => cleanup.push(dispose),
    section(id) {
      const el = doc.createElement('section');
      el.setAttribute('id', id);
      return doc.app.appendChild(el);
    },
  };
  const api = D.fakeApi(respond);
  const writes = [];
  const listeners = new Set();
  const chrome = { storage: {
    local: {
      async get(keys) { assert.deepEqual(keys, ['naru.panel.tabChange']); return { 'naru.panel.tabChange': storageValue }; },
      async set(values) { writes.push(values); },
    },
    onChanged: {
      addListener: (listener) => listeners.add(listener),
      removeListener: (listener) => listeners.delete(listener),
    },
  } };
  const ready = mountPage({ pageId }, context, { api, chrome });
  const find = (root, attr, value) => {
    const matches = D.all(root, (el) => el.getAttribute(attr) === value);
    assert.equal(matches.length, 1, `${attr}=${value}`);
    return matches[0];
  };
  const row = (id) => find(doc.app, 'data-testid', C.ROW_BY_ID[id].testId);
  const btn = (root, label) => {
    const matches = D.all(root, (el) => el.tagName === 'BUTTON' && el.textContent === label);
    assert.equal(matches.length, 1, label);
    return matches[0];
  };
  const menu = async (root, triggerLabel, id) => {
    const trigger = find(root, 'aria-label', triggerLabel);
    await trigger.click();
    return find(trigger.parentNode, 'data-id', id).click();
  };
  const dispose = () => { scope.abort(); for (const release of cleanup.reverse()) release(); };
  return { api, doc, ready, writes, listeners, row, btn, find, menu, dispose };
}

test('agents mounts the catalog rows and patches chat options independently', async () => {
  let settings = { ...stored };
  const m = fixture('agents', ({ type, ...patch }) => {
    if (type === 'ai_permission_settings_set') settings = { ...settings, ...patch };
    if (type === 'ai_completion_sound_preview') return reply({ enabled: settings.completion_sound, requested: settings.completion_sound });
    if (type === 'ai_completion_sound_set') return reply({ completion_sound_file: patch.name });
    return reply({ settings });
  });
  await m.ready;
  assert.deepEqual(m.doc.app.children.map((el) => el.getAttribute('id')), ['chat', 'access', 'file-permissions', 'tool-permissions']);
  for (const row of C.ROWS.filter(({ pageId }) => pageId === 'agents')) m.row(row.id);
  assert.equal(m.btn(m.row('tab-change-chat'), '탭마다 새 대화').getAttribute('aria-checked'), 'true');
  await m.btn(m.row('tab-change-chat'), '현재 대화 유지').click();
  await tick();
  assert.deepEqual(m.writes, [{ 'naru.panel.tabChange': 'keep' }]);
  for (const listener of m.listeners) listener({ 'naru.panel.tabChange': { newValue: 'new' } }, 'local');
  assert.equal(m.btn(m.row('tab-change-chat'), '탭마다 새 대화').getAttribute('aria-checked'), 'true');
  await m.btn(m.row('follow-up-behavior'), '바로 전달').click();
  await tick();
  for (const label of ['확인 요청', '작업 완료', '루틴 완료']) {
    await m.find(m.row('task-notifications'), 'aria-label', label).click();
  }
  const sound = m.row('completion-sound');
  const toggle = m.find(sound, 'role', 'switch');
  await m.btn(sound, '미리 듣기').click();
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  assert.match(D.text(sound), /완료 소리가 꺼져/);
  await toggle.click();
  await m.btn(sound, '미리 듣기').click();
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  const input = D.one(sound, 'completion-sound-file');
  input.files = [{ name: '알림.wav', size: 3, arrayBuffer: async () => Uint8Array.of(82, 73, 70).buffer }];
  await input.fire('change');
  assert.equal(D.one(sound, 'completion-sound-name').textContent, '알림.wav');
  await m.btn(sound, '기본값으로 복원').click();
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  assert.deepEqual(m.api.commands, [
    { type: 'ai_permission_settings_get' },
    { type: 'ai_permission_settings_set', follow_up_behavior: 'steer' },
    { type: 'ai_permission_settings_set', notify_needs_attention: false },
    { type: 'ai_permission_settings_set', notify_task_completions: false },
    { type: 'ai_permission_settings_set', notify_routine_completions: false },
    { type: 'ai_completion_sound_preview' },
    { type: 'ai_permission_settings_set', completion_sound: true },
    { type: 'ai_completion_sound_preview' },
    { type: 'ai_completion_sound_set', name: '알림.wav', wav_base64: 'UklG' },
    { type: 'ai_completion_sound_reset' },
  ]);
  m.dispose();
  assert.equal(m.listeners.size, 0);
});

test('full access requires confirmation and failed, cancelled and duplicate list edits preserve existing permissions', async () => {
  let settings = { ...stored };
  let picked;
  let fail = false;
  const m = fixture('agents', ({ type, ...patch }) => {
    if (type === 'ai_pick_folder') return reply({ folder: picked });
    if (type === 'ai_permission_settings_set') {
      if (fail) return { ok: false, error: '저장 오류' };
      settings = { ...settings, ...patch };
    }
    return reply({ settings });
  });
  await m.ready;
  const full = m.btn(m.row('default-permission-mode'), '전체 접근');
  const dialog = m.find(m.doc.app, 'role', 'dialog');
  full.focus();
  await full.click();
  assert.equal(m.doc.activeElement, m.btn(dialog, '취소'));
  await m.btn(dialog, '취소').click();
  assert.equal(m.api.commands.length, 1);
  await full.click();
  await m.btn(dialog, '켜기').click();
  assert.deepEqual(m.api.commands.at(-1), { type: 'ai_permission_settings_set', default_permission_mode: 'full-access' });
  assert.equal(m.doc.activeElement, full);

  const read = m.row('readable-folders');
  const add = m.btn(read, '폴더 추가');
  for (picked of [null, { path: 'D:\\자료' }]) {
    await add.click();
    assert.deepEqual(m.api.commands.at(-1), { type: 'ai_pick_folder' });
  }
  assert.match(D.text(read), /이미 목록/);
  picked = { path: 'D:\\새 폴더' };
  await add.click();
  assert.deepEqual(m.api.commands.at(-1), { type: 'ai_permission_settings_set', readable_roots: ['D:\\자료', 'D:\\새 폴더'] });
  await m.find(m.doc.app, 'aria-label', 'D:\\새 폴더 삭제').click();
  assert.deepEqual(settings.readable_roots, ['D:\\자료']);

  const tools = m.row('tool-permissions');
  const pattern = m.find(tools, 'aria-label', '패턴');
  pattern.value = 'read_file';
  await m.btn(tools, '추가').click();
  assert.deepEqual(settings.tool_rules, stored.tool_rules);
  assert.match(D.text(tools), /이미 목록/);
  pattern.value = 'mcp__*';
  await m.menu(tools, '도구 권한, 확인', 'deny');
  fail = true;
  await m.btn(tools, '추가').click();
  assert.equal(pattern.value, 'mcp__*');
  assert.deepEqual(settings.tool_rules, stored.tool_rules);
  assert.match(D.text(tools), /저장 오류/);
  fail = false;
  await m.btn(tools, '추가').click();
  assert.deepEqual(settings.tool_rules.at(-1), { pattern: 'mcp__*', action: 'deny' });
  await m.menu(m.doc.app, 'mcp__* 권한, 거부', 'ask');
  await tick();
  assert.deepEqual(settings.tool_rules.at(-1), { pattern: 'mcp__*', action: 'ask' });
  await m.find(m.doc.app, 'aria-label', 'mcp__* 삭제').click();
  assert.deepEqual(settings.tool_rules, stored.tool_rules);
  m.dispose();
});

test('an open folder picker cannot save into a page that has been disposed', async () => {
  let finish;
  const m = fixture('agents', (command) => command.type === 'ai_pick_folder'
    ? new Promise((resolve) => { finish = resolve; }) : reply({ settings: stored }));
  await m.ready;
  const operation = m.btn(m.row('writable-folders'), '폴더 추가').click();
  m.dispose();
  finish(reply({ folder: { path: 'D:\\쓰기' } }));
  await operation;
  assert.deepEqual(m.api.commands.map(({ type }) => type), ['ai_permission_settings_get', 'ai_pick_folder']);
});

test('list writes compare the current host list and preserve a concurrent edit', async () => {
  let settings = { ...stored };
  const m = fixture('agents', ({ type }) => {
    if (type === 'ai_pick_folder') return reply({ folder: { path: 'D:\\이 창에서 선택' } });
    assert.equal(type, 'ai_permission_settings_get');
    return reply({ settings });
  });
  await m.ready;
  settings = { ...settings, writable_roots: ['D:\\다른 창에서 추가'] };
  const row = m.row('writable-folders');
  await m.btn(row, '폴더 추가').click();
  assert.match(D.text(row), /다른 곳에서 목록을 변경했습니다/);
  assert.match(D.text(m.doc.app), /다른 창에서 추가/);
  assert.deepEqual(m.api.commands.map(({ type }) => type),
    ['ai_permission_settings_get', 'ai_pick_folder', 'ai_permission_settings_get']);
  m.dispose();
});

test('provider headings group their cards and remain focusable search destinations for 2250 ms', async (t) => {
  const doc = D.makeDoc();
  const create = doc.createElement;
  doc.createElement = (tag) => {
    const el = create(tag);
    el.clientWidth = 500;
    return el;
  };
  const win = D.fakeWin();
  win.top = win;
  win.location = { pathname: '/settings.html', hash: '#general' };
  const timers = new Map();
  let id = 0;
  win.setTimeout = (handler, delay) => {
    timers.set(++id, { handler, delay });
    return id;
  };
  win.clearTimeout = (timer) => timers.delete(timer);
  const api = D.fakeApi(() => reply({ mode: 'auto', unavailable: true }));
  const { default: aiView } = await import('../../cef-host/extension/ai/index.js');
  const view = UI.mount(doc.app, { doc, win,
    mountPage: (route, context) => mountPage(route, context, { api, aiView }),
  });
  t.after(view.dispose);

  const cases = [
    ['subscription-providers', '구독', 'status-openai-codex'],
    ['api-providers', 'API', 'account-card-openai-api'],
    ['local-provider', '로컬 모델', 'account-card-local-openai'],
  ];
  for (const [rowId, term, cardRole] of cases) {
    const entry = C.ROW_BY_ID[rowId];
    const { input } = view.search;
    input.focus();
    input.value = term;
    await input.fire('input');
    await input.fire('keydown', { key: 'Enter' });

    const heading = doc.activeElement;
    const group = heading.parentNode;
    assert.equal(heading.tagName, 'H3', rowId);
    assert.equal(heading.textContent, entry.label);
    assert.equal(heading.getAttribute('id'), entry.mountTarget);
    assert.equal(heading.getAttribute('data-settings-row'), rowId);
    assert.equal(heading.getAttribute('data-testid'), entry.testId);
    assert.equal(heading.getAttribute('tabindex'), '-1');
    assert.equal(group.className, 'settings-provider-group');
    assert.equal(group.getAttribute('aria-labelledby'), entry.mountTarget);
    assert.equal(group.parentNode.getAttribute('id'), 'settings-section-providers');
    const [title, body] = group.children;
    assert.equal(title, heading);
    assert.equal(body.className, 'account-group-body');
    D.one(body, cardRole);
    assert.deepEqual(heading.scrollOptions, { block: 'center', behavior: 'smooth' });
    assert.equal(heading.getAttribute('data-highlighted'), 'true');
    assert.deepEqual([...timers.values()].map(({ delay }) => delay), [2250]);
    timers.values().next().value.handler();
    assert.equal(heading.getAttribute('data-highlighted'), null);
    assert.equal(doc.activeElement, heading);
  }
  assert.deepEqual(api.commands.map(({ type }) => type), ['ai_status', 'ai_default_model_get']);
});

test('models shows the committed mode and full model and supports keyboard selection and rollback', async (t) => {
  const longId = 'custom-'.concat('multilingualreasoningmodel'.repeat(8), '-final');
  const chat = Object.freeze({ provider: 'openai-codex', model: longId, draft: '쓰던 글' });
  const automatic = reply({ mode: 'auto', effective_provider: chat.provider, effective_model: chat.model, unavailable: false });
  let current = fixed('claude-code', 'removed', true);
  let fail = false;
  let finish;
  const m = fixture('models', (command) => {
    switch (command.type) {
      case 'ai_default_model_get': return current;
      case 'ai_default_model_set':
        if (fail) return { ok: false, error: '저장 오류' };
        current = command.mode === 'auto' ? automatic : fixed(command.provider, command.model);
        if (command.mode === 'auto') return current;
        return new Promise((resolve) => { finish = () => resolve(current); });
      case 'ai_status': return reply();
      default: assert.fail(`unexpected command ${command.type}`);
    }
  });
  t.after(() => {
    m.dispose();
    assert.equal(m.api.unsubscribed, true);
  });
  await m.ready;
  m.api.push(D.sampleAi({
    ...chat, providers: [
      { provider: chat.provider, available: true, connected: true },
      { provider: 'local-openai', available: true, connected: true, custom_models: [longId] },
    ], models: [{ id: longId, name: 'Chat Model' }],
  }));
  await tick();
  for (const row of C.ROWS.filter(({ pageId }) => pageId === 'models')) m.row(row.id);
  const row = m.row('default-model');
  function modelTrigger(mode, identity) {
    const trigger = m.find(row, 'aria-haspopup', 'listbox');
    const [caption] = trigger.children;
    assert.equal(caption.textContent, `${mode}\n${identity}`);
    assert.equal(caption.style['white-space'], 'pre-line');
    assert.equal(trigger.getAttribute('aria-label'), `기본 모델, ${mode} · ${identity}`);
    return trigger;
  }
  const trigger = modelTrigger('직접 지정', 'Claude · removed · 사용할 수 없음');
  const localId = JSON.stringify(['local-openai', longId]);
  const chatId = JSON.stringify([chat.provider, longId]);
  trigger.focus();
  assert.equal((await trigger.fire('keydown', { key: 'ArrowDown' })).prevented, true);
  const list = m.find(row, 'role', 'listbox');
  assert.equal(list.hidden, false);
  assert.equal(trigger.getAttribute('aria-controls'), list.getAttribute('id'));
  const automaticOption = m.find(list, 'data-id', 'auto');
  const unavailableOption = m.find(list, 'data-id', '["claude-code","removed"]');
  const localOption = m.find(list, 'data-id', localId);
  const chatOption = m.find(list, 'data-id', chatId);
  assert.equal(unavailableOption.getAttribute('aria-disabled'), 'true');
  assert.equal(unavailableOption.getAttribute('aria-selected'), 'true');
  assert.equal(m.doc.activeElement, automaticOption);
  await automaticOption.fire('keydown', { key: 'ArrowDown' });
  assert.equal(m.doc.activeElement, chatOption);
  assert.equal(D.text(chatOption), `ChatGPT · Chat Model (${longId})`);
  await chatOption.fire('keydown', { key: 'End' });
  assert.equal(m.doc.activeElement, localOption);
  assert.equal(D.text(localOption), `로컬 모델 · ${longId}`);
  await localOption.fire('keydown', { key: 'Escape' });
  assert.equal(list.hidden, true);
  assert.equal(m.doc.activeElement, trigger);

  await trigger.fire('keydown', { key: 'ArrowUp' });
  assert.equal(m.doc.activeElement, localOption);
  assert.equal((await localOption.fire('keydown', { key: 'Enter' })).prevented, true);
  assert.equal(trigger.disabled, true);
  // Chromium can move focus to the body when the focused button is disabled for the save.
  m.doc.body.focus();
  finish();
  await tick();
  assert.deepEqual(m.api.commands.at(-1), { type: 'ai_default_model_set', mode: 'fixed', provider: 'local-openai', model: longId });
  const local = modelTrigger('직접 지정', `로컬 모델 · ${longId}`);
  assert.equal(m.doc.activeElement, local);
  assert.equal(m.find(row, 'data-id', localId).getAttribute('aria-selected'), 'true');
  fail = true;
  await m.menu(row, local.getAttribute('aria-label'), 'auto');
  await tick();
  assert.equal(modelTrigger('직접 지정', `로컬 모델 · ${longId}`), local);
  assert.equal(m.find(row, 'data-id', localId).getAttribute('aria-selected'), 'true');
  assert.match(D.text(row), /저장 오류/);
  fail = false;
  await local.fire('keydown', { key: 'Home' });
  await m.doc.activeElement.fire('keydown', { key: ' ' });
  await tick();
  assert.deepEqual(m.api.commands.at(-1), { type: 'ai_default_model_set', mode: 'auto' });
  const auto = modelTrigger('자동', `ChatGPT · ${longId}`);
  assert.equal(m.doc.activeElement, auto);
  const selected = m.find(row, 'data-id', 'auto');
  assert.equal(selected.getAttribute('aria-selected'), 'true');
  assert.equal(D.text(selected), `자동 · 마지막으로 사용한 모델 · ChatGPT · ${longId}`);
  assert.deepEqual(chat, { provider: 'openai-codex', model: longId, draft: '쓰던 글' });
  assert.equal(m.api.commands.some(({ type }) => type === 'ai_select'), false);
});
