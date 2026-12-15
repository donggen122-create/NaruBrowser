'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const test = require('node:test');
const vm = require('node:vm');
const D = require('./fake-dom.cjs');
const catalog = require('../../cef-host/extension/settings-catalog.js');
const { mountPage } = require('../../cef-host/extension/settings-channels.js');

function fixture(initial = {}, override) {
  const doc = D.makeDoc();
  const create = doc.createElement;
  doc.createElement = (tag) => {
    const el = create(tag);
    el.append = (...nodes) => { for (const node of nodes) el.appendChild(node); };
    el.replaceChildren = (...nodes) => {
      for (const node of [...el.children]) el.removeChild(node);
      el.append(...nodes);
    };
    el.removeEventListener = (name, fn) => {
      el.listeners[name] = el.listeners[name]?.filter((listener) => listener !== fn);
    };
    return el;
  };
  const win = D.fakeWin();
  win.navigator = { userActivation: { isActive: true } };
  win.crypto = { randomUUID: () => '11111111-2222-4333-8444-555555555555' };
  const controller = new AbortController();
  const cleanup = [];
  const calls = [];
  const state = { channels: [], webhooks: [], pendingReplies: [], ...initial };
  let pushSnapshot = () => {};
  let unsubscribed = false;
  const api = {
    subscribe(onState) {
      pushSnapshot = onState;
      return () => { unsubscribed = true; };
    },
    async channels(command) {
      calls.push(command);
      const mock = await override?.(command, state);
      if (mock !== undefined) return mock;
      const { action, ...record } = command;
      if (action === 'list') return { ok: true, ...state };
      if (action === 'upsert_channel') {
        const previous = state.channels.find((item) => item.id === record.id);
        const updated = { ...record, plugin_sha256: record.plugin_sha256 ?? previous?.plugin_sha256 };
        state.channels = previous
          ? state.channels.map((channel) => channel.id === record.id ? updated : channel)
          : [...state.channels, updated];
        return { ok: true, channels: state.channels };
      }
      if (action === 'delete_channel') {
        state.channels = state.channels.filter(({ id }) => id !== record.id);
        state.pendingReplies = state.pendingReplies.filter(({ channel_id }) => channel_id !== record.id);
        return { ok: true, channels: state.channels, pendingReplies: state.pendingReplies };
      }
      if (action === 'upsert_webhook') {
        state.webhooks = [...state.webhooks.filter((hook) => hook.hook_id !== record.hook_id), record];
        return { ok: true, webhooks: state.webhooks };
      }
      if (action === 'delete_webhook') {
        state.webhooks = state.webhooks.filter((hook) => hook.hook_id !== record.hook_id);
        return { ok: true, webhooks: state.webhooks };
      }
      throw new Error(`Unexpected channel action ${action}`);
    },
  };
  const ready = mountPage({ pageId: 'channels' }, {
    doc, main: doc.app, signal: controller.signal,
    own: (release) => cleanup.push(release),
    section(id) {
      const el = doc.createElement('section');
      el.setAttribute('id', id);
      return doc.app.appendChild(el);
    },
  }, { win, api });
  const match = (name, value, root = doc.app) => D.all(root, (el) => el.getAttribute(name) === value);
  const role = (value, root) => match('data-role', value, root)[0];
  const button = (value, root) => match('data-action', value, root)[0];
  const click = (node, isTrusted = true) => node.fire('click', { isTrusted });
  return {
    doc, win, calls, state, match, role, button, click, ready,
    projects: (projects) => pushSnapshot({ ai: { workspace: { projects } } }),
    pushSnapshot: (snapshot) => pushSnapshot(snapshot),
    get unsubscribed() { return unsubscribed; },
    dispose() { controller.abort(); for (const release of cleanup.reverse()) release(); },
  };
}

