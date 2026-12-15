'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const {
  client,
  connection,
  mount,
  receivedLinkOf,
  stagedCardOf,
  supported,
} = require('../../cef-host/extension/remote-tasks.js');

const secret = 'A'.repeat(43);

function createMockExecutor({ now, activeProfileId = 'default', version = '2.0' }) {
  const active = new Map();
  const completed = new Map();
  const cancelled = new Set();
  const nonces = new Map();
  let nonceSeq = 0;
  let runs = 0;
  const actions = [];

  function handle(req) {
    assert.equal(req.type, 'naru_remote_executor');
    actions.push(structuredClone(req));
    const currentMs = now();

    if (req.action === 'cancel') {
      cancelled.add(req.command_id);
      nonces.delete(req.command_id);
      const wasActive = active.delete(req.command_id);
      return { ok: true, command_id: req.command_id, was_active: wasActive };
    }

    if (req.action === 'status') {
      const entry = active.get(req.command_id);
      const card = entry && currentMs < entry.expiresAtMs ? { ...entry.card } : null;
      if (card) delete card.approval_nonce;
      return { ok: true, active_count: active.size, card };
    }

    if (req.action === 'stage') {
      if (completed.has(req.claim_id)) {
        return {
          ok: true,
          staged: false,
          code: 'duplicate_completed_claim',
          cached_result: structuredClone(completed.get(req.claim_id)),
        };
      }
      if (cancelled.has(req.command_id)) {
        return { ok: true, staged: false, code: 'cancelled_by_sender', server_report: null };
      }
      const sender = typeof req.sender_device_label === 'string' ? req.sender_device_label.trim() : '';
      if (!sender || sender.length > 80 || /[\p{Cc}\p{Cf}]/u.test(sender)) {
        return {
          ok: true,
          staged: false,
          code: 'unsupported',
          reason: 'invalid_sender_label',
          server_report: { outcome: 'rejected', reason: 'unsupported' },
        };
      }
      if (!supported(req.payload)) {
        return {
          ok: true,
          staged: false,
          code: 'unsupported',
          reason: 'malformed_payload',
          server_report: { outcome: 'rejected', reason: 'unsupported' },
        };
      }
      const leaseSecs = Math.max(1, Math.min(120, Number(req.lease_remaining_secs || 120)));
      const requestedExpiresMs = currentMs + leaseSecs * 1000;
      const existing = active.get(req.command_id);
      let expiresAtMs = requestedExpiresMs;
      let nonce;
      if (existing && existing.claim_id === req.claim_id && currentMs < existing.expiresAtMs) {
        expiresAtMs = Math.min(existing.expiresAtMs, requestedExpiresMs);
        nonce = nonces.get(req.command_id)?.nonce;
      }
      if (!nonce) {
        nonce = 'nonce-' + ++nonceSeq;
        nonces.set(req.command_id, { claim_id: req.claim_id, nonce });
      }
      const targetProfileId = req.payload.kind === 'open_url' && req.payload.profile_id
        ? req.payload.profile_id : null;
      const profileMismatch = Boolean(targetProfileId && activeProfileId && targetProfileId !== activeProfileId);
      const fullTextOrUrl = req.payload.kind === 'share_link' || req.payload.kind === 'open_url'
        ? req.payload.url
        : req.payload.kind === 'count_text' ? req.payload.text : 'device_info';
      const card = {
        command_id: req.command_id,
        claim_id: req.claim_id,
        sender_device_label: sender,
        target_profile_id: targetProfileId,
        active_profile_id: activeProfileId,
        profile_mismatch: profileMismatch,
        kind: req.payload.kind,
        full_text_or_url: fullTextOrUrl,
        lease_remaining_secs: Math.max(0, Math.floor((expiresAtMs - currentMs) / 1000)),
        lease_expires_at_ms: expiresAtMs,
        approval_nonce: nonce,
      };
      active.set(req.command_id, { claim_id: req.claim_id, payload: req.payload, expiresAtMs, card });
      return { ok: true, staged: true, card: structuredClone(card) };
    }

    if (req.action === 'resolve') {
      assert.equal(Object.hasOwn(req, 'app_version'), false, 'resolve must not send external app_version');
      if (cancelled.has(req.command_id)) {
        nonces.delete(req.command_id);
        active.delete(req.command_id);
        return { ok: true, code: 'cancelled_by_sender', result: null };
      }
      const pendingNonce = nonces.get(req.command_id);
      if (!pendingNonce || pendingNonce.claim_id !== req.claim_id || pendingNonce.nonce !== req.approval_nonce) {
        return { ok: false, error: '수신된 작업 상태가 바뀌었습니다. 작업을 다시 확인하세요.' };
      }
      const entry = active.get(req.command_id);
      if (!entry || entry.claim_id !== req.claim_id) {
        return { ok: false, error: '수신된 작업 상태가 바뀌었습니다. 작업을 다시 확인하세요.' };
      }
      if (req.allow && entry.payload.kind === 'open_url' && entry.payload.profile_id &&
          activeProfileId && entry.payload.profile_id !== activeProfileId) {
        return { ok: false, error: '다른 프로필 대상 작업입니다. 대상 프로필에서 확인하거나 거절하세요.' };
      }
      nonces.delete(req.command_id);
      active.delete(req.command_id);
      if (!req.allow || currentMs >= entry.expiresAtMs) {
        const rejected = { outcome: 'rejected', reason: 'user' };
        completed.set(req.claim_id, rejected);
        return {
          ok: true,
          code: 'resolved',
          result: rejected,
          reviewed_link: null,
          target_profile_id: entry.card.target_profile_id,
          active_profile_id: activeProfileId,
        };
      }
      runs += 1;
      const p = entry.payload;
      let result;
      let reviewedLink = null;
      if (p.kind === 'device_info') {
        result = {
          outcome: 'completed',
          kind: 'device_info',
          version,
          capabilities: ['device_info', 'count_text', 'share_link', 'open_url'],
        };
      } else if (p.kind === 'count_text') {
        result = { outcome: 'completed', kind: 'count_text', count: Array.from(p.text).length };
      } else if (p.kind === 'share_link') {
        result = { outcome: 'completed', kind: 'share_link' };
        reviewedLink = p.url;
      } else if (p.kind === 'open_url') {
        result = { outcome: 'completed', kind: 'open_url' };
        reviewedLink = p.url;
      } else {
        result = { outcome: 'rejected', reason: 'unsupported' };
      }
      completed.set(req.claim_id, result);
      return {
        ok: true,
        code: 'resolved',
        result,
        reviewed_link: reviewedLink,
        target_profile_id: entry.card.target_profile_id,
        active_profile_id: activeProfileId,
      };
    }

    return { ok: false, error: 'unknown action' };
  }

  return { handle, actions, runs: () => runs };
}

