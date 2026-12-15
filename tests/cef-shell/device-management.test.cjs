'use strict';
// Own-account device management: validation shared with the other device screens, and the decisions of the screen
// (which account or device may be created or revoked, and when a late reply or a second press must do nothing).
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const M = require(path.join(ext, 'device-management.js'));
const share = require(path.join(ext, 'conversation-share.js'));
const tasks = require(path.join(ext, 'remote-tasks.js'));
const P = require(path.join(ext, 'pages.js'));

const SECRET = 'A'.repeat(43);
const OTHER_SECRET = 'B'.repeat(43);
const BOOTSTRAP = Buffer.alloc(32, 13).toString('base64url');
const ENDPOINT = 'https://naru.example';
const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };

const roster = (...entries) => entries.map(([id, revoked, label]) => ({ id, label: label ?? `${id} 기기`, revoked: Boolean(revoked) }));

// A fake for `naruApi.command`. `server.devices` is the list the server would return; `hold` pauses the next call.
function rig(devices = roster(['desk'], ['laptop'], ['old', true])) {
  const server = { devices, revokeStatus: 200, calls: [], gate: null };
  const registrations = new Map();
  const accounts = new Map();
  const crypto = { calls: 0, getRandomValues(bytes) {
    assert.equal(bytes.length, 32);
    bytes.fill(251 + this.calls);
    this.calls += 1;
    return bytes;
  } };
  const command = async (request) => {
    server.calls.push(JSON.parse(JSON.stringify(request)));
    if (server.gate) { const gate = server.gate; server.gate = null; await gate; }
    const account = `${request.endpoint}/${request.account_id}`;
    if (request.operation === 'account_create') {
      if (server.rejectAccountCreation) return server.rejectAccountCreation(request);
      if (request.token !== BOOTSTRAP) return { ok: true, status: 401 };
      const previous = accounts.get(account);
      if (previous) return previous === request.body.admin_secret
        ? { ok: true, status: 200, body: { id: request.account_id } }
        : { ok: true, status: 409, body: { error: 'account_exists' } };
      accounts.set(account, request.body.admin_secret);
      return server.overrideAccountCreated?.(request) ?? { ok: true, status: 201, body: { id: request.account_id } };
    }
    if (server.handleRecovery && ['recovery_key_status', 'recovery_key_set', 'account_recover'].includes(request.operation)) {
      return server.handleRecovery(request);
    }
    if (accounts.has(account) && request.token !== accounts.get(account)) return { ok: true, status: 401 };
    if (request.operation === 'device_list' && server.rejectList) return server.rejectList(request);
    if (request.operation === 'device_list') return { ok: true, status: 200, body: { devices: server.devices.map((d) => ({ ...d })) } };
    if (request.operation === 'device_register') {
      const id = request.object_id;
      const device = server.devices.find((d) => d.id === id);
      const prior = registrations.get(id);
      if (device?.revoked) return { ok: true, status: 409, body: { error: 'device_revoked' } };
      if (prior && prior.label === request.body.label && prior.device_secret === request.body.device_secret) {
        return { ok: true, status: 200, body: { id } };
      }
      if (device) return { ok: true, status: 409, body: { error: 'device_exists' } };
      if (server.rejectRegistration) return server.rejectRegistration(request);
      registrations.set(id, request.body);
      server.devices.push({ id, label: request.body.label, revoked: false });
      return server.overrideCreated?.(request) ?? { ok: true, status: 201, body: { id } };
    }
    if (request.operation === 'device_revoke') {
      if (server.revokeStatus === 200) {
        server.devices = server.devices.map((d) => (d.id === request.object_id ? { ...d, revoked: true } : d));
        return { ok: true, status: 200, body: { id: request.object_id, revoked: true } };
      }
      return { ok: true, status: server.revokeStatus, body: null };
    }
    return { ok: false, error: 'unexpected' };
  };
  server.hold = () => { let release; server.gate = new Promise((resolve) => { release = resolve; }); return release; };
  server.revokes = () => server.calls.filter((c) => c.operation === 'device_revoke');
  server.registrations = () => server.calls.filter((c) => c.operation === 'device_register');
  server.creations = () => server.calls.filter((c) => c.operation === 'account_create');
  return { server, command, crypto, manager: M.createManager(command, crypto) };
}
const connect = (manager, extra = {}) =>
  manager.connect({ endpoint: ENDPOINT, account_id: 'home', secret: SECRET, ...extra });

test('origin, account and administrator secret rules agree with the existing device screens', () => {
  for (const endpoint of [ENDPOINT, 'https://naru.example/', 'http://127.0.0.1:48730', 'http://localhost:1/', 'http://[::1]',
    'http://naru.example', 'https://user@naru.example', 'https://naru.example/path', 'https://naru.example/?q', 'https://naru.example/#x',
    'file:///', 'naru.example', '']) {
    let mine = true, theirs = true, tasksAccepts = true;
    try { M.targetOf({ endpoint, account_id: 'home' }); } catch { mine = false; }
    try { share.targetOf({ endpoint, account_id: 'home' }); } catch { theirs = false; }
    try { tasks.connection(endpoint, 'home', SECRET, 'sender'); } catch { tasksAccepts = false; }
    assert.equal(mine, theirs, endpoint);
    assert.equal(mine, tasksAccepts, endpoint);
  }
  assert.deepEqual(M.targetOf({ endpoint: 'https://naru.example/', account_id: ' home_1 ' }), { endpoint: ENDPOINT, account_id: 'home_1' });
  for (const account_id of ['', 'a/b', '..', 'x'.repeat(65), 'a b', '계정']) {
    assert.throws(() => M.targetOf({ endpoint: ENDPOINT, account_id }), /계정 ID/, account_id);
  }
  assert.equal(M.secretOf(` ${SECRET} `), SECRET);
  for (const secret of ['', 'short', `desk.${SECRET}`, `${SECRET}\r\nX: y`, 'A'.repeat(44), '!'.repeat(43)]) {
    assert.throws(() => M.secretOf(secret), /관리자 비밀값/, secret);
  }
  assert.throws(() => tasks.connection(ENDPOINT, 'home', `desk.${SECRET}`, 'sender'));
});

test('connecting reads the list only, with the administrator secret, and keeps no secret in the visible state', async () => {
  const { server, manager } = rig();
  assert.equal(manager.snapshot().connected, false);
  await assert.rejects(manager.refresh(), /연결/);
  assert.equal(server.calls.length, 0, 'nothing is sent before the owner connects');
  await connect(manager);
  assert.deepEqual(server.calls, [{ type: 'naru_device_request', endpoint: ENDPOINT, account_id: 'home', token: SECRET, operation: 'device_list' }]);
  const state = manager.snapshot();
  assert.deepEqual(state.devices.map((d) => [d.id, d.revoked]), [['desk', false], ['laptop', false], ['old', true]]);
  assert.equal(JSON.stringify(state).includes(SECRET), false);
  assert.equal(state.selected, null);
  await assert.rejects(connect(manager), /이미 연결/);
  assert.equal(server.calls.length, 1);
});