test('settings-channels runs under CommonJS, classic scripts and ESM loading', async () => {
  const source = fs.readFileSync(require.resolve('../../cef-host/extension/settings-channels.js'), 'utf8');
  assert.doesNotMatch(source, /\b(?:innerHTML|outerHTML|insertAdjacentHTML|eval)\b|\/v1\//);
  const classic = vm.createContext({});
  vm.runInContext(source, classic);
  assert.equal(typeof classic.NaruSettingsChannels.mountPage, 'function');
  await import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
  assert.equal(typeof globalThis.NaruSettingsChannels.mountPage, 'function');
  delete globalThis.NaruSettingsChannels;
});

test('adds a messenger through the catalog controls, with real project choices and public HTTPS validation', async () => {
  const f = fixture();
  await f.ready;
  assert.equal(f.role('channel-settings-advanced').open, undefined);
  assert.deepEqual(f.calls, [{ action: 'list' }]);
  await f.click(f.button('add-channel'), false);
  assert.equal(f.button('save-messenger'), undefined);
  await f.click(f.button('add-channel'));
  const kind = f.role('messenger-kind');
  assert.equal(f.doc.activeElement, kind);
  assert.deepEqual(kind.children.map((opt) => opt.textContent), ['Slack', 'Telegram', 'Discord', '일반 웹훅']);
  assert.doesNotMatch(D.text(f.doc.app), /\bPRO\b|인증 완료/);
  f.projects([{ id: 'proj_live', name: '활성 프로젝트' }, { id: 'proj_archived', name: '보관 프로젝트', archived: true }]);
  assert.deepEqual(f.role('messenger-project').children.map((opt) => opt.getAttribute('value')), ['', 'proj_live']);
  kind.value = 'telegram';
  f.role('messenger-name').value = '<img src=x onerror=alert(1)>\u202e';
  f.role('messenger-senders').value = 'U1, U2 ,';
  f.role('messenger-project').value = 'proj_live';
  f.role('messenger-url').value = 'https://127.0.0.1/hook';
  await f.click(f.button('save-messenger'));
  assert.deepEqual(f.calls, [{ action: 'list' }]);
  assert.match(D.text(f.doc.app), /IPv4 주소는 차단/);

  f.role('messenger-url').value = 'https://fixture.example/hook';
  f.win.navigator.userActivation.isActive = false;
  await f.click(f.button('save-messenger'));
  assert.equal(f.calls.length, 1);
  f.win.navigator.userActivation.isActive = true;
  await f.click(f.button('save-messenger'));
  const { id, ...stored } = f.calls.at(-1);
  assert.match(id, /^ch_[a-f\d-]{36}$/);
  assert.deepEqual(stored, {
    action: 'upsert_channel', kind: 'telegram', label: '<img src=x onerror=alert(1)>\u202e',
    outbound_url: 'https://fixture.example/hook', sender_allowlist: ['U1', 'U2'], enabled: true,
    plugin_exe_path: null, plugin_sha256: null, confirm_repin: false,
    project_id: 'proj_live', session_id: null, vault_secret_name: null,
  });
  for (const row of catalog.ROWS.filter(({ pageId }) => pageId === 'channels')) {
    assert.equal(f.match('id', row.mountTarget).length, 1);
    assert.equal(f.match('data-testid', row.testId).length, 1);
  }
  const list = f.role('messenger-list');
  assert.match(D.text(list), /<img src=x onerror=alert\(1\)>/);
  assert.match(D.text(list), /전송 설정됨/);
  assert.doesNotMatch(D.text(list), /\u202e|https:/);
  assert.equal(D.tags(f.doc.app).includes('IMG'), false);
  const projectRow = f.match('data-settings-row', 'channel-project')[0];
  assert.match(D.text(projectRow), /활성 프로젝트/);
  f.dispose();
  assert.equal(f.unsubscribed, true);
});

test('disconnect, reconnect, edit and delete preserve existing plugin pins and routing', async () => {
  const hash = 'd'.repeat(64);
  const f = fixture({
    channels: [{
      id: 'plug', kind: 'slack', label: '운영', enabled: true, plugin_sha256: hash,
      plugin_exe_path: 'C:\\Tools\\channel.exe', vault_secret_name: 'ops-secret', project_id: 'old_proj',
      session_id: 'old_session', sender_allowlist: ['U1'], outbound_url: 'https://fixture.example/private-url',
    }],
  });
  await f.ready;
  const list = f.role('messenger-list');
  assert.doesNotMatch(D.text(list), /private-url|old_session|ops-secret|SHA-256/);
  assert.equal(f.role('channel-settings-advanced').open, undefined);

  await f.click(f.button('disconnect-channel'));
  const disconnect = f.calls.at(-1);
  assert.equal(disconnect.enabled, false);
  for (const key of ['plugin_exe_path', 'vault_secret_name', 'project_id', 'session_id', 'outbound_url']) {
    assert.equal(disconnect[key], f.state.channels[0][key]);
  }
  assert.equal(disconnect.plugin_sha256, null);
  assert.equal(disconnect.confirm_repin, false);
  assert.equal(f.state.channels[0].plugin_sha256, hash);
  assert.match(D.text(list), /연결 해제됨/);
  await f.click(f.button('connect-channel'));
  assert.deepEqual(f.calls.at(-1), { ...disconnect, enabled: true });

  await f.click(f.button('edit-channel'));
  assert.equal(f.role('messenger-url').value, '');
  assert.equal(f.role('messenger-secret-name').value, 'ops-secret');
  assert.equal(f.role('messenger-project').value, 'old_proj');
  f.role('messenger-name').value = '운영 알림';
  await f.click(f.button('save-messenger'));
  assert.equal(f.calls.at(-1).outbound_url, disconnect.outbound_url);
  assert.equal(f.calls.at(-1).session_id, 'old_session');

  await f.click(f.button('remove-channel'));
  assert.equal(f.doc.activeElement.textContent, '취소');
  const canceled = f.button('confirm-delete-messenger');
  await f.click(f.doc.activeElement);
  await f.click(canceled);
  assert.equal(f.calls.some(({ action }) => action === 'delete_channel'), false);
  await f.click(f.button('remove-channel'));
  const confirm = f.button('confirm-delete-messenger');
  await f.click(confirm, false);
  assert.equal(f.calls.some(({ action }) => action === 'delete_channel'), false);
  await f.click(confirm);
  assert.deepEqual(f.calls.at(-1), { action: 'delete_channel', id: 'plug' });
  assert.match(D.text(list), /등록된 메신저가 없습니다/);
});

test('only the selected messenger shows its replies and sending requires separate trusted review', async () => {
  const f = fixture({
    channels: [
      { id: 'c1', label: '팀 채널', kind: 'slack', enabled: true },
      { id: 'c2', label: '다른 채널', kind: 'discord', enabled: true },
    ],
    pendingReplies: [
      { id: 'r1', channel_id: 'c1', recipient_id: 'U1', text: '확인할 답장', created_at_unix: 1700000600 },
      { id: 'r2', channel_id: 'c1', recipient_id: 'U1', text: '전송 중 답장', in_flight_since_unix: 1700000500 },
      { id: 'r3', channel_id: 'c2', recipient_id: 'U2', text: '다른 곳 답장' },
    ],
  }, ({ action, id }, state) => {
    const update = (patch) => {
      state.pendingReplies = state.pendingReplies.map((reply) => reply.id === id ? { ...reply, ...patch } : reply);
      return { ok: true, pendingReplies: state.pendingReplies };
    };
    if (action === 'approve_reply') return update({ approved_at_unix: 1700000601 });
    if (action === 'dispatch_reply') return { ...update({ attempt_count: 1, last_error_redacted: '시간 초과\u202e' }), ok: false };
    if (action === 'cancel_reply') {
      state.pendingReplies = state.pendingReplies.filter((reply) => reply.id !== id);
      return { ok: true, pendingReplies: state.pendingReplies };
    }
  });
  await f.ready;
  const reply = (id) => f.match('data-reply-id', id).find((node) => node.tagName === 'LI');
  assert.equal(reply('r3'), undefined);
  assert.equal(f.button('approve-reply', reply('r1')).textContent, '답장 승인');
  assert.equal(f.button('cancel-reply', reply('r2')).disabled, true);
  await f.click(f.button('cancel-reply', reply('r2')));
  await f.click(f.button('approve-reply'));
  assert.deepEqual(f.calls.slice(1), [{ action: 'approve_reply', id: 'r1' }]);
  const send = f.button('dispatch-reply');
  assert.equal(send.textContent, '보내기');
  assert.equal(f.doc.activeElement, send);
  await f.click(send);
  const review = f.role('dispatch-review');
  const confirm = f.button('dispatch-review-confirm', review);
  assert.equal(f.doc.activeElement, f.button('dispatch-review-cancel', review));
  await f.click(confirm, false);
  assert.equal(f.calls.length, 2);
  await f.click(f.button('dispatch-review-cancel', review));
  assert.equal(f.calls.length, 2);
  assert.equal(f.role('dispatch-review'), undefined);

  await f.click(f.button('dispatch-reply'));
  const stale = f.button('dispatch-review-confirm');
  await f.click(f.match('data-action', 'open-channel')[1]);
  assert.equal(reply('r1'), undefined);
  assert.match(D.text(reply('r3')), /다른 곳 답장/);
  await f.click(stale);
  assert.equal(f.calls.length, 2);

  await f.click(f.match('data-action', 'open-channel')[0]);
  await f.click(f.button('dispatch-reply'));
  await f.click(f.button('dispatch-review-confirm'));
  assert.deepEqual(f.calls.at(-1), { action: 'dispatch_reply', id: 'r1' });
  assert.equal(f.button('dispatch-reply').textContent, '다시 시도');
  assert.match(D.text(reply('r1')), /시도: 1회/);
  assert.match(D.text(reply('r1')), /시간 초과/);
  assert.doesNotMatch(D.text(reply('r1')), /\u202e|1700000600/);
  await f.click(f.button('cancel-reply', reply('r1')));
  assert.deepEqual(f.calls.at(-1), { action: 'cancel_reply', id: 'r1' });
});

test('settings webhook operations stay available in the advanced disclosure and retain the ceiling', async () => {
  const f = fixture();
  await f.ready;
  const advanced = f.role('channel-settings-advanced');
  assert.match(D.text(f.role('webhook-section-ceiling', advanced)), /읽기 전용 · 자동 승인 차단/);
  f.role('channel-hook-id', advanced).value = 'hook_ci';
  f.role('channel-hook-label', advanced).value = '빌드';
  f.role('channel-hook-routine', advanced).value = 'daily';
  await f.click(f.button('create-webhook', advanced));
  assert.deepEqual(f.calls.at(-1), {
    action: 'upsert_webhook', hook_id: 'hook_ci', label: '빌드', routine_id: 'daily', enabled: true,
  });
  assert.match(D.text(f.role('webhook-ceiling-badge', advanced)), /읽기 전용 · 자동 승인 차단/);
  await f.click(f.button('delete-webhook', advanced), false);
  assert.equal(f.calls.at(-1).action, 'upsert_webhook');
  await f.click(f.button('delete-webhook', advanced));
  assert.deepEqual(f.calls.at(-1), { action: 'delete_webhook', hook_id: 'hook_ci' });
});

test('a late list response and old controls cannot update a disposed page', async () => {
  let release;
  const f = fixture({}, () => new Promise((resolve) => { release = resolve; }));
  const before = D.text(f.doc.app);
  const retry = f.button('reload-messengers');
  f.dispose();
  release({ ok: true, channels: [{ id: 'late', label: '늦은 채널', enabled: true }] });
  await f.ready;
  await f.click(retry);
  assert.deepEqual(f.calls, [{ action: 'list' }]);
  assert.equal(D.text(f.doc.app), before);
});

test('project selector reads ai.workspace.projects, excludes archived projects for new channels, and persists across reopen', async () => {
  const f = fixture({
    channels: [
      { id: 'c_arch', kind: 'slack', label: '보관 연결', enabled: true, project_id: 'proj_archived', sender_allowlist: ['U1'] },
    ],
  });
  await f.ready;
  f.pushSnapshot({ ai: { projects: [{ id: 'legacy_only', name: '구형 경로' }] } });
  f.projects([
    { id: 'proj_live', name: '활성 프로젝트', archived: false },
    { id: 'proj_archived', name: '보관 프로젝트', archived: true },
    { id: 'proj_archived_other', name: '다른 보관 프로젝트', archived: true },
  ]);
  const projectRow = f.match('data-settings-row', 'channel-project')[0];
  assert.match(D.text(projectRow), /보관 프로젝트 \(보관됨\)/);

  // Existing channel assigned to an archived project keeps its own option while excluding other archived projects.
  await f.click(f.button('edit-channel'));
  assert.deepEqual(
    f.role('messenger-project').children.map((opt) => opt.getAttribute('value')),
    ['', 'proj_live', 'proj_archived']
  );
  assert.equal(f.role('messenger-project').value, 'proj_archived');
  f.role('messenger-project').value = 'proj_live';
  await f.click(f.button('save-messenger'));
  assert.equal(f.calls.at(-1).project_id, 'proj_live');
  assert.match(D.text(f.match('data-settings-row', 'channel-project')[0]), /활성 프로젝트/);

  // Reopen edit dialog and verify selection persists and archived projects remain excluded.
  await f.click(f.button('edit-channel'));
  assert.deepEqual(
    f.role('messenger-project').children.map((opt) => opt.getAttribute('value')),
    ['', 'proj_live']
  );
  assert.equal(f.role('messenger-project').value, 'proj_live');
  f.dispose();
});