function rig({ activeProfileId = 'default' } = {}) {
  const s = new Map(), locks = new Map(), calls = [];
  let n = 0, now = 1_000_000, fail, job;
  const exec = createMockExecutor({ now: () => now, activeProfileId, version: '2.0' });
  const conf = connection('https://tasks.test', 'acct', 'phone.' + secret, 'receiver');
  const env = {
    id: () => 'id-' + ++n,
    now: () => now,
    store: { getItem: key => s.get(key), setItem: (key, value) => s.set(key, value) },
    lock: (key, f) => {
      const next = (locks.get(key) || Promise.resolve()).catch(() => {}).then(f);
      locks.set(key, next);
      return next;
    },
    command: async args => {
      if (args.type === 'naru_remote_executor') {
        return exec.handle(args);
      }
      const { operation, body, command_id } = args;
      calls.push({ operation, body, command_id });
      if (operation === 'device_list') return { ok: true, status: 200, body: { devices: [{ id: 'phone', revoked: false }] } };
      if (operation === 'command_enqueue') {
        if (!job) job = { id: command_id, target: body.target, payload: body.payload, status: 'queued' };
        assert.equal(job.id, command_id);
      } else if (operation === 'command_claim') {
        if (!job) return { ok: true, status: 204 };
        if (job.status === 'queued') { job.lease = { claim_id: body.claim_id, expires_at: now / 1000 + 120 }; job.status = 'claimed'; }
        if (job.lease?.claim_id !== body.claim_id) return { ok: true, status: 204 };
      } else if (operation === 'command_complete') {
        if (job.status !== 'claimed' || job.lease.claim_id !== body.claim_id) return { ok: true, status: 409 };
        job.status = 'completed'; job.result = body.result;
      } else if (operation === 'command_cancel') {
        job.status = 'cancelled';
      }
      if (fail === operation) { fail = null; return { ok: false, error: 'lost acknowledgement' }; }
      return { ok: true, status: 200, body: structuredClone(job) };
    },
  };
  return {
    env,
    exec,
    freshReceiver: () => client(conf, env),
    sender: client(connection('https://tasks.test', 'acct', secret, 'sender'), env),
    seed(payload = { kind: 'device_info' }, extra = {}) {
      job = { id: 'task', target: 'phone', payload, status: 'queued', ...extra };
    },
    advance(ms) { now += ms; },
    expire() { now += 120_000; job.status = 'expired'; },
    setStatus(status) { job.status = status; },
    fail: op => { fail = op; },
    calls,
    execActions: exec.actions,
    runs: () => exec.runs(),
    raw: () => [...s.values()].join(''),
  };
}