test('connect failures and malformed lists leave the screen disconnected', async () => {
  for (const status of [401, 403, 404, 500]) {
    const manager = M.createManager(async () => ({ ok: true, status, body: null }));
    await assert.rejects(connect(manager), (error) => error instanceof Error && error.message.length > 0, String(status));
    assert.equal(manager.snapshot().connected, false);
  }
  const bad = [
    { devices: 'x' }, {}, { devices: [{ id: 'a/b', label: 'x', revoked: false }] },
    { devices: [{ id: 'a', label: 'x', revoked: 'no' }] },
    { devices: [{ id: 'a', label: 'x', revoked: false }, { id: 'a', label: 'y', revoked: true }] },
  ];
  for (const body of bad) {
    const manager = M.createManager(async () => ({ ok: true, status: 200, body }));
    await assert.rejects(connect(manager), /서버 응답/);
    assert.equal(manager.snapshot().connected, false);
  }
  const down = M.createManager(async () => ({ ok: false, error: '연결 실패' }));
  await assert.rejects(connect(down), /연결 실패/);
  await assert.rejects(connect(rig().manager, { secret: `desk.${SECRET}` }), /관리자 비밀값/);
});

test('only an active device can be selected; revoked ones stay visible as revoked', async () => {
  const { manager } = rig();
  await connect(manager);
  assert.throws(() => manager.select('old'), /폐기할 수 있는 기기/);
  assert.throws(() => manager.select('missing'), /폐기할 수 있는 기기/);
  assert.throws(() => manager.prepare(), /선택/, 'no preview without a selection');
  manager.select('laptop');
  assert.deepEqual(manager.prepare(), { endpoint: ENDPOINT, account_id: 'home', id: 'laptop', label: 'laptop 기기' });
  assert.equal(manager.snapshot().devices.find((d) => d.id === 'old').revoked, true);
});

test('cancelling the preview sends no DELETE and revokes nothing', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  const shown = manager.prepare();
  manager.cancel();
  assert.equal(manager.snapshot().review, null);
  await assert.rejects(manager.confirm(shown), /바뀌었/);
  assert.equal(server.revokes().length, 0);
  assert.equal(server.calls.length, 1, 'only the connection read happened');
});

test('confirming revokes exactly the previewed device, then re-reads the list', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  manager.select('laptop');
  const shown = manager.prepare();
  const result = await manager.confirm(shown);
  assert.equal(result.ok, true);
  assert.equal(result.id, 'laptop');
  assert.deepEqual(server.calls.slice(1).map((c) => [c.operation, c.object_id]), [['device_revoke', 'laptop'], ['device_list', undefined]]);
  const revoke = server.revokes()[0];
  assert.deepEqual(revoke, { type: 'naru_device_request', endpoint: ENDPOINT, account_id: 'home', token: SECRET, operation: 'device_revoke', object_id: 'laptop' });
  const state = manager.snapshot();
  assert.deepEqual(state.devices.map((d) => [d.id, d.revoked]), [['desk', false], ['laptop', true], ['old', true]]);
  assert.equal(state.selected, null);
  assert.equal(state.review, null);
  assert.equal(state.busy, false);
});

test('a changed selection or a stale preview never revokes a different device', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  const shown = manager.prepare();
  manager.select('laptop'); // the owner picked another item after the preview
  assert.equal(manager.snapshot().review, null);
  await assert.rejects(manager.confirm(shown), /바뀌었/);
  assert.equal(server.revokes().length, 0);
  const forged = { ...manager.prepare(), id: 'desk' }; // a preview of laptop claiming to be desk
  await assert.rejects(manager.confirm(forged), /바뀌었/);
  await assert.rejects(manager.confirm({ ...manager.snapshot().review, account_id: 'other' }), /바뀌었/);
  await assert.rejects(manager.confirm({ ...manager.snapshot().review, endpoint: 'https://evil.example' }), /바뀌었/);
  await assert.rejects(manager.confirm(null), /바뀌었/);
  assert.equal(server.revokes().length, 0);
  assert.equal((await manager.confirm(manager.snapshot().review)).id, 'laptop');
  assert.deepEqual(server.revokes().map((c) => c.object_id), ['laptop']);
});

test('a double press sends one DELETE', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  const shown = manager.prepare();
  const release = server.hold();
  const first = manager.confirm(shown);
  const second = await manager.confirm(shown);
  const third = await manager.confirm(shown);
  assert.deepEqual([second.stale, third.stale], [true, true]);
  release();
  assert.equal((await first).ok, true);
  assert.equal(server.revokes().length, 1);
  await assert.rejects(manager.confirm(shown), /바뀌었/, 'the used preview cannot be confirmed again');
  assert.equal(server.revokes().length, 1);
});

test('disconnecting while a revoke is in flight drops its late result and clears the secret', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  const shown = manager.prepare();
  const release = server.hold();
  const pending = manager.confirm(shown);
  manager.disconnect();
  release();
  assert.equal((await pending).stale, true);
  assert.equal(server.calls.filter((c) => c.operation === 'device_list').length, 1, 'no refresh after a stale revoke');
  const state = manager.snapshot();
  assert.deepEqual([state.connected, state.devices, state.selected, state.review, state.busy], [false, [], null, null, false]);
  const before = server.calls.length;
  await assert.rejects(manager.refresh(), /연결/);
  assert.throws(() => manager.prepare(), /연결/);
  await assert.rejects(manager.confirm(shown), /바뀌었/);
  assert.equal(server.calls.length, before, 'no call after disconnect, so the secret is not reused');
});

test('a late result of the old connection never changes a new connection or its selection', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  const shown = manager.prepare();
  const release = server.hold();
  const pending = manager.confirm(shown);
  manager.disconnect();
  server.devices = roster(['phone'], ['desk', true]); // the second account's list
  await connect(manager, { account_id: 'work', secret: OTHER_SECRET });
  manager.select('phone');
  release();
  assert.equal((await pending).stale, true);
  const state = manager.snapshot();
  assert.deepEqual([state.account_id, state.selected, state.busy], ['work', 'phone', false]);
  assert.deepEqual(state.devices.map((d) => d.id), ['phone', 'desk']);
  assert.equal(server.revokes().length, 1, 'the one request went out under the first connection');
  assert.equal(server.revokes()[0].token, SECRET);
  assert.equal(server.calls.at(-1).token, OTHER_SECRET);
});

