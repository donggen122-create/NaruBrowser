'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');
const cloud = require('../../cef-host/extension/cloud-sync.js');
const group = require('../../cef-host/extension/group-sync.js');
const ui = require('../../cef-host/extension/sync-credential.js');

const ENDPOINT = 'https://sync.example.test';
const TARGET = { endpoint: ENDPOINT, account_id: 'Account' };
const TOKEN = `old-device.${'A'.repeat(43)}`;
const REPLACEMENT = `new-device.${'B'.repeat(42)}A`;
const REF = 'saved:01234567-89ab-4cde-8f01-23456789abcd';
const NEXT = 'saved:fedcba98-7654-4321-8abc-0123456789ab';
const MISSING = { ok: true, saved: false, reference: null, device_id: null };
const SAVED = { ok: true, saved: true, reference: REF, device_id: 'old-device' };
const local = (operation, extra) => ({ type: 'naru_sync_credential', operation, ...TARGET, ...extra });

async function mount({ saved = false, incognito = false, remembered = false } = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.Event = Event;
  win.chrome = { extension: { inIncognitoContext: incognito } };
  win.dispatchEvent = (event) => { for (const listener of win.listeners[event.type] || []) listener(event); };
  const ids = [
    'endpoint', 'account', 'object', 'token', 'bookmarks', 'upload', 'read', 'save', 'local-address', 'remote-summary',
    'remote-address', 'conflict', 'conflict-note', 'status', 'folders', 'folder-summary', 'folder-upload', 'folder-import',
    'copies-list', 'copies', 'copies-more', 'copies-summary', 'delete', 'delete-confirm', 'delete-note', 'delete-yes', 'delete-no',
    'remember', 'remember-consent', 'remember-save', 'remember-use', 'remember-forget', 'remember-summary',
    ...['credential', ...['check', 'save', 'use', 'forget', 'confirm', 'cancel', 'review', 'status', 'current',
      'review-title', 'review-target', 'review-note'].map((suffix) => `credential-${suffix}`)],
  ];
  const nodes = Object.fromEntries(ids.map((id) => [id, doc.createElement('div')]));
  doc.getElementById = (id) => nodes[id.slice('sync-'.length)];
  for (const name of ['bookmarks', 'folders', 'copies']) {
    Object.defineProperty(nodes[name], 'firstChild', { get: () => nodes[name].children[0] });
  }
  nodes.credential.hidden = true;
  nodes.object.value = 'naru-bookmark';
  nodes.token.dispatchEvent = (event) => { for (const listener of nodes.token.listeners[event.type] || []) listener(event); };
  const calls = [];
  const state = { credential: saved ? SAVED : MISSING, override: null };
  const api = { command: async (request) => {
    calls.push(request);
    if (request.type === 'naru_device_request') return { ok: true, status: 404, body: {} };
    if (state.override) return state.override(request);
    assert.equal(request.type, 'naru_sync_credential');
    if (request.endpoint !== ENDPOINT || request.account_id !== TARGET.account_id) return MISSING;
    if (request.operation === 'save') {
      assert.equal(request.expected_ref, state.credential.reference);
      state.credential = { ok: true, saved: true, reference: state.credential.saved ? NEXT : REF,
        device_id: request.token.split('.', 1)[0] };
    } else if (request.operation === 'forget') {
      assert.equal(request.expected_ref, state.credential.reference);
      state.credential = MISSING;
    }
    return state.credential;
  } };
  const bookmarksApi = { getTree: async () => [{ id: '0', children: [{ id: '1', folderType: 'bookmarks-bar', children: [] }] }] };
  const storageApi = remembered ? { get: async () => ({ [cloud.CONNECTION_KEY]: TARGET }) } : undefined;
  const load = cloud.mount({ doc, win, api, bookmarksApi, storageApi });
  ui.mount({ doc, win, api, cloud });
  await load;
  const enter = async (id, value) => { nodes[id].value = value; await nodes[id].fire('input'); };
  await enter('endpoint', `${ENDPOINT.toUpperCase()}/`);
  await enter('account', TARGET.account_id);
  const click = (name) => nodes[`credential-${name}`].click();
  return { nodes, win, calls, state, enter, click };
}