function fakeDocument() {
  const elements = new Map();
  function makeEl(id) {
    const listeners = new Map();
    const classes = new Set();
    const el = {
      id,
      value: '',
      textContent: '',
      hidden: false,
      disabled: false,
      dir: '',
      options: [],
      classList: {
        add: c => classes.add(c),
        remove: c => classes.delete(c),
        toggle: (c, force) => (force === undefined ? (classes.has(c) ? classes.delete(c) : classes.add(c)) : (force ? classes.add(c) : classes.delete(c))),
        contains: c => classes.has(c),
      },
      replaceChildren(...items) { el.options = [...items]; },
      add(opt) { el.options.push(opt); },
      addEventListener(type, fn) {
        if (!listeners.has(type)) listeners.set(type, []);
        listeners.get(type).push(fn);
      },
      async dispatch(type, event = {}) {
        const list = listeners.get(type) || [];
        const ev = { preventDefault() {}, ...event };
        for (const fn of list) await fn(ev);
      },
    };
    return el;
  }
  const ids = [
    'connect-form', 'connection-inputs', 'endpoint', 'account', 'role', 'token', 'token-label',
    'connect', 'disconnect', 'connected', 'sender', 'send-controls', 'target', 'devices', 'kind',
    'text-label', 'input-text', 'url-label', 'input-url', 'send', 'retry', 'pending-link',
    'sent-id', 'read', 'cancel', 'sent', 'sent-url', 'receiver', 'receive-controls', 'receive',
    'received', 'decision', 'task-kind', 'task-sender', 'task-profile', 'task-text', 'expiry',
    'allow', 'reject', 'received-link', 'received-url', 'open-link', 'link-opened', 'error',
  ];
  for (const id of ids) elements.set(id, makeEl(id));
  return {
    getElementById: id => elements.get(id) || null,
    elements,
  };
}

test('connections and task payloads accept only supported origins and fixed operations', () => {
  for (const endpoint of ['http://host.test', 'https://user@host.test', 'https://host.test/private', 'file:///']) {
    assert.throws(() => connection(endpoint, 'account', secret, 'sender'));
  }
  assert.equal(connection('http://127.0.0.1:48730', 'a', 'phone.' + secret, 'receiver').device, 'phone');
  for (const payload of [
    { kind: 'other' },
    { kind: 'count_text', text: 1 },
    { kind: 'device_info', extra: 1 },
    { kind: 'count_text', text: 'x'.repeat(4097) },
    { kind: 'count_text', text: 'bad\u202etext' },
    { kind: 'open_url', url: 'https://example.test', profile_id: '../bad' },
    { kind: 'open_url', url: 'javascript:alert(1)' },
    { kind: 'open_url', url: 'https://example.test', extra: true },
    null,
  ]) assert.equal(supported(payload), false);
  assert.equal(supported({ kind: 'open_url', url: 'https://example.test/work' }), true);
  assert.equal(supported({ kind: 'open_url', url: 'https://example.test/work', profile_id: 'work_profile' }), true);
});

test('sender persists the exact command across a lost acknowledgement and requires a current target', async () => {
  const r = rig();
  await assert.rejects(r.sender.send('other', { kind: 'device_info' }), /기기/);
  r.fail('command_enqueue');
  await assert.rejects(r.sender.send('phone', { kind: 'count_text', text: '서로🌙' }), /lost/);
  assert.equal(r.sender.pendingSend(), true);
  await assert.rejects(r.sender.send('phone', { kind: 'device_info' }), /이전/);
  const sent = await r.sender.retry();
  assert.equal(r.sender.lastSent().id, sent.id);
  assert.ok(!r.raw().includes(secret) && !r.raw().includes('서로'));
  const writes = r.calls.filter(c => c.operation === 'command_enqueue');
  assert.equal(writes.length, 2);
  assert.deepEqual(writes[0], writes[1]);
});