test('a connection or refresh answered after disconnect is dropped', async () => {
  const { server, manager } = rig();
  const release = server.hold();
  const connecting = connect(manager);
  manager.disconnect();
  release();
  assert.equal((await connecting).stale, true);
  assert.equal(manager.snapshot().connected, false);

  await connect(manager);
  const releaseRefresh = server.hold();
  const refreshing = manager.refresh();
  manager.disconnect();
  releaseRefresh();
  assert.equal((await refreshing).stale, true);
  assert.deepEqual(manager.snapshot().devices, []);
});

test('a server failure is not reported as success; the list is still re-read and an already revoked device shows as revoked', async () => {
  const { server, manager } = rig();
  await connect(manager);
  manager.select('desk');
  server.revokeStatus = 500;
  let result = await manager.confirm(manager.prepare());
  assert.equal(result.ok, false);
  assert.match(result.error, /처리하지 못했습니다/);
  assert.equal(result.revoked, false);
  assert.equal(server.calls.at(-1).operation, 'device_list', 'refreshed after the failure');
  assert.equal(manager.snapshot().devices.find((d) => d.id === 'desk').revoked, false);

  // Someone else revoked it meanwhile: the server then no longer finds a live device for the request.
  manager.select('desk');
  const shown = manager.prepare();
  server.devices = server.devices.map((d) => (d.id === 'desk' ? { ...d, revoked: true } : d));
  server.revokeStatus = 404;
  result = await manager.confirm(shown);
  assert.equal(result.ok, false);
  assert.equal(result.already, true);
  assert.equal(manager.snapshot().devices.find((d) => d.id === 'desk').revoked, true);
  assert.equal(manager.snapshot().selected, null);

  // A 200 that does not name the selected device is not a success either.
  manager.select('laptop');
  const odd = M.createManager(async (request) => (request.operation === 'device_revoke'
    ? { ok: true, status: 200, body: { id: 'someone-else', revoked: true } }
    : { ok: true, status: 200, body: { devices: roster(['laptop']) } }));
  await connect(odd);
  odd.select('laptop');
  assert.equal((await odd.confirm(odd.prepare())).ok, false);
});

test('a lost reply is an error, not success, and the owner can look again', async () => {
  let lose = true;
  const manager = M.createManager(async (request) => {
    if (request.operation === 'device_revoke' && lose) { lose = false; return { ok: false, error: '나루 서버에 연결하지 못했습니다.' }; }
    return { ok: true, status: 200, body: { devices: roster(['desk']) } };
  });
  await connect(manager);
  manager.select('desk');
  const result = await manager.confirm(manager.prepare());
  assert.equal(result.ok, false);
  assert.match(result.error, /연결하지 못했습니다/);
  assert.equal(manager.snapshot().busy, false);
  assert.equal(manager.snapshot().devices[0].revoked, false);
});

test('labels are shown as plain bounded text', async () => {
  const { manager } = rig(roster(['a', false, '  <img src=x>\u0007\n긴이름' + '가'.repeat(200)], ['b', false, '']));
  await connect(manager);
  const [a, b] = manager.snapshot().devices;
  assert.equal(/[\u0000-\u001f]/.test(a.label), false);
  assert.ok(Array.from(a.label).length <= 80);
  assert.equal(b.label, 'b');
});

const ENROLLMENT = { id: 'spare-pc_2', label: '내 두 번째 기기' };
const NEW_ACCOUNT = { endpoint: ENDPOINT, account_id: 'first-account', bootstrap: BOOTSTRAP };
const RECOVERY_KEY = Buffer.alloc(32, 41).toString('base64url');
const RECOVER_ACCOUNT = { endpoint: ENDPOINT, account_id: 'home', recoveryKey: RECOVERY_KEY };

function recoveryRig() {
  const fixture = rig(roster(['desk']));
  const { server } = fixture;
  const state = { admin: SECRET, key: '', version: 0, lastRecovery: null };
  server.rejectList = ({ token }) => token === state.admin
    ? { ok: true, status: 200, body: { devices: server.devices } } : { ok: true, status: 401 };
  server.handleRecovery = (request) => {
    const { operation, account_id, token, body } = request;
    const success = () => ({ ok: true, status: 200, body: { id: account_id, enabled: Boolean(state.key), version: state.version } });
    if (operation === 'account_recover') {
      if (state.lastRecovery?.token === token && state.lastRecovery.admin === body.admin_secret) return success();
      if (token !== state.key || !state.key) return { ok: true, status: 401 };
      state.lastRecovery = { token, admin: body.admin_secret };
      state.admin = body.admin_secret;
      state.key = '';
      state.version += 1;
      return state.overrideRecover ? state.overrideRecover(request, success()) : success();
    }
    if (token !== state.admin) return { ok: true, status: 401 };
    if (operation === 'recovery_key_status') return state.overrideStatus ? state.overrideStatus(request) : success();
    if (body.expected_version + 1 === state.version && body.recovery_secret === state.key) return success();
    if (body.expected_version !== state.version) return { ok: true, status: 409, body: { error: 'version_conflict' } };
    state.key = body.recovery_secret;
    state.version += 1;
    state.lastRecovery = null;
    return state.overrideIssue ? state.overrideIssue(request, success()) : success();
  };
  return { ...fixture, state };
}

test('first account review validates the target and bootstrap before any randomness or bridge call', async () => {
  const { server, manager, crypto } = rig([]);
  assert.throws(() => manager.prepareAccountCreation({ ...NEW_ACCOUNT, endpoint: `${ENDPOINT}/v1` }), /서버 주소/);
  assert.throws(() => manager.prepareAccountCreation({ ...NEW_ACCOUNT, account_id: 'first/account' }), /계정 ID/);
  for (const bootstrap of ['', `device.${BOOTSTRAP}`, `${BOOTSTRAP}=`, `${BOOTSTRAP.slice(0, -1)}B`]) {
    assert.throws(() => manager.prepareAccountCreation({ ...NEW_ACCOUNT, bootstrap }), /초기 설정 비밀/);
  }
  const shown = manager.prepareAccountCreation({ ...NEW_ACCOUNT, endpoint: `${ENDPOINT}/`, bootstrap: ` ${BOOTSTRAP} ` });
  assert.deepEqual(shown, { endpoint: ENDPOINT, account_id: NEW_ACCOUNT.account_id });
  assert.equal(manager.accountCreationSecret(), '');
  await assert.rejects(manager.confirmAccountCreation({ ...shown }), /계정 정보를 다시 확인/);
  manager.clearAccountCreation();
  manager.prepareAccountCreation(NEW_ACCOUNT);
  await assert.rejects(manager.confirmAccountCreation(shown), /계정 정보를 다시 확인/);
  assert.equal(crypto.calls, 0);
  assert.deepEqual(server.calls, []);
  assert.equal(JSON.stringify(manager.snapshot()).includes(BOOTSTRAP), false);
});

