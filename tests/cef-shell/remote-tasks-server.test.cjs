'use strict';
// Point NARU_REMOTE_TASK_SERVER at a built naru-server binary to run the real queue.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const { randomUUID, randomBytes } = require('node:crypto');
const { connection, client, receivedLinkOf, supported } = require('../../cef-host/extension/remote-tasks.js');

const secret = () => randomBytes(32).toString('base64url');
function send(port, method, pathname, token, value) {
  return new Promise((resolve, reject) => {
    const bytes = value === undefined ? null : Buffer.from(JSON.stringify(value));
    const headers = { Authorization: 'Bearer ' + token };
    if (bytes) Object.assign(headers, { 'Content-Type': 'application/json', 'Content-Length': bytes.length });
    const request = http.request({ host: '127.0.0.1', port, method, path: pathname, headers, agent: false,
      signal: AbortSignal.timeout(5000) }, response => {
      let text = '';
      response.setEncoding('utf8').on('data', part => { text += part; });
      response.on('end', () => { try { resolve({ ok: true, status: response.statusCode, body: text ? JSON.parse(text) : null }); } catch (e) { reject(e); } });
    });
    request.on('error', reject);
    request.end(bytes);
  });
}

function createInMemoryExecutor(version = 'fixture-1', activeProfileId = 'default') {
  const active = new Map();
  const completed = new Map();
  const cancelled = new Set();
  const nonces = new Map();
  let nonceSeq = 0;

  return function handle(req) {
    assert.equal(req.type, 'naru_remote_executor');
    const nowMs = Date.now();
    if (req.action === 'cancel') {
      cancelled.add(req.command_id);
      nonces.delete(req.command_id);
      const wasActive = active.delete(req.command_id);
      return { ok: true, command_id: req.command_id, was_active: wasActive };
    }
    if (req.action === 'status') {
      const entry = active.get(req.command_id);
      const card = entry && nowMs < entry.expiresAtMs ? { ...entry.card } : null;
      if (card) delete card.approval_nonce;
      return { ok: true, active_count: active.size, card };
    }
    if (req.action === 'stage') {
      if (completed.has(req.claim_id)) {
        return { ok: true, staged: false, code: 'duplicate_completed_claim', cached_result: structuredClone(completed.get(req.claim_id)) };
      }
      if (cancelled.has(req.command_id)) {
        return { ok: true, staged: false, code: 'cancelled_by_sender', server_report: null };
      }
      if (!supported(req.payload)) {
        return { ok: true, staged: false, code: 'unsupported', reason: 'malformed_payload', server_report: { outcome: 'rejected', reason: 'unsupported' } };
      }
      const leaseSecs = Math.max(1, Math.min(120, Number(req.lease_remaining_secs || 120)));
      const expiresAtMs = nowMs + leaseSecs * 1000;
      const existing = active.get(req.command_id);
      const nonce = (existing && existing.claim_id === req.claim_id && nonces.get(req.command_id)?.nonce) || ('srv-nonce-' + ++nonceSeq);
      nonces.set(req.command_id, { claim_id: req.claim_id, nonce });
      const targetProfileId = req.payload.kind === 'open_url' && req.payload.profile_id ? req.payload.profile_id : null;
      const card = {
        command_id: req.command_id,
        claim_id: req.claim_id,
        sender_device_label: String(req.sender_device_label || '계정 관리자').trim(),
        target_profile_id: targetProfileId,
        active_profile_id: activeProfileId,
        profile_mismatch: Boolean(targetProfileId && activeProfileId && targetProfileId !== activeProfileId),
        kind: req.payload.kind,
        full_text_or_url: req.payload.url || req.payload.text || 'device_info',
        lease_remaining_secs: leaseSecs,
        lease_expires_at_ms: expiresAtMs,
        approval_nonce: nonce,
      };
      active.set(req.command_id, { claim_id: req.claim_id, payload: req.payload, expiresAtMs, card });
      return { ok: true, staged: true, card: structuredClone(card) };
    }
    if (req.action === 'resolve') {
      assert.equal(Object.hasOwn(req, 'app_version'), false);
      if (cancelled.has(req.command_id)) {
        nonces.delete(req.command_id);
        active.delete(req.command_id);
        return { ok: true, code: 'cancelled_by_sender', result: null };
      }
      const pending = nonces.get(req.command_id);
      const entry = active.get(req.command_id);
      if (!pending || !entry || pending.claim_id !== req.claim_id || pending.nonce !== req.approval_nonce) {
        return { ok: false, error: '수신된 작업 상태가 바뀌었습니다. 작업을 다시 확인하세요.' };
      }
      nonces.delete(req.command_id);
      active.delete(req.command_id);
      if (!req.allow || nowMs >= entry.expiresAtMs) {
        const result = { outcome: 'rejected', reason: 'user' };
        completed.set(req.claim_id, result);
        return { ok: true, code: 'resolved', result, reviewed_link: null, target_profile_id: entry.card.target_profile_id, active_profile_id: activeProfileId };
      }
      const p = entry.payload;
      let result;
      let reviewedLink = null;
      if (p.kind === 'device_info') {
        result = { outcome: 'completed', kind: 'device_info', version, capabilities: ['device_info', 'count_text', 'share_link', 'open_url'] };
      } else if (p.kind === 'count_text') {
        result = { outcome: 'completed', kind: 'count_text', count: Array.from(p.text).length };
      } else if (p.kind === 'share_link' || p.kind === 'open_url') {
        result = { outcome: 'completed', kind: p.kind };
        reviewedLink = p.url;
      } else {
        result = { outcome: 'rejected', reason: 'unsupported' };
      }
      completed.set(req.claim_id, result);
      return { ok: true, code: 'resolved', result, reviewed_link: reviewedLink, target_profile_id: entry.card.target_profile_id, active_profile_id: activeProfileId };
    }
    return { ok: false, error: 'unknown executor action' };
  };
}