test('receive stages through naru_remote_executor without auto-execution and decide resolves once across pages', async () => {
  const r = rig(); r.seed(); r.fail('command_claim');
  await assert.rejects(r.freshReceiver().receive(), /lost/);
  const a = r.freshReceiver(), b = r.freshReceiver();
  const [aJob, bJob] = await Promise.all([a.receive(), b.receive()]);
  assert.equal(aJob.lease.claim_id, bJob.lease.claim_id);
  assert.ok(stagedCardOf(aJob)?.approval_nonce);
  assert.equal(stagedCardOf(aJob).approval_nonce, stagedCardOf(bJob).approval_nonce);
  assert.equal(r.execActions.filter(x => x.action === 'stage').length, 2);
  assert.equal(r.execActions.filter(x => x.action === 'resolve').length, 0);
  const claims = r.calls.filter(c => c.operation === 'command_claim');
  assert.equal(claims[0].body.claim_id, claims[1].body.claim_id);
  assert.equal(r.runs(), 0);
  r.fail('command_complete');
  await assert.rejects(a.decide(aJob, true), /lost/);
  const done = await b.receive();
  assert.equal(done.status, 'completed');
  assert.equal(done.result.version, '2.0');
  assert.deepEqual(done.result.capabilities, ['device_info', 'count_text', 'share_link', 'open_url']);
  assert.equal(r.runs(), 1);
  assert.equal(r.execActions.filter(x => x.action === 'resolve').length, 1);
  await assert.rejects(b.decide(bJob, true), /상태/);
  assert.ok(!r.raw().includes(secret));
});

test('a second tab cannot approve after the first tab rejects', async () => {
  const r = rig(); r.seed();
  const a = r.freshReceiver(), b = r.freshReceiver();
  const job = await a.receive();
  const [deny, allow] = await Promise.allSettled([a.decide(job, false), b.decide(job, true)]);
  assert.equal(deny.value.result.outcome, 'rejected');
  assert.equal(allow.status, 'rejected');
  assert.equal(r.runs(), 0);
});

test('cancel, lease expiry and unsupported input are checked before computing anything', async () => {
  for (const status of ['cancelled', 'expired']) {
    const r = rig(); r.seed();
    const receiver = r.freshReceiver(), job = await receiver.receive();
    if (status === 'cancelled') await r.sender.cancel(job.id); else r.expire();
    assert.equal((await receiver.decide(job, true)).status, status);
    assert.equal(r.runs(), 0);
    assert.equal(r.calls.filter(c => c.operation === 'command_complete').length, 0);
    if (status === 'cancelled') {
      assert.ok(r.execActions.some(x => x.action === 'cancel' && x.command_id === job.id));
    }
  }
  // Server-side cancel detected without local sender.cancel notifies local executor('cancel')
  const rSrvCancel = rig(); rSrvCancel.seed();
  const recvSrv = rSrvCancel.freshReceiver(), stagedJob = await recvSrv.receive();
  rSrvCancel.setStatus('cancelled');
  const afterCancel = await recvSrv.decide(stagedJob, true);
  assert.equal(afterCancel.status, 'cancelled');
  assert.equal(rSrvCancel.runs(), 0);
  assert.ok(rSrvCancel.execActions.some(x => x.action === 'cancel' && x.command_id === stagedJob.id));

  // Unsupported payload is rejected at stage time via executor without executing anything
  const rUnsup = rig(); rUnsup.seed({ kind: 'unknown', body: 'unused' });
  const recvUnsup = rUnsup.freshReceiver();
  const rejected = await recvUnsup.receive();
  assert.equal(rejected.status, 'completed');
  assert.deepEqual(rejected.result, { outcome: 'rejected', reason: 'unsupported' });
  assert.equal(rUnsup.runs(), 0);
});