test('account confirmation writes once and the separate admin secret explicitly connects and registers a device', async () => {
  const { server, manager, crypto } = rig([]);
  const shown = manager.prepareAccountCreation(NEW_ACCOUNT);
  const release = server.hold();
  const creating = manager.confirmAccountCreation(shown);
  assert.equal((await manager.confirmAccountCreation(shown)).stale, true);
  assert.equal(manager.accountCreationSecret(), '');
  release();
  assert.deepEqual(await creating, { stale: false, ok: true });
  const adminSecret = Buffer.alloc(32, 251).toString('base64url');
  assert.notEqual(adminSecret, BOOTSTRAP);
  assert.equal(crypto.calls, 1);
  assert.deepEqual(server.calls, [{ type: 'naru_device_request', operation: 'account_create',
    endpoint: ENDPOINT, account_id: NEW_ACCOUNT.account_id, token: BOOTSTRAP,
    body: { account_id: NEW_ACCOUNT.account_id, admin_secret: adminSecret } }]);
  assert.equal(manager.snapshot().accountReady, true);
  assert.equal(manager.snapshot().connected, false);
  assert.equal(manager.accountCreationSecret(), adminSecret);
  assert.equal(JSON.stringify(manager.snapshot()).includes(adminSecret), false);
  await assert.rejects(manager.confirmAccountCreation(shown), /계정 정보를 다시 확인/);

  server.rejectList = (request) => ({ ok: false, error: request.token });
  await assert.rejects(manager.connectCreatedAccount(), { message: '새 계정에 연결하지 못했습니다. 서버 연결을 확인하고 다시 시도하세요.' });
  assert.equal(manager.accountCreationSecret(), adminSecret);
  server.rejectList = null;
  assert.equal((await manager.connectCreatedAccount()).stale, false);
  assert.equal(manager.snapshot().connected, true);
  assert.deepEqual(manager.snapshot().devices, []);
  assert.equal(manager.accountCreationSecret(), '');
  assert.deepEqual(server.calls.at(-1), { type: 'naru_device_request', operation: 'device_list',
    endpoint: ENDPOINT, account_id: NEW_ACCOUNT.account_id, token: adminSecret });
  assert.equal((await manager.confirmRegistration(manager.prepareRegistration(ENROLLMENT))).ok, true);
  const deviceRequest = server.registrations()[0];
  assert.equal(deviceRequest.token, adminSecret);
  assert.notEqual(deviceRequest.body.device_secret, adminSecret);
  assert.notEqual(deviceRequest.body.device_secret, BOOTSTRAP);
  assert.equal(server.creations().length, 1);
});

test('uncertain account creation retries both original credentials only on explicit confirmation', async () => {
  for (const response of [
    (request) => { throw new Error(`${request.token}.${request.body.admin_secret}`); },
    (request) => ({ ok: false, error: `${request.token}.${request.body.admin_secret}` }),
    (request) => ({ ok: true, status: 201, body: { id: 'other-id', error: request.token } }),
    (request) => ({ ok: true, status: 500, body: { error: request.body.admin_secret } }),
  ]) {
    const { server, manager, crypto } = rig([]);
    server.overrideAccountCreated = response;
    const shown = manager.prepareAccountCreation(NEW_ACCOUNT);
    const result = await manager.confirmAccountCreation(shown);
    const [first] = server.creations();
    assert.equal(server.calls.length, 1);
    assert.match(result.error, /재시도/);
    assert.equal(result.error.includes(first.token) || result.error.includes(first.body.admin_secret), false);
    assert.equal(manager.accountCreationSecret(), '');
    assert.equal(manager.snapshot().accountRetry, true);
    assert.equal(manager.snapshot().accountReview, shown);
    server.rejectAccountCreation = () => ({ ok: true, status: 401 });
    assert.match((await manager.confirmAccountCreation(shown)).error, /초기 설정 비밀.*재시도/);
    assert.equal(manager.snapshot().accountRetry, true);
    server.rejectAccountCreation = null;
    assert.equal((await manager.confirmAccountCreation(shown)).ok, true);
    assert.deepEqual(server.calls, [first, first, first]);
    assert.equal(crypto.calls, 1);
    assert.equal(manager.accountCreationSecret(), first.body.admin_secret);
  }
});

test('a rejected bootstrap or taken account ID offers no admin secret', async () => {
  const { server, manager } = rig([]);
  const wrong = manager.prepareAccountCreation({ ...NEW_ACCOUNT, bootstrap: SECRET });
  assert.match((await manager.confirmAccountCreation(wrong)).error, /초기 설정 비밀/);
  assert.equal(manager.snapshot().accountReview, null);
  assert.equal(manager.accountCreationSecret(), '');

  assert.equal((await manager.confirmAccountCreation(manager.prepareAccountCreation(NEW_ACCOUNT))).ok, true);
  manager.clearAccountCreation();
  const conflict = await manager.confirmAccountCreation(manager.prepareAccountCreation(NEW_ACCOUNT));
  assert.match(conflict.error, /이미 사용 중인 계정 ID/);
  assert.equal(manager.snapshot().accountReview, null);
  assert.equal(manager.accountCreationSecret(), '');
  assert.equal(server.creations().length, 3);
});

test('account creation fails safely without randomness and drops a late result after disconnect', async () => {
  const { server, manager, command } = rig([]);
  const noCrypto = M.createManager(command, null);
  await assert.rejects(noCrypto.confirmAccountCreation(noCrypto.prepareAccountCreation(NEW_ACCOUNT)), /관리자 비밀값을 만들지 못했습니다/);
  assert.deepEqual(server.calls, []);
  const release = server.hold();
  const pending = manager.confirmAccountCreation(manager.prepareAccountCreation(NEW_ACCOUNT));
  manager.disconnect();
  await connect(manager);
  release();
  assert.equal((await pending).stale, true);
  assert.equal(manager.snapshot().account_id, 'home');
  assert.equal(manager.snapshot().accountReview, null);
  assert.equal(manager.accountCreationSecret(), '');
});