test('saved references are canonical v4 UUIDs accepted by bookmarks and group sync, never as raw tokens', async () => {
  for (const token of [TOKEN, REF]) assert.equal(cloud.TOKEN.test(token), true);
  assert.equal(cloud.RAW_TOKEN.test(TOKEN), true);
  assert.equal(cloud.RAW_TOKEN.test(REF), false);
  assert.equal(cloud.SAVED_REFERENCE.test(TOKEN), false);
  for (const bad of [REF.toUpperCase(), REF.replace('4cde', '5cde'), REF.replace('8f01', '7f01'), `${REF}\n`, `${REF}x`]) {
    assert.equal(cloud.TOKEN.test(bad), false, bad);
  }
  const requests = [];
  const command = async (request) => { requests.push(request); return { ok: true, status: 404, body: {} }; };
  await cloud.createSync(command).read({ ...TARGET, object_id: 'naru-bookmark' }, REF);
  await group.createGroupSync(command).read({ ...TARGET, object_id: 'naru-tabgroup-test' }, REF);
  assert.deepEqual(requests.map((request) => request.token), [REF, REF]);
  const unavailable = async () => ({ ok: false, error: TOKEN });
  await assert.rejects(cloud.requestDevice(unavailable, TARGET, REF, 'object_get'), /저장 상태 확인/);
  await assert.rejects(cloud.requestDevice(unavailable, TARGET, TOKEN, 'object_get'), /나루 서버에 연결하지 못했습니다/);
});

test('checking and saving the first device only access local metadata and activation emits input with the reference', async () => {
  const page = await mount();
  const { nodes, calls, enter, click } = page;
  await enter('token', TOKEN);
  assert.equal(nodes['credential-save'].disabled, true);
  await click('save');
  assert.deepEqual(calls, []);
  await click('check');
  assert.deepEqual(calls, [local('status')]);
  assert.match(nodes['credential-status'].textContent, /저장한 기기 토큰이 없습니다/);
  assert.match(nodes['credential-current'].textContent, /직접 입력한/);
  await click('save');
  assert.deepEqual(calls, [local('status'), local('save', { token: TOKEN, expected_ref: null })]);
  assert.equal(nodes.token.value, '');
  assert.match(nodes['credential-status'].textContent, /old-device/);
  assert.equal(nodes['credential-review'].hidden, true);
  assert.equal(nodes.read.disabled, true);
  await click('use');
  assert.deepEqual(calls.at(-1), local('use'));
  assert.equal(nodes.token.value, REF);
  assert.match(nodes['credential-current'].textContent, /저장된 기기 토큰/);
  assert.equal(nodes.read.disabled, false, 'existing bookmark controls reacted to the input event');
  assert.equal(nodes['credential-save'].disabled, true);
  const before = calls.length;
  await click('save');
  assert.equal(calls.length, before, 'a saved reference cannot be saved as a device token');
  await nodes.read.click();
  assert.equal(calls.at(-1).type, 'naru_device_request');
  assert.equal(calls.at(-1).token, REF);
});