test('a 409/410 rejection on command_complete syncs local executor cancellation', async () => {
  for (const code of [409, 410]) {
    const r = rig(); r.seed({ kind: 'count_text', text: 'abc' });
    const orig = r.env.command;
    r.env.command = async args => {
      if (args.type === 'naru_device_request' && args.operation === 'command_complete') {
        if (code === 409) r.setStatus('cancelled');
        return { ok: true, status: code, body: null };
      }
      return orig(args);
    };
    const receiver = r.freshReceiver();
    const job = await receiver.receive();
    const done = await receiver.decide(job, true);
    assert.equal(done.status, code === 409 ? 'cancelled' : 'expired');
    assert.ok(r.execActions.some(x => x.action === 'cancel' && x.command_id === job.id));
  }
});

test('a shared link accepts a complete ordinary web address and exact payload fields', () => {
  for (const url of ['https://example.test/보낸주소?x=1&y=2#section', 'HTTP://[::1]:8080/page',
    'https://example.test/@team?email=a@b']) assert.equal(supported({ kind: 'share_link', url }), true);
  for (const url of ['javascript:alert(1)', 'file:///tmp/file', '//example.test', 'https:///example.test',
    'https://user:pass@example.test', 'https://@example.test', 'https://exam\nple.test',
    'https://example.test/한\u0085글', 'https://example.test/한\u202e글', 'https://example.test\\path',
    'https://example.test/a b', 'https://', 'https://example.test/' + '🙂'.repeat(2048)]) {
    assert.equal(supported({ kind: 'share_link', url }), false, JSON.stringify(url));
  }
  assert.equal(supported({ kind: 'share_link', url: 'https://example.test', args: [] }), false);
});

test('link approval publishes only a receipt and recovers a missing response once', async () => {
  const r = rig();
  const url = 'https://example.test/보낸주소?a=1#part';
  const payload = { kind: 'share_link', url };
  r.fail('command_enqueue');
  await assert.rejects(r.sender.send('phone', payload), /lost/);
  assert.deepEqual(r.sender.pendingLink().payload, payload);
  const sent = await r.sender.retry();
  assert.equal(r.sender.pendingLink(), null);

  const receiver = r.freshReceiver();
  const reviewed = await receiver.receive();
  assert.deepEqual(reviewed.payload, payload);
  assert.equal(receivedLinkOf(reviewed), null);
  r.fail('command_complete');
  await assert.rejects(receiver.decide(reviewed, true), /lost/);
  const done = await r.freshReceiver().receive();
  const receipt = { outcome: 'completed', kind: 'share_link' };
  assert.deepEqual(done.result, receipt);
  assert.equal(receivedLinkOf(done), url);
  assert.equal(receivedLinkOf(await r.sender.inspect(sent.id)), null);
  assert.deepEqual(r.calls.filter(c => c.operation === 'command_complete'), [
    { operation: 'command_complete', command_id: sent.id, body: { claim_id: reviewed.lease.claim_id, result: receipt } },
  ]);
  assert.ok(!r.raw().includes(url));
  assert.equal(r.runs(), 1);
});

test('open_url enforces target_profile_id match and blocks mismatched profile fail-closed', async () => {
  const url = 'https://docs.example.test/work';
  // Mismatched profile: active is default, target is work_profile
  const rMismatch = rig({ activeProfileId: 'default' });
  rMismatch.seed({ kind: 'open_url', url, profile_id: 'work_profile' });
  const recvMismatch = rMismatch.freshReceiver();
  const staged = await recvMismatch.receive();
  assert.equal(stagedCardOf(staged).profile_mismatch, true);
  await assert.rejects(recvMismatch.decide(staged, true), /다른 프로필/);
  assert.equal(rMismatch.runs(), 0);
  const rejected = await recvMismatch.decide(staged, false);
  assert.equal(rejected.result.outcome, 'rejected');
  assert.equal(receivedLinkOf(rejected), null);

  // Matching profile: active is work_profile, target is work_profile
  const rMatch = rig({ activeProfileId: 'work_profile' });
  rMatch.seed({ kind: 'open_url', url, profile_id: 'work_profile' });
  const recvMatch = rMatch.freshReceiver();
  const stagedOk = await recvMatch.receive();
  assert.equal(stagedCardOf(stagedOk).profile_mismatch, false);
  const done = await recvMatch.decide(stagedOk, true);
  assert.deepEqual(done.result, { outcome: 'completed', kind: 'open_url' });
  assert.equal(receivedLinkOf(done), url);
});