test('recovery key status is an explicit administrator read and rejects old servers or malformed replies', async () => {
  const { server, state, manager } = recoveryRig();
  await assert.rejects(manager.readRecoveryKey(), /연결/);
  await connect(manager);
  assert.throws(() => manager.prepareRecoveryKey(), /상태를 먼저 확인/);
  assert.deepEqual(server.calls.map((c) => c.operation), ['device_list']);
  state.overrideStatus = () => ({ ok: true, status: 404 });
  await assert.rejects(manager.readRecoveryKey(), /베타65 이상/);
  for (const body of [{ id: 'elsewhere', enabled: false, version: 0 }, { id: 'home', enabled: 'false', version: 0 },
    { id: 'home', enabled: false, version: -1 }, { id: 'home', enabled: false, version: Number.MAX_SAFE_INTEGER + 1 }]) {
    state.overrideStatus = () => ({ ok: true, status: 200, body });
    await assert.rejects(manager.readRecoveryKey(), /서버 응답/);
    assert.equal(manager.snapshot().recoveryKeyState, null);
  }
  state.overrideStatus = null;
  assert.deepEqual(await manager.readRecoveryKey(), { stale: false });
  assert.deepEqual(server.calls.at(-1), { type: 'naru_device_request', operation: 'recovery_key_status',
    endpoint: ENDPOINT, account_id: 'home', token: SECRET });
  assert.deepEqual(manager.snapshot().recoveryKeyState, { enabled: false, version: 0 });
});

test('recovery key issuance retries unchanged after a lost reply and requires a new read and confirmation after conflict', async () => {
  const { server, state, manager, crypto } = recoveryRig();
  await connect(manager);
  await manager.readRecoveryKey();
  const preview = manager.prepareRecoveryKey();
  assert.deepEqual(preview, { endpoint: ENDPOINT, account_id: 'home', version: 0, enabled: false });
  assert.equal(crypto.calls, 0);
  await assert.rejects(manager.confirmRecoveryKey({ ...preview }), /다시 확인/);
  state.overrideIssue = (request) => ({ ok: false, error: `${request.token}.${request.body.recovery_secret}` });
  const release = server.hold();
  const issuing = manager.confirmRecoveryKey(preview);
  assert.equal((await manager.confirmRecoveryKey(preview)).stale, true);
  release();
  const result = await issuing;
  const first = server.calls.at(-1);
  const secret = Buffer.alloc(32, 251).toString('base64url');
  assert.deepEqual(first, { type: 'naru_device_request', operation: 'recovery_key_set',
    endpoint: ENDPOINT, account_id: 'home', token: SECRET, body: { expected_version: 0, recovery_secret: secret } });
  assert.match(result.error, /재시도/);
  assert.equal(result.error.includes(secret), false);
  assert.equal(manager.recoveryKeySecret(), '');
  assert.equal(manager.snapshot().recoveryKeyRetry, true);
  assert.equal((await manager.readRecoveryKey()).stale, true);
  assert.equal((await manager.confirmRecoveryKey(preview)).ok, true);
  assert.deepEqual(server.calls.slice(-2), [first, first]);
  assert.equal(crypto.calls, 1);
  assert.equal(manager.recoveryKeySecret(), secret);
  assert.equal(JSON.stringify(manager.snapshot()).includes(secret), false);
  manager.clearRecoveryKey();

  const rotation = manager.prepareRecoveryKey();
  assert.equal(rotation.version, 1);
  state.version += 1;
  state.key = RECOVERY_KEY;
  const conflict = await manager.confirmRecoveryKey(rotation);
  assert.match(conflict.error, /상태가 바뀌었습니다/);
  assert.equal(server.calls.at(-1).operation, 'recovery_key_set');
  assert.equal(manager.snapshot().recoveryKeyState, null);
  assert.equal(manager.snapshot().recoveryKeyRetry, false);
  assert.equal(manager.recoveryKeySecret(), '');
  assert.throws(() => manager.prepareRecoveryKey(), /상태를 먼저 확인/);
  await manager.readRecoveryKey();
  state.overrideIssue = null;
  assert.equal((await manager.confirmRecoveryKey(manager.prepareRecoveryKey())).ok, true);
  assert.equal(server.calls.at(-1).body.expected_version, 2);
  assert.notEqual(manager.recoveryKeySecret(), secret);
  manager.disconnect();
  assert.equal(manager.recoveryKeySecret(), '');
});

test('a malformed recovery key issuance reply retains the request without showing the secret, and disconnect drops late completion', async () => {
  for (const body of [{ id: 'other', enabled: true, version: 1 }, { id: 'home', enabled: false, version: 1 },
    { id: 'home', enabled: true, version: 2 }]) {
    const { state, manager } = recoveryRig();
    await connect(manager);
    await manager.readRecoveryKey();
    state.overrideIssue = () => ({ ok: true, status: 200, body });
    const shown = manager.prepareRecoveryKey();
    assert.match((await manager.confirmRecoveryKey(shown)).error, /재시도/);
    assert.equal(manager.recoveryKeySecret(), '');
    assert.equal(manager.snapshot().recoveryKeyRetry, true);
    assert.equal((await manager.confirmRecoveryKey(shown)).ok, true);
  }
  const { server, manager } = recoveryRig();
  await connect(manager);
  await manager.readRecoveryKey();
  const release = server.hold();
  const pending = manager.confirmRecoveryKey(manager.prepareRecoveryKey());
  manager.disconnect();
  release();
  assert.equal((await pending).stale, true);
  assert.equal(manager.snapshot().recoveryKeyState, null);
  assert.equal(manager.recoveryKeySecret(), '');
});

test('account recovery keeps the original key and generated administrator secret after ambiguous success', async () => {
  for (const response of [
    (request) => { throw new Error(`${request.token}.${request.body.admin_secret}`); },
    () => ({ ok: true, status: 200, body: { id: 'other', enabled: false, version: 2 } }),
    () => ({ ok: true, status: 200, body: { id: 'home', enabled: true, version: 2 } }),
    () => ({ ok: true, status: 200, body: { id: 'home', enabled: false, version: 0 } }),
  ]) {
    const { server, state, manager, crypto } = recoveryRig();
    state.key = RECOVERY_KEY;
    state.version = 1;
    state.overrideRecover = response;
    assert.throws(() => manager.prepareAccountRecovery({ ...RECOVER_ACCOUNT, recoveryKey: `${RECOVERY_KEY}=` }), /복구 키/);
    const shown = manager.prepareAccountRecovery(RECOVER_ACCOUNT);
    assert.deepEqual(shown, { endpoint: ENDPOINT, account_id: 'home' });
    assert.deepEqual(server.calls, []);
    assert.equal(crypto.calls, 0);
    const result = await manager.confirmAccountCreation(shown);
    const admin = Buffer.alloc(32, 251).toString('base64url');
    const [first] = server.calls;
    assert.deepEqual(first, { type: 'naru_device_request', operation: 'account_recover', endpoint: ENDPOINT,
      account_id: 'home', token: RECOVERY_KEY, body: { admin_secret: admin } });
    assert.match(result.error, /재시도/);
    assert.equal(result.error.includes(admin) || result.error.includes(RECOVERY_KEY), false);
    assert.equal(manager.accountCreationSecret(), '');
    assert.equal((await manager.confirmAccountCreation(shown)).ok, true);
    assert.deepEqual(server.calls, [first, first]);
    assert.equal(manager.accountCreationSecret(), admin);
    assert.equal(manager.snapshot().connected, false);
    assert.equal(crypto.calls, 1);

    await manager.connectCreatedAccount();
    assert.deepEqual(manager.snapshot().devices, roster(['desk']));
    assert.equal(server.calls.at(-1).token, admin);
    await manager.readRecoveryKey();
    assert.deepEqual(manager.snapshot().recoveryKeyState, { enabled: false, version: 2 });
    manager.disconnect();
    await assert.rejects(connect(manager), /관리자 비밀값/);
    const rejected = await manager.confirmAccountCreation(manager.prepareAccountRecovery(RECOVER_ACCOUNT));
    assert.match(rejected.error, /복구 키를 확인/);
    assert.equal(manager.accountCreationSecret(), '');
  }
});