test('replacement and forget require matching reviewed state and neither cancellation nor a changed input writes', async () => {
  const { nodes, calls, enter, click } = await mount({ saved: true });
  await click('check');
  await enter('token', REPLACEMENT);
  await click('save');
  assert.equal(nodes['credential-review'].hidden, false);
  assert.match(nodes['credential-review-target'].textContent, /Account.*old-device/);
  assert.match(nodes['credential-review-note'].textContent, /new-device/);
  await click('cancel');
  await click('confirm');
  assert.deepEqual(calls, [local('status')]);
  await click('save');
  await enter('token', TOKEN);
  assert.equal(nodes['credential-review'].hidden, true);
  await click('confirm');
  assert.deepEqual(calls, [local('status')]);
  await enter('token', REPLACEMENT);
  await click('save');
  await click('confirm');
  assert.deepEqual(calls.at(-1), local('save', { token: REPLACEMENT, expected_ref: REF }));
  assert.match(nodes['credential-status'].textContent, /new-device/);
  await click('use');
  assert.equal(nodes.token.value, NEXT);
  await click('forget');
  assert.match(nodes['credential-review-note'].textContent, /예약한 전송은 전송 대기열에서 별도로 취소/);
  await click('cancel');
  assert.equal(nodes.token.value, NEXT);
  await click('forget');
  await click('confirm');
  assert.deepEqual(calls.at(-1), local('forget', { expected_ref: NEXT }));
  assert.equal(nodes.token.value, '');
  assert.equal(nodes['credential-use'].disabled, true);
});

test('scope edits, remembered connection use and page hide drop every active reference without activating another', async () => {
  const { nodes, win, calls, enter, click } = await mount({ saved: true, remembered: true });
  await click('check');
  await click('use');
  assert.equal(nodes.token.value, REF);
  await enter('account', 'account');
  assert.equal(nodes.token.value, '');
  assert.equal(nodes['credential-use'].disabled, true);
  await enter('token', REF);
  assert.equal(nodes.token.value, '', 'pasted references are not bound to the current scope');
  await click('check');
  assert.deepEqual(calls.at(-1), local('status', { account_id: 'account' }));
  assert.match(nodes['credential-status'].textContent, /저장한 기기 토큰이 없습니다/);
  await nodes['remember-use'].click();
  assert.equal(nodes.account.value, TARGET.account_id);
  await click('check');
  await click('use');
  const count = calls.length;
  await nodes['remember-use'].click();
  assert.equal(nodes.token.value, '');
  assert.equal(nodes['credential-use'].disabled, true);
  assert.equal(calls.length, count);
  await click('check');
  await click('use');
  win.dispatchEvent(new Event('pagehide'));
  assert.equal(nodes.token.value, '');
  assert.equal(nodes['credential-use'].disabled, true);
});

test('checks and use ignore late replies and never activate new metadata until selected again', async () => {
  const { nodes, state, enter, click } = await mount({ saved: true });
  let resolve;
  state.override = () => new Promise((done) => { resolve = done; });
  const checking = click('check');
  await enter('endpoint', 'https://other.example.test');
  resolve(SAVED);
  await checking;
  assert.equal(nodes['credential-use'].disabled, true);
  assert.doesNotMatch(nodes['credential-status'].textContent, /old-device/);
  await enter('endpoint', ENDPOINT);
  state.override = null;
  await click('check');
  state.credential = { ok: true, saved: true, device_id: 'new-device', reference: NEXT };
  await click('use');
  assert.equal(nodes.token.value, '');
  assert.match(nodes['credential-status'].textContent, /기기가 바뀌었습니다.*new-device/);
  await click('use');
  assert.equal(nodes.token.value, NEXT);
  state.override = () => ({ ok: false, error: REPLACEMENT });
  await click('check');
  assert.equal(nodes.token.value, '');
  assert.ok(!nodes['credential-status'].textContent.includes(REPLACEMENT));
});

test('private profiles retain manual usage and do not mount the stored credential controls', async () => {
  const { nodes, calls, enter, click } = await mount({ incognito: true });
  assert.equal(nodes.credential.hidden, true);
  await click('check');
  await enter('token', TOKEN);
  await nodes.read.click();
  assert.deepEqual(calls.map((request) => request.type), ['naru_device_request']);
  const html = fs.readFileSync(path.join(__dirname, '../../cef-host/extension/cloud-sync.html'), 'utf8');
  assert.match(html, /src="cloud-sync.js"[^\n]*\r?\n\s*<script src="sync-credential.js"/);
});