test('rejection, cancellation and a substituted receipt never make a link available to open', async () => {
  for (const action of ['reject', 'cancel', 'substitute', 'extra-field']) {
    const r = rig();
    const payload = { kind: 'share_link', url: 'https://example.test/full' };
    const sent = await r.sender.send('phone', payload);
    const receiver = r.freshReceiver();
    const reviewed = await receiver.receive();
    if (action === 'cancel') await r.sender.cancel(sent.id);
    if (action === 'substitute' || action === 'extra-field') {
      const original = r.env.command;
      r.env.command = async args => {
        const reply = await original(args);
        if (args.operation === 'command_complete') {
          if (action === 'substitute') reply.body.payload.url = 'https://different.test';
          else reply.body.result.opened = true;
        }
        return reply;
      };
    }
    const done = await receiver.decide(reviewed, action !== 'reject');
    assert.equal(receivedLinkOf(done), null, action);
  }
});

test('a pruned or definitively rejected command does not block later work on that device', async () => {
  const r = rig();
  const original = r.env.command;
  let rejectSend = true, pruned = false;
  r.env.command = args => {
    if (rejectSend && args.operation === 'command_enqueue') return Promise.resolve({ ok: true, status: 409 });
    if (pruned && args.operation === 'command_get') return Promise.resolve({ ok: true, status: 404 });
    return original(args);
  };
  await assert.rejects(r.sender.send('phone', { kind: 'device_info' }), /409/);
  assert.equal(r.sender.pendingSend(), false);
  rejectSend = false;
  await r.sender.send('phone', { kind: 'device_info' });
  const receiver = r.freshReceiver();
  await receiver.receive();
  pruned = true;
  assert.equal(await receiver.receive(), null);
  r.seed({ kind: 'count_text', text: 'next' });
  pruned = false;
  const job = await receiver.receive();
  assert.equal(job.payload.text, 'next');
});

test('UI enforces trusted user gestures, lease expiry disablement, and profile-mismatch blocking', async () => {
  const r = rig({ activeProfileId: 'default' });
  const url = 'https://example.test/trusted-open';
  r.seed({ kind: 'share_link', url }, { sender_device_label: '회사 노트북' });

  const doc = fakeDocument();
  const openedTabs = [];
  let userActive = true;
  let intervalFn = null;
  const ui = mount(doc, {
    localStorage: r.env.store,
    crypto: { randomUUID: r.env.id },
    now: r.env.now,
    navigator: {
      locks: { request: r.env.lock },
      get userActivation() { return { isActive: userActive }; },
    },
    naruApi: { command: r.env.command },
    chrome: { tabs: { create: async opts => { openedTabs.push(opts); } } },
    setInterval: fn => { intervalFn = fn; return 1; },
    clearInterval: () => {},
    Option: function Option(text, value) { this.text = text; this.value = value; },
  });

  doc.getElementById('endpoint').value = 'https://tasks.test';
  doc.getElementById('account').value = 'acct';
  doc.getElementById('token').value = 'phone.' + secret;
  doc.getElementById('role').value = 'receiver';

  await doc.getElementById('connect-form').dispatch('submit', { isTrusted: true });

  // Staged card metadata rendered safely without executing
  assert.equal(doc.getElementById('decision').hidden, false);
  assert.equal(doc.getElementById('task-sender').textContent, '보낸 기기: 회사 노트북');
  assert.equal(doc.getElementById('task-text').textContent, url);
  assert.equal(doc.getElementById('task-text').dir, 'ltr');
  assert.match(doc.getElementById('expiry').textContent, /120초/);
  assert.equal(r.runs(), 0);

  // Synthetic untrusted clicks (`isTrusted: false`) MUST NOT trigger #allow or #reject
  await doc.getElementById('allow').dispatch('click', { isTrusted: false });
  await doc.getElementById('reject').dispatch('click', { isTrusted: false });
  assert.equal(r.runs(), 0);
  assert.equal(r.execActions.filter(x => x.action === 'resolve').length, 0);

  // Inactive userActivation MUST NOT trigger #allow
  userActive = false;
  await doc.getElementById('allow').dispatch('click', { isTrusted: true });
  assert.equal(r.runs(), 0);

  // Trusted click with active userActivation approves and exposes #open-link
  userActive = true;
  await doc.getElementById('allow').dispatch('click', { isTrusted: true });
  assert.equal(r.runs(), 1);
  assert.equal(doc.getElementById('received-link').hidden, false);
  assert.equal(doc.getElementById('received-url').textContent, url);
  assert.equal(openedTabs.length, 0);

  // Synthetic untrusted click on #open-link MUST NOT open a tab
  await doc.getElementById('open-link').dispatch('click', { isTrusted: false });
  assert.equal(openedTabs.length, 0);

  // Trusted click on #open-link opens tab
  await doc.getElementById('open-link').dispatch('click', { isTrusted: true });
  assert.deepEqual(openedTabs, [{ url, active: true }]);

  // Lease expiry disables #allow/#reject and blocks clicks
  r.seed({ kind: 'count_text', text: 'expire-me' });
  await doc.getElementById('receive').dispatch('click', { isTrusted: true });
  assert.equal(doc.getElementById('allow').disabled, false);
  r.advance(120_000);
  if (intervalFn) intervalFn();
  assert.equal(doc.getElementById('allow').disabled, true);
  assert.equal(doc.getElementById('reject').disabled, true);
  await doc.getElementById('allow').dispatch('click', { isTrusted: true });
  assert.equal(r.runs(), 1);

  ui.destroy();
});