test('registration review validates identity and UTF-8 labels without randomness or a write', async () => {
  const { server, manager, crypto } = rig([]);
  assert.throws(() => manager.prepareRegistration(ENROLLMENT), /연결/);
  await connect(manager);
  for (const id of ['', 'a/b', 'a b', '한글', 'a'.repeat(65)]) {
    assert.throws(() => manager.prepareRegistration({ ...ENROLLMENT, id }), /기기 ID/);
  }
  for (const label of ['', '  ', '\u0085이름', '이름\t', '\ud800']) {
    assert.throws(() => manager.prepareRegistration({ ...ENROLLMENT, label }), /기기 이름/);
  }
  for (const label of ['a'.repeat(81), '한'.repeat(27), '😀'.repeat(21)]) {
    assert.throws(() => manager.prepareRegistration({ ...ENROLLMENT, label }), /UTF-8 기준 80바이트/);
  }
  for (const label of ['a'.repeat(80), '한'.repeat(26) + 'ab', '😀'.repeat(20)]) {
    const shown = manager.prepareRegistration({ ...ENROLLMENT, label });
    assert.deepEqual(shown, { endpoint: ENDPOINT, account_id: 'home', id: ENROLLMENT.id, label });
    manager.clearRegistration();
  }
  const old = manager.prepareRegistration(ENROLLMENT);
  await assert.rejects(manager.confirmRegistration({ ...old }), /등록 정보를 다시 확인/);
  manager.clearRegistration();
  manager.prepareRegistration(ENROLLMENT);
  await assert.rejects(manager.confirmRegistration(old), /등록 정보를 다시 확인/);
  assert.equal(crypto.calls, 0);
  assert.equal(manager.registrationToken(), '');
  assert.equal(server.calls.length, 1);
});

test('registration confirmation writes exactly once and offers the full token only after matching success', async () => {
  const { server, manager, crypto } = rig(roster(['old', true]));
  await connect(manager);
  const shown = manager.prepareRegistration(ENROLLMENT);
  const release = server.hold();
  const pending = manager.confirmRegistration(shown);
  assert.equal((await manager.confirmRegistration(shown)).stale, true);
  assert.equal(manager.registrationToken(), '');
  assert.equal(crypto.calls, 1);
  release();
  assert.deepEqual(await pending, { stale: false, ok: true });
  const deviceSecret = Buffer.alloc(32, 251).toString('base64url');
  assert.match(deviceSecret, /^[A-Za-z0-9_-]{43}$/);
  assert.deepEqual(server.calls.slice(1), [{ type: 'naru_device_request', operation: 'device_register',
    endpoint: ENDPOINT, account_id: 'home', token: SECRET, object_id: ENROLLMENT.id,
    body: { label: ENROLLMENT.label, device_secret: deviceSecret } }]);
  assert.equal(manager.snapshot().registrationReady, true);
  assert.equal(JSON.stringify(manager.snapshot()).includes(deviceSecret), false);
  assert.equal(manager.registrationToken(), `${ENROLLMENT.id}.${deviceSecret}`);
  await assert.rejects(manager.confirmRegistration(shown), /등록 정보를 다시 확인/);
  await manager.refresh();
  assert.deepEqual(manager.snapshot().devices.find((d) => d.id === ENROLLMENT.id), { ...ENROLLMENT, revoked: false });
  assert.equal(server.registrations().length, 1);
  manager.clearRegistration();
  assert.equal(manager.registrationToken(), '');
  assert.equal(manager.snapshot().registrationReady, false);
});

test('an ambiguous write retains the same request for an explicit retry even after a list refresh', async () => {
  for (const response of [
    (request) => { throw new Error(request.body.device_secret); },
    (request) => ({ ok: false, error: request.body.device_secret }),
    (request) => ({ ok: true, status: 201, body: { id: 'wrong-id', error: request.body.device_secret } }),
    (request) => ({ ok: true, status: 500, body: { error: request.body.device_secret } }),
  ]) {
    const { server, manager, crypto } = rig();
    await connect(manager);
    server.overrideCreated = response;
    const shown = manager.prepareRegistration(ENROLLMENT);
    const result = await manager.confirmRegistration(shown);
    const [first] = server.registrations();
    assert.match(result.error, /재시도/);
    assert.equal(result.error.includes(first.body.device_secret), false);
    assert.equal(JSON.stringify(manager.snapshot()).includes(first.body.device_secret), false);
    assert.equal(manager.registrationToken(), '');
    assert.equal(manager.snapshot().registrationRetry, true);
    assert.equal(manager.snapshot().registrationReview, shown);
    await manager.refresh();
    assert.ok(manager.snapshot().devices.some((d) => d.id === ENROLLMENT.id));
    assert.equal(server.registrations().length, 1);
    assert.equal((await manager.confirmRegistration(shown)).ok, true);
    assert.deepEqual(server.registrations(), [first, first]);
    assert.equal(crypto.calls, 1);
    assert.equal(manager.registrationToken(), `${ENROLLMENT.id}.${first.body.device_secret}`);
  }
});