function environment(port, executor) {
  const storage = new Map();
  return {
    id: () => randomUUID(), now: () => Date.now(),
    store: { getItem: k => storage.get(k), setItem: (k, v) => storage.set(k, v) }, lock: (_, fn) => fn(),
    command: async r => {
      if (r.type === 'naru_remote_executor') {
        return executor(r);
      }
      const paths = {
        device_list: ['GET', '/devices'], command_enqueue: ['PUT', '/commands/' + r.command_id],
        command_claim: ['POST', '/commands/claim'], command_complete: ['POST', '/commands/' + r.command_id + '/result'],
        command_get: ['GET', '/commands/' + r.command_id], command_cancel: ['POST', '/commands/' + r.command_id + '/cancel'],
      };
      const [method, suffix] = paths[r.operation];
      return send(port, method, '/v1/accounts/' + r.account_id + suffix, r.token, r.body);
    },
  };
}

test('two registered devices approve, reject and cancel work through the real Naru queue', {
  skip: !process.env.NARU_REMOTE_TASK_SERVER, timeout: 20000,
}, async t => {
  const root = fs.realpathSync(os.tmpdir());
  const dir = fs.mkdtempSync(path.join(root, 'remote-tasks-'));
  const dataDir = path.join(dir, 'data');
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.toUpperCase().startsWith('NARU_SERVER_')));
  const bootstrap = secret(), admin = secret(), aKey = secret(), bKey = secret();
  Object.assign(env, { NARU_SERVER_BIND: '127.0.0.1:0', NARU_SERVER_DATA_DIR: dataDir, NARU_SERVER_BOOTSTRAP_SECRET: bootstrap });
  const processHandle = spawn(process.env.NARU_REMOTE_TASK_SERVER, [], { env, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] });
  const exit = once(processHandle, 'close');
  t.after(async () => {
    if (processHandle.exitCode === null) processHandle.kill();
    await exit;
    const real = fs.realpathSync(dir);
    assert.equal(path.dirname(real), root);
    assert.match(path.basename(real), /^remote-tasks-[A-Za-z0-9]+$/);
    fs.rmSync(real, { recursive: true, force: true });
  });
  const port = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(Error('Loopback server did not start: ' + output.trim())), 5000);
    let output = '';
    const read = chunk => {
      output = (output + chunk.toString()).slice(-1000);
      const match = /listening on 127\.0\.0\.1:(\d+)\r?\n/.exec(output);
      if (match) { clearTimeout(timer); resolve(Number(match[1])); }
    };
    processHandle.stdout.on('data', read);
    processHandle.stderr.on('data', read);
    processHandle.once('error', e => { clearTimeout(timer); reject(e); });
    processHandle.once('exit', code => { clearTimeout(timer); reject(Error('Loopback server exited early (' + code + '): ' + output.trim())); });
  });
  assert.equal((await send(port, 'POST', '/v1/accounts', bootstrap, { account_id: 'team', admin_secret: admin })).status, 201);
  for (const [id, device_secret] of [['A', aKey], ['B', bKey]]) {
    assert.equal((await send(port, 'PUT', '/v1/accounts/team/devices/' + id, admin, { label: id, device_secret })).status, 201);
  }
  const base = 'http://127.0.0.1:' + port;
  const make = (token, role) => client(connection(base, 'team', token, role), environment(port, createInMemoryExecutor('fixture-1')));
  const sender = make(admin, 'sender'), A = make('A.' + aKey, 'receiver'), B = make('B.' + bKey, 'receiver');
  assert.deepEqual((await sender.devices()).map(d => d.id).sort(), ['A', 'B']);
  const sent = await sender.send('B', { kind: 'count_text', text: '글🌙!' });
  assert.equal(await A.receive(), null);
  const ready = await B.receive();
  assert.equal(ready.id, sent.id);
  await B.decide(ready, true);
  assert.deepEqual((await sender.inspect(sent.id)).result, { outcome: 'completed', kind: 'count_text', count: 3 });
  const meta = await sender.send('A', { kind: 'device_info' });
  await A.decide(await A.receive(), true);
  assert.equal((await sender.inspect(meta.id)).result.version, 'fixture-1');
  const url = 'https://example.test/보낸주소?name=나루#next';
  const shared = await sender.send('B', { kind: 'share_link', url });
  assert.equal(await A.receive(), null);
  const link = await B.receive();
  assert.equal(link.target, 'B');
  assert.equal(link.payload.url, url);
  assert.equal(receivedLinkOf(link), null);
  assert.equal(receivedLinkOf(await B.decide(link, true)), url);
  assert.deepEqual((await sender.inspect(shared.id)).result, { outcome: 'completed', kind: 'share_link' });
  const deny = await sender.send('A', { kind: 'device_info' });
  await A.decide(await A.receive(), false);
  assert.equal((await sender.inspect(deny.id)).result.outcome, 'rejected');
  const cancelled = await sender.send('B', { kind: 'count_text', text: 'x' });
  const viewed = await B.receive();
  await sender.cancel(cancelled.id);
  assert.equal((await B.decide(viewed, true)).status, 'cancelled');
});