test('UI disables approval and displays warning on open_url target_profile_id mismatch', async () => {
  const r = rig({ activeProfileId: 'default' });
  r.seed({ kind: 'open_url', url: 'https://docs.example.test/secret', profile_id: 'work_profile' });

  const doc = fakeDocument();
  const openedTabs = [];
  const ui = mount(doc, {
    localStorage: r.env.store,
    crypto: { randomUUID: r.env.id },
    now: r.env.now,
    navigator: {
      locks: { request: r.env.lock },
      userActivation: { isActive: true },
    },
    naruApi: { command: r.env.command },
    chrome: { tabs: { create: async opts => { openedTabs.push(opts); } } },
    setInterval: () => 1,
    clearInterval: () => {},
    Option: function Option(text, value) { this.text = text; this.value = value; },
  });

  doc.getElementById('endpoint').value = 'https://tasks.test';
  doc.getElementById('account').value = 'acct';
  doc.getElementById('token').value = 'phone.' + secret;
  doc.getElementById('role').value = 'receiver';

  await doc.getElementById('connect-form').dispatch('submit', { isTrusted: true });
  assert.equal(doc.getElementById('task-profile').hidden, false);
  assert.match(doc.getElementById('task-profile').textContent, /work_profile/);
  assert.equal(doc.getElementById('task-profile').classList.contains('profile-warning'), true);
  assert.equal(doc.getElementById('allow').disabled, true);
  assert.equal(doc.getElementById('reject').disabled, false);

  await doc.getElementById('allow').dispatch('click', { isTrusted: true });
  assert.match(doc.getElementById('error').textContent, /다른 프로필/);
  assert.equal(r.runs(), 0);
  assert.equal(openedTabs.length, 0);

  ui.destroy();
});

test('UI fails closed on open_url when active_profile_id is unavailable', async () => {
  const r = rig({ activeProfileId: null });
  r.seed({ kind: 'open_url', url: 'https://docs.example.test/unknown-active', profile_id: 'work_profile' });

  const doc = fakeDocument();
  const openedTabs = [];
  const ui = mount(doc, {
    localStorage: r.env.store,
    crypto: { randomUUID: r.env.id },
    now: r.env.now,
    navigator: {
      locks: { request: r.env.lock },
      userActivation: { isActive: true },
    },
    naruApi: { command: r.env.command },
    chrome: { tabs: { create: async opts => { openedTabs.push(opts); } } },
    setInterval: () => 1,
    clearInterval: () => {},
    Option: function Option(text, value) { this.text = text; this.value = value; },
  });

  doc.getElementById('endpoint').value = 'https://tasks.test';
  doc.getElementById('account').value = 'acct';
  doc.getElementById('token').value = 'phone.' + secret;
  doc.getElementById('role').value = 'receiver';

  await doc.getElementById('connect-form').dispatch('submit', { isTrusted: true });
  assert.equal(doc.getElementById('allow').disabled, true);
  await doc.getElementById('allow').dispatch('click', { isTrusted: true });
  assert.match(doc.getElementById('error').textContent, /다른 프로필/);
  assert.equal(r.runs(), 0);
  assert.equal(openedTabs.length, 0);

  ui.destroy();
});