test('conflicts and definite registration rejections do not expose a token', async () => {
  const { server, manager, crypto } = rig();
  await connect(manager);
  for (const [id, expected] of [['desk', /이미 등록/], ['old', /폐기된 기기 ID/]]) {
    const result = await manager.confirmRegistration(manager.prepareRegistration({ ...ENROLLMENT, id }));
    assert.match(result.error, expected);
    assert.equal(manager.snapshot().registrationReview, null);
    assert.equal(manager.registrationToken(), '');
  }
  for (const [status, code, expected] of [
    [400, 'invalid_label', /기기 이름/], [400, 'invalid_secret', /등록 정보/],
    [401, 'unauthorized', /관리자 비밀값/], [403, 'unauthorized', /관리자 비밀값/],
    [507, 'device_capacity', /한도/],
  ]) {
    server.rejectRegistration = () => ({ ok: true, status, body: { error: code } });
    const result = await manager.confirmRegistration(manager.prepareRegistration(ENROLLMENT));
    assert.match(result.error, expected);
    assert.equal(manager.snapshot().registrationRetry, false);
    assert.equal(manager.registrationToken(), '');
  }
  assert.equal(crypto.calls, server.registrations().length);
});

test('registration fails safely without Web Crypto and disconnect drops an in-flight attempt', async () => {
  const { server, manager, command } = rig();
  const noCrypto = M.createManager(command, null);
  await connect(noCrypto);
  await assert.rejects(noCrypto.confirmRegistration(noCrypto.prepareRegistration(ENROLLMENT)), /토큰을 만들지 못했습니다/);
  assert.equal(server.registrations().length, 0);
  await connect(manager);
  const release = server.hold();
  const pending = manager.confirmRegistration(manager.prepareRegistration(ENROLLMENT));
  manager.disconnect();
  await connect(manager, { account_id: 'work', secret: OTHER_SECRET });
  release();
  assert.equal((await pending).stale, true);
  assert.equal(manager.snapshot().account_id, 'work');
  assert.equal(manager.snapshot().registrationReview, null);
  assert.equal(manager.registrationToken(), '');
  assert.equal(server.registrations().length, 1);
});

function mountPage({ command, crypto }) {
  const html = fs.readFileSync(path.join(ext, 'device-management.html'), 'utf8');
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const elements = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g), ([, tag, id]) => [id, doc.createElement(tag)]));
  doc.getElementById = (id) => elements.get(id);
  const element = (id) => doc.getElementById(id);
  const createElement = doc.createElement;
  doc.createElement = (tag) => Object.assign(createElement(tag), {
    dataset: {}, append(...items) { items.forEach((item) => this.appendChild(item)); },
  });
  Object.assign(element('device-list'), {
    append(...items) { items.forEach((item) => this.appendChild(item)); },
    replaceChildren() { for (const item of [...this.children]) this.removeChild(item); },
  });
  const clipboard = [];
  win.crypto = crypto;
  win.navigator = { clipboard: { writeText: async (text) => { clipboard.push(text); } } };
  M.mount({ doc, win, command });
  return { element, clipboard, win };
}

test('the page issues and recovers with explicit credential controls, then clears values on disconnect and page hide', async () => {
  const fixture = recoveryRig();
  const { server } = fixture;
  const { element, clipboard, win } = mountPage(fixture);
  element('endpoint').value = ENDPOINT;
  element('account').value = 'home';
  assert.equal(element('recovery-key-section').hidden, true);
  element('secret').value = SECRET;
  await element('connect-form').fire('submit');
  assert.equal(element('recovery-key-section').hidden, false);
  assert.equal(element('recovery-key-panel').hidden, true);
  assert.deepEqual(server.calls.map((c) => c.operation), ['device_list']);
  await element('recovery-key-manage').click();
  assert.equal(element('recovery-key-summary').textContent, '복구 키 미발급');
  await element('recovery-key-review').click();
  assert.equal(element('recovery-key-review-server').textContent, ENDPOINT);
  assert.equal(element('recovery-key-review-account').textContent, 'home');
  assert.equal(server.calls.length, 2);
  await element('recovery-key-confirm').click();
  assert.equal(element('recovery-key-output').hidden, false);
  assert.equal(element('recovery-key-secret').value, '');
  assert.deepEqual(clipboard, []);
  await element('recovery-key-copy').click();
  const [issued] = clipboard;
  assert.equal(issued, server.calls.at(-1).body.recovery_secret);
  assert.equal(element('recovery-key-secret').value, '');
  await element('recovery-key-reveal').click();
  assert.equal(element('recovery-key-secret').value, issued);
  await element('disconnect').click();
  assert.equal(element('recovery-key-secret').value, '');

  await element('account-recover-start').click();
  assert.equal(element('account-access-initial-label').textContent, '복구 키');
  element('account-create-bootstrap').value = issued;
  await element('account-create-form').fire('submit');
  assert.equal(element('account-create-bootstrap').value, '');
  assert.equal(element('account-recover-effects').hidden, false);
  assert.equal(server.calls.length, 3);
  await element('account-create-confirm').click();
  assert.equal(server.calls.at(-1).operation, 'account_recover');
  assert.equal(element('account-create-secret').value, '');
  assert.equal(element('account-create-connect').disabled, true);
  assert.equal(element('account-recover-next').hidden, false);
  await element('account-create-reveal').click();
  assert.equal(element('account-create-secret').value, server.calls.at(-1).body.admin_secret);
  assert.equal(element('account-create-connect').disabled, false);
  await element('account-create-connect').click();
  assert.equal(server.calls.at(-1).operation, 'device_list');
  assert.equal(element('account-create-secret').value, '');
  assert.equal(element('recovery-key-panel').hidden, true);
  await element('recovery-key-manage').click();
  assert.equal(element('recovery-key-summary').textContent, '복구 키 미발급');
  await element('recovery-key-review').click();
  await element('recovery-key-confirm').click();
  await element('recovery-key-reveal').click();
  assert.notEqual(element('recovery-key-secret').value, issued);
  for (const onPageHide of win.listeners.pagehide) onPageHide();
  assert.equal(element('recovery-key-secret').value, '');
  assert.equal(element('recovery-key-section').hidden, true);
  assert.deepEqual(clipboard, [issued]);
});

test('the account page clears initial and generated credentials on cancel, target edits, connection and page hide', async () => {
  const fixture = rig([]);
  const { server } = fixture;
  const { element, clipboard, win } = mountPage(fixture);
  assert.equal(element('account-create-section').hidden, true);
  element('endpoint').value = ENDPOINT;
  element('account').value = NEW_ACCOUNT.account_id;
  element('secret').value = SECRET;
  await element('account-create-start').click();
  assert.equal(element('account-create-section').hidden, false);
  assert.equal(element('admin-secret-field').hidden, true);
  assert.equal(element('secret').value, '');
  await element('connect-form').fire('submit');
  assert.deepEqual(server.calls, []);

  element('account-create-bootstrap').value = BOOTSTRAP;
  await element('account').fire('input');
  assert.equal(element('account-create-bootstrap').value, '');
  element('account-create-bootstrap').value = BOOTSTRAP;
  await element('account-create-form').fire('submit');
  assert.equal(element('account-create-review-server').textContent, ENDPOINT);
  assert.equal(element('account-create-review-account').textContent, NEW_ACCOUNT.account_id);
  assert.equal(element('account-create-bootstrap').value, '');
  assert.equal(element('connection-inputs').disabled, true);
  assert.deepEqual(server.calls, []);
  await element('account-create-cancel').click();
  assert.equal(element('account-create-section').hidden, true);
  assert.equal(element('account-create-review-section').hidden, true);

  async function createAccount(id) {
    element('account').value = id;
    await element('account-create-start').click();
    element('account-create-bootstrap').value = BOOTSTRAP;
    await element('account-create-form').fire('submit');
    await element('account-create-confirm').click();
    assert.equal(element('account-create-output').hidden, false);
    assert.equal(element('account-create-secret').value, '');
    assert.equal(element('account-create-secret-field').hidden, true);
    assert.equal(element('account-create-connect').disabled, true);
    const calls = server.calls.length;
    await element('account-create-connect').click();
    assert.equal(server.calls.length, calls);
    return server.creations().at(-1).body.admin_secret;
  }

  const first = await createAccount(NEW_ACCOUNT.account_id);
  assert.deepEqual(clipboard, []);
  await element('account-create-reveal').click();
  assert.equal(element('account-create-secret-field').hidden, false);
  assert.equal(element('account-create-connect').disabled, false);
  assert.equal(element('account-create-secret').value, first);
  assert.deepEqual(element('account-create-secret').selection, [0, first.length]);
  await element('account-create-connect').click();
  assert.equal(element('account-create-section').hidden, true);
  assert.equal(element('account-create-secret').value, '');
  assert.equal(element('account-create-output').hidden, true);
  assert.equal(element('register-section').hidden, false);
  assert.deepEqual(server.calls.map((c) => c.operation), ['account_create', 'device_list']);
  await element('disconnect').click();

  const second = await createAccount('other-account');
  await element('account-create-copy').click();
  assert.deepEqual(clipboard, [second]);
  assert.equal(element('account-create-secret').value, '');
  assert.equal(element('account-create-connect').disabled, false);
  await element('account-create-reveal').click();
  for (const onPageHide of win.listeners.pagehide) onPageHide();
  assert.equal(element('account-create-secret').value, '');
  assert.equal(element('account-create-bootstrap').value, '');
  assert.equal(element('account-create-section').hidden, true);
  assert.equal(element('account-create-connect').disabled, true);
  assert.deepEqual(clipboard, [second]);
});

test('the registration page hides the token until reveal or copy and drops it on clear and page hide', async () => {
  const fixture = rig([]);
  const { server } = fixture;
  const { element, clipboard, win } = mountPage(fixture);
  assert.equal(element('register-section').hidden, true);
  element('endpoint').value = ENDPOINT;
  element('account').value = 'home';
  element('secret').value = SECRET;
  await element('connect-form').fire('submit');
  assert.equal(element('register-section').hidden, false);
  assert.equal(element('empty').hidden, false);
  assert.equal(element('register-inputs').disabled, false);

  async function register(id) {
    element('register-id').value = id;
    element('register-label').value = ENROLLMENT.label;
    await element('register-form').fire('submit');
    assert.equal(element('register-review-server').textContent, ENDPOINT);
    assert.equal(element('register-review-account').textContent, 'home');
    assert.equal(element('register-review-id').textContent, id);
    assert.equal(element('register-review-label').textContent, ENROLLMENT.label);
    assert.equal(element('register-token').value, '');
    await element('register-confirm').click();
    assert.equal(element('register-output').hidden, false);
    assert.equal(element('register-token-field').hidden, true);
    assert.equal(element('register-token').value, '');
    return `${id}.${server.registrations().at(-1).body.device_secret}`;
  }

  const first = await register(ENROLLMENT.id);
  assert.deepEqual(clipboard, []);
  await element('register-reveal').click();
  assert.equal(element('register-token').value, first);
  assert.deepEqual(element('register-token').selection, [0, first.length]);
  await element('register-clear').click();
  assert.equal(element('register-token').value, '');
  assert.equal(element('register-output').hidden, true);

  const second = await register('second');
  await element('register-copy').click();
  assert.deepEqual(clipboard, [second]);
  assert.equal(element('register-token').value, '');
  await element('register-reveal').click();
  for (const onPageHide of win.listeners.pagehide) onPageHide();
  assert.equal(element('register-section').hidden, true);
  assert.equal(element('register-token').value, '');
  assert.equal(element('register-output').hidden, true);
  assert.equal(element('secret').value, '');
  assert.deepEqual(clipboard, [second]);
});

test('the page is a fixed built-in page with no inline script and only the device bridge', () => {
  const html = fs.readFileSync(path.join(ext, 'device-management.html'), 'utf8');
  assert.match(html, /<script src="naru-api\.js"><\/script>\s*<script src="device-management\.js"><\/script>/);
  assert.equal(/<script(?![^>]*\ssrc=)/.test(html), false);
  assert.match(html, /id="secret" type="password" autocomplete="off"/);
  const source = fs.readFileSync(path.join(ext, 'device-management.js'), 'utf8');
  for (const forbidden of [/\blocalStorage\b/, /\bsessionStorage\b/, /console\./, /\bfetch\(/, /XMLHttpRequest/, /chrome\.storage/, /indexedDB/]) {
    assert.equal(forbidden.test(source), false, String(forbidden));
  }
  assert.match(source, /addEventListener\("pagehide"/);
});

test('the devices compatibility address links once to the protected device manager', async () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  win.top = win;
  win.location = { pathname: '/settings.html', hash: '#devices' };
  const api = D.fakeApi();
  const chrome = D.fakeChrome();
  const page = P.PAGES.settings({ doc, win, chrome, api });
  await flush();
  const links = D.all(doc.app, (element) => element.getAttribute('href') === 'device-management.html');
  assert.equal(links.length, 1);
  assert.equal(links[0].textContent, '내 기기 관리');
  assert.equal(D.all(doc.app, (element) => element.getAttribute('data-page') === 'devices').length, 0);
  assert.deepEqual(api.commands, []);
  assert.deepEqual(chrome.log.created, []);
  page.dispose();

  const extDoc = D.makeDoc();
  const extWin = D.fakeWin();
  extWin.top = extWin;
  extWin.location = { pathname: '/settings.html', hash: '#extensions' };
  const extPage = P.PAGES.settings({ doc: extDoc, win: extWin, chrome: D.fakeChrome(), api: D.fakeApi() });
  await flush();
  assert.equal(D.all(extDoc.app, (element) => element.getAttribute('href') === 'device-management.html').length, 0);
  D.one(extDoc.app, 'extensions-panel');
  extPage.dispose();
});
