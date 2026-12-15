'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const PANEL_PATH = path.join(
  __dirname,
  '..',
  '..',
  'cef-host',
  'extension',
  'channels_panel.js'
);
const panelMod = require(PANEL_PATH);

class FakeElement {
  constructor(tag) {
    this.tagName = String(tag).toUpperCase();
    this.className = '';
    this._textContent = '';
    this.attributes = new Map();
    this.children = [];
    this.listeners = new Map();
  }

  get textContent() {
    if (this.children.length === 0) {
      return this._textContent;
    }
    return this.children.map((c) => c.textContent).join('');
  }

  set textContent(value) {
    this._textContent = String(value);
    this.children = [];
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }

  getAttribute(name) {
    return this.attributes.has(name) ? this.attributes.get(name) : null;
  }

  append(...nodes) {
    for (const node of nodes) {
      this.children.push(node);
    }
  }

  replaceChildren(...nodes) {
    this._textContent = '';
    this.children = [];
    this.append(...nodes);
  }

  addEventListener(type, fn) {
    if (!this.listeners.has(type)) {
      this.listeners.set(type, []);
    }
    this.listeners.get(type).push(fn);
  }

  async click(event) {
    const handlers = this.listeners.get('click') || [];
    for (const fn of handlers) {
      await fn(event);
    }
  }

  async dispatch(type, event) {
    const handlers = this.listeners.get(type) || [];
    for (const fn of handlers) {
      await fn(event);
    }
  }

  findAll(predicate, out = []) {
    if (predicate(this)) {
      out.push(this);
    }
    for (const child of this.children) {
      child.findAll(predicate, out);
    }
    return out;
  }
}

function createFakeDocument() {
  return {
    createElement(tag) {
      return new FakeElement(tag);
    },
  };
}

test('channels_panel.js satisfies strict static security hygiene (zero DOM sinks, zero HTMLCollection array calls, zero raw API path literals)', () => {
  const source = fs.readFileSync(PANEL_PATH, 'utf8');
  const forbiddenSinkRe =
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;
  const forbiddenChildrenRe = /\.children\.(map|forEach|filter|find|some)\s*\(/;
  const forbiddenRouteRe = /\/v1\//;

  assert.equal(forbiddenSinkRe.test(source), false, 'must have zero forbidden DOM/eval sinks');
  assert.equal(
    forbiddenChildrenRe.test(source),
    false,
    'must not call Array methods directly on .children'
  );
  assert.equal(forbiddenRouteRe.test(source), false, 'must not contain raw /v1/ literals');
  assert.equal(
    globalThis.NaruChannelsPanel,
    panelMod,
    'must export both CommonJS and globalThis.NaruChannelsPanel'
  );
});

test('validatePublicHttpsUrl accepts public HTTPS URLs and blocks private/loopback/SSRF targets', () => {
  const valid = [
    'https://hooks.slack.com/services/T000/B000/XXXX',
    'https://discord.com/api/webhooks/12345/token',
    'https://1.1.1.1/webhook',
    'https://[2606:4700:4700::1111]/webhook',
  ];
  for (const url of valid) {
    const res = panelMod.validatePublicHttpsUrl(url);
    assert.equal(res.ok, true, `expected valid public HTTPS URL: ${url}`);
  }

  const blocked = [
    'http://hooks.slack.com/services/T000/B000/XXXX',
    'javascript:alert(1)',
    'https://user:pass@hooks.slack.com/hook',
    'https://localhost/hook',
    'https://localhost./hook',
    'https://sub.localhost/hook',
    'https://printer.local/hook',
    'https://metadata.google.internal/latest',
    'https://router.home.arpa/',
    'https://intranet/',
    'https://0.0.0.0/',
    'https://10.0.0.1/',
    'https://100.64.0.1/',
    'https://127.0.0.1/hook',
    'https://169.254.169.254/latest/meta-data/',
    'https://172.16.0.1/',
    'https://192.168.1.1/',
    'https://224.0.0.1/',
    'https://240.0.0.1/',
    'https://[::]/',
    'https://[::1]/',
    'https://[::ffff:127.0.0.1]/',
    'https://[fc00::1]/',
    'https://[fe80::1]/',
    'https://[64:ff9b::1.1.1.1]/',
    'https://[64:ff9b:1::1]/',
    'https://[2001:db8::1]/',
    'https://[2001::1]/',
    'https://[2002:c000:0204::1]/',
    'https://hooks.slack.com/\u202Eevil',
  ];
  for (const url of blocked) {
    const res = panelMod.validatePublicHttpsUrl(url);
    assert.equal(res.ok, false, `expected SSRF rejection for: ${url}`);
  }
});

test('trusted user activation gate blocks untrusted or inactive clicks on approve, cancel, toggle, and delete', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: false } } };
  const calls = [];

  const initialData = {
    ok: true,
    webhooks: [{ hook_id: 'hook_1', label: 'CI', routine_id: 'r_1', enabled: true }],
    channels: [
      {
        id: 'ch_1',
        kind: 'slack',
        label: 'Ops',
        outbound_url: 'https://hooks.slack.com/services/T/B/X',
        sender_allowlist: ['U1'],
        enabled: true,
      },
    ],
    pendingReplies: [
      {
        id: 'rep_1',
        channel_id: 'ch_1',
        recipient_id: 'U1',
        text: 'Deploy finished',
        approved_at_unix: null,
      },
    ],
    seenDeliveryCount: 2,
  };

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') return initialData;
      if (payload.action === 'approve_reply') {
        return {
          ok: true,
          pendingReplies: [{ ...initialData.pendingReplies[0], approved_at_unix: 1700000100 }],
        };
      }
      if (payload.action === 'cancel_reply') {
        return { ok: true, pendingReplies: [] };
      }
      return { ok: true };
    },
  });

  await panel.refresh();
  assert.equal(calls.length, 1);

  const approveBtn = container.findAll((el) => el.getAttribute('data-action') === 'approve-reply')[0];
  const cancelBtn = container.findAll((el) => el.getAttribute('data-action') === 'cancel-reply')[0];
  assert.ok(approveBtn, 'expected approve button');
  assert.ok(cancelBtn, 'expected cancel button');

  // Untrusted event -> blocked
  await approveBtn.click({ isTrusted: false });
  assert.equal(calls.length, 1, 'untrusted click must not invoke API');

  // Trusted event while userActivation.isActive is false -> blocked
  await approveBtn.click({ isTrusted: true });
  assert.equal(calls.length, 1, 'inactive userActivation must not invoke API');

  // Trusted event with active userActivation -> allowed
  win.navigator.userActivation.isActive = true;
  await approveBtn.click({ isTrusted: true });
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1], { action: 'approve_reply', id: 'rep_1' });

  // After approval, approve button disappears while cancel remains
  const remainingApprove = container.findAll((el) => el.getAttribute('data-action') === 'approve-reply');
  assert.equal(remainingApprove.length, 0);

  const nextCancel = container.findAll((el) => el.getAttribute('data-action') === 'cancel-reply')[0];
  await nextCancel.click({ isTrusted: true });
  assert.equal(calls.length, 3);
  assert.deepEqual(calls[2], { action: 'cancel_reply', id: 'rep_1' });
});

test('renders malicious XSS payloads strictly via textContent and blocks SSRF channel submission', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  const statuses = [];

  const xssText = '<script>alert(1)</script><img src=x onerror=alert(2)>';

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    onStatus: (msg, isErr) => statuses.push({ msg, isErr }),
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [{ hook_id: 'hook_xss', label: xssText, routine_id: 'r_1', enabled: true }],
          channels: [
            {
              id: 'ch_xss',
              kind: 'discord',
              label: xssText,
              outbound_url: 'https://discord.com/api/webhooks/1/2',
              sender_allowlist: [xssText],
              enabled: true,
            },
          ],
          pendingReplies: [
            {
              id: 'rep_xss',
              channel_id: 'ch_xss',
              recipient_id: xssText,
              text: xssText,
              approved_at_unix: null,
            },
          ],
          seenDeliveryCount: 0,
        };
      }
      return { ok: true, channels: [] };
    },
  });

  await panel.refresh();

  // Verify zero <script> or <img> elements were ever created in DOM tree
  const dangerousTags = container.findAll((el) => el.tagName === 'SCRIPT' || el.tagName === 'IMG');
  assert.deepEqual(dangerousTags, [], 'must never parse untrusted HTML tags into DOM elements');

  // Verify text is safely stored as plain textContent
  const replyParagraph = container.findAll((el) => el.className === 'naru-reply-text')[0];
  assert.ok(replyParagraph);
  assert.equal(replyParagraph.textContent, xssText);

  // Verify SSRF rejection on submitChannel does NOT call API and displays error status
  const ssrfRes = await panel.submitChannel(
    { isTrusted: true },
    {
      id: 'ch_bad',
      kind: 'slack',
      label: 'Internal',
      outbound_url: 'https://169.254.169.254/latest/meta-data/',
      sender_allowlist: ['U1'],
      enabled: true,
    }
  );
  assert.equal(ssrfRes.ok, false);
  assert.equal(calls.length, 1, 'SSRF URL must be rejected before calling host API');
  assert.equal(statuses[statuses.length - 1].isErr, true);
});

test('handles approved_at_unix 0, blocks 3fff::/20 SSRF, enforces busy lock, and mounts form controls', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  let releasePending;
  const pendingCalls = [];

  assert.equal(panelMod.validatePublicHttpsUrl('https://[3fff::1]/hook').ok, false);
  assert.equal(panelMod.validatePublicHttpsUrl('https://[2001:1::1]/hook').ok, false);
  assert.equal(panelMod.validatePublicHttpsUrl('https://[2606:4700:4700::1111]/hook').ok, true);

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    api: async (payload) => {
      pendingCalls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [],
          pendingReplies: [
            {
              id: 'rep_zero',
              channel_id: 'ch_1',
              recipient_id: 'U1',
              text: 'Unix epoch 0 approved',
              approved_at_unix: 0,
            },
          ],
          seenDeliveryCount: 0,
        };
      }
      await new Promise((resolve) => {
        releasePending = resolve;
      });
      return { ok: true, webhooks: [payload] };
    },
  });

  await panel.refresh();
  const replyMeta = container.findAll((el) => el.className === 'naru-reply-meta')[0];
  assert.ok(replyMeta);
  assert.match(replyMeta.textContent, /승인됨/);
  assert.equal(
    container.findAll((el) => el.getAttribute('data-action') === 'approve-reply').length,
    0,
    'approved_at_unix == 0 must not show approve button'
  );

  // Interactive creation buttons are mounted into the panel
  const createHookBtn = container.findAll((el) => el.getAttribute('data-action') === 'create-webhook')[0];
  const createChannelBtn = container.findAll((el) => el.getAttribute('data-action') === 'create-channel')[0];
  assert.ok(createHookBtn && createChannelBtn);

  // Busy guard prevents overlapping mutations while in-flight
  const first = panel.submitWebhook(
    { isTrusted: true },
    { hook_id: 'h1', label: 'H1', routine_id: 'r1' }
  );
  const overlap = await panel.submitWebhook(
    { isTrusted: true },
    { hook_id: 'h2', label: 'H2', routine_id: 'r2' }
  );
  assert.equal(overlap.blocked, 'busy');
  releasePending();
  await first;
});

test('renders delivery states (in_flight, dispatched, attempt_count, sanitized last_error_redacted) and gates dispatch_reply button', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: false } } };
  const calls = [];
  let releaseDispatch;

  const initialReplies = [
    {
      id: 'rep_pending',
      channel_id: 'ch_1',
      recipient_id: 'U1',
      text: 'Not approved yet',
      approved_at_unix: null,
      dispatched_at_unix: null,
      in_flight_since_unix: null,
      attempt_count: 0,
      last_error_redacted: null,
    },
    {
      id: 'rep_ready',
      channel_id: 'ch_1',
      recipient_id: 'U1',
      text: 'Ready to send',
      approved_at_unix: 1700000100,
      dispatched_at_unix: null,
      in_flight_since_unix: null,
      attempt_count: 1,
      last_error_redacted: '<img src=x onerror=alert(1)>\u202Etimeout',
    },
    {
      id: 'rep_inflight',
      channel_id: 'ch_1',
      recipient_id: 'U1',
      text: 'Currently sending',
      approved_at_unix: 1700000100,
      dispatched_at_unix: null,
      in_flight_since_unix: 1700000200,
      attempt_count: 1,
      last_error_redacted: null,
    },
    {
      id: 'rep_sent',
      channel_id: 'ch_1',
      recipient_id: 'U1',
      text: 'Already dispatched',
      approved_at_unix: 1700000100,
      dispatched_at_unix: 1700000300,
      in_flight_since_unix: null,
      attempt_count: 2,
      last_error_redacted: null,
    },
  ];

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [],
          pendingReplies: initialReplies,
          seenDeliveryCount: 0,
        };
      }
      if (payload.action === 'dispatch_reply') {
        await new Promise((resolve) => {
          releaseDispatch = resolve;
        });
        return {
          ok: true,
          pendingReplies: initialReplies.map((r) =>
            r.id === payload.id
              ? { ...r, dispatched_at_unix: 1700000400, attempt_count: 2, last_error_redacted: null }
              : r
          ),
        };
      }
      return { ok: true };
    },
  });

  await panel.refresh();

  // Only rep_ready has the dispatch button (not pending, not in_flight, not dispatched).
  const dispatchBtns = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply');
  assert.equal(dispatchBtns.length, 1);
  assert.equal(dispatchBtns[0].textContent, '승인된 응답 전송');

  // Verify delivery state labels, attempt_count, and sanitized error text (no DOM XSS, no BiDi).
  const items = container.findAll((el) => el.className === 'naru-reply-item');
  const byId = Object.fromEntries(items.map((el) => [el.getAttribute('data-reply-id'), el]));
  assert.equal(byId.rep_pending.getAttribute('data-delivery-state'), 'pending');
  assert.equal(byId.rep_ready.getAttribute('data-delivery-state'), 'approved');
  assert.equal(byId.rep_inflight.getAttribute('data-delivery-state'), 'in_flight');
  assert.equal(byId.rep_sent.getAttribute('data-delivery-state'), 'dispatched');

  assert.match(byId.rep_inflight.textContent, /전송 중/);
  assert.match(byId.rep_sent.textContent, /전송 완료/);
  assert.match(byId.rep_sent.textContent, /시도: 2회/);

  const errorNodes = container.findAll((el) => el.className === 'naru-reply-error');
  assert.equal(errorNodes.length, 1);
  assert.equal(errorNodes[0].textContent.includes('\u202E'), false);
  assert.match(errorNodes[0].textContent, /timeout/);
  assert.deepEqual(
    container.findAll((el) => el.tagName === 'IMG' || el.tagName === 'SCRIPT'),
    []
  );

  // Untrusted and inactive activation clicks on dispatch button must be blocked.
  await dispatchBtns[0].click({ isTrusted: false });
  await dispatchBtns[0].click({ isTrusted: true });
  assert.equal(calls.length, 1);

  // Trusted + active userActivation opens dispatch review first, then dispatch-review-confirm sends once with busy lock.
  win.navigator.userActivation.isActive = true;
  await dispatchBtns[0].click({ isTrusted: true });
  assert.equal(calls.length, 1, 'dispatch-reply must open review confirmation before sending');
  const confirmBtn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-review-confirm')[0];
  assert.ok(confirmBtn, 'expected dispatch-review-confirm button');
  const firstClick = confirmBtn.click({ isTrusted: true });
  await confirmBtn.click({ isTrusted: true });
  assert.equal(calls.length, 2, 'busy lock must prevent overlapping dispatch_reply calls');
  assert.deepEqual(calls[1], { action: 'dispatch_reply', id: 'rep_ready' });

  releaseDispatch();
  await firstClick;

  // After successful dispatch, dispatch button disappears and state transitions to dispatched.
  assert.equal(
    container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply').length,
    0
  );
  const updatedReady = container.findAll((el) => el.getAttribute('data-reply-id') === 'rep_ready')[0];
  assert.equal(updatedReady.getAttribute('data-delivery-state'), 'dispatched');
  assert.match(updatedReady.textContent, /전송 완료/);
});

test('dispatch_reply failure refreshes retry metadata (attempt_count and last_error_redacted) immediately', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  let failedOnce = false;

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    api: async (payload) => {
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [],
          pendingReplies: [
            {
              id: 'rep_fail',
              channel_id: 'ch_1',
              recipient_id: 'U1',
              text: 'Retryable reply',
              approved_at_unix: 1700000100,
              dispatched_at_unix: null,
              in_flight_since_unix: null,
              attempt_count: failedOnce ? 1 : 0,
              last_error_redacted: failedOnce ? 'HTTP 502 Bad Gateway' : null,
            },
          ],
          seenDeliveryCount: 0,
        };
      }
      if (payload.action === 'dispatch_reply') {
        failedOnce = true;
        return { ok: false, error: 'HTTP 502 Bad Gateway' };
      }
      return { ok: true };
    },
  });

  await panel.refresh();
  const btn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply')[0];
  await btn.click({ isTrusted: true });
  const confirmBtn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-review-confirm')[0];
  await confirmBtn.click({ isTrusted: true });

  const updated = container.findAll((el) => el.getAttribute('data-reply-id') === 'rep_fail')[0];
  assert.match(updated.textContent, /시도: 1회/);
  assert.match(updated.textContent, /HTTP 502 Bad Gateway/);
});

test('leaving settings ignores a late dispatch response without canceling the send', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const scope = new AbortController();
  const calls = [];
  const statuses = [];
  let release;
  const panel = panelMod.createChannelsPanel({
    document: doc,
    container,
    window: { navigator: { userActivation: { isActive: true } } },
    signal: scope.signal,
    onStatus: (message) => statuses.push(message),
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          channels: [{ id: 'channel', label: 'Ops', enabled: true }],
          pendingReplies: [{ id: 'reply', channel_id: 'channel', text: 'Reply', approved_at_unix: 1 }],
        };
      }
      return new Promise((resolve) => { release = resolve; });
    },
  });
  await panel.refresh();
  panel.setReplyChannel('channel');
  const action = (id) => container.findAll((el) => el.getAttribute('data-action') === id)[0];
  await action('dispatch-reply').click({ isTrusted: true });
  const sending = action('dispatch-review-confirm').click({ isTrusted: true });
  const cancel = action('cancel-reply');
  scope.abort();
  await cancel.click({ isTrusted: true });
  release({ ok: false, error: 'lost acknowledgement' });
  await sending;
  assert.deepEqual(calls, [{ action: 'list' }, { action: 'dispatch_reply', id: 'reply' }]);
  assert.deepEqual(statuses, []);
});

test('channels_panel_disables_cancel_when_in_flight_and_gates_worker_controls', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: false } } };
  const calls = [];

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [],
          pendingReplies: [
            {
              id: 'rep_inflight',
              channel_id: 'ch_1',
              recipient_id: 'U1',
              text: 'In flight reply',
              approved_at_unix: 1700000100,
              in_flight_since_unix: 1700000200,
              dispatched_at_unix: null,
              attempt_count: 1,
            },
            {
              id: 'rep_pending',
              channel_id: 'ch_1',
              recipient_id: 'U1',
              text: 'Pending reply',
              approved_at_unix: null,
              in_flight_since_unix: null,
              dispatched_at_unix: null,
              attempt_count: 0,
            },
          ],
          seenDeliveryCount: 1,
        };
      }
      if (payload.action === 'worker_status') {
        return {
          ok: true,
          workerStatus: {
            state: 'backing_off',
            consecutive_errors: 2,
            last_poll_unix: 1700000500,
            last_success_unix: 1700000400,
            total_triggers_dispatched: 4,
            total_inbound_queued: 1,
            last_error_redacted: '<script>alert(1)</script>\u202Etemporary timeout',
          },
        };
      }
      if (payload.action === 'worker_start') {
        return {
          ok: true,
          workerStatus: {
            state: 'running',
            consecutive_errors: 0,
            last_poll_unix: 1700000600,
            last_success_unix: 1700000600,
            total_triggers_dispatched: 5,
            total_inbound_queued: 1,
            last_error_redacted: null,
          },
        };
      }
      if (payload.action === 'worker_poll_now') {
        return {
          ok: true,
          workerStatus: {
            state: 'running',
            consecutive_errors: 0,
            last_poll_unix: 1700000700,
            last_success_unix: 1700000700,
            total_triggers_dispatched: 6,
            total_inbound_queued: 2,
            last_error_redacted: null,
          },
        };
      }
      if (payload.action === 'worker_stop') {
        return {
          ok: true,
          workerStatus: {
            state: 'stopped',
            consecutive_errors: 0,
            last_poll_unix: 1700000700,
            last_success_unix: 1700000700,
            total_triggers_dispatched: 6,
            total_inbound_queued: 2,
            last_error_redacted: null,
          },
        };
      }
      if (payload.action === 'cancel_reply') {
        return { ok: true, pendingReplies: [] };
      }
      return { ok: true };
    },
  });

  await panel.refresh();

  // 1. In-flight reply cancel button MUST be disabled + aria-disabled and ignore clicks!
  const inflightRow = container.findAll((el) => el.getAttribute('data-reply-id') === 'rep_inflight')[0];
  const inflightCancelBtn = inflightRow.findAll((el) => el.getAttribute('data-action') === 'cancel-reply')[0];
  assert.equal(inflightCancelBtn.disabled, true);
  assert.equal(inflightCancelBtn.getAttribute('disabled'), 'disabled');
  assert.equal(inflightCancelBtn.getAttribute('aria-disabled'), 'true');

  win.navigator.userActivation.isActive = true;
  await inflightCancelBtn.click({ isTrusted: true });
  assert.equal(
    calls.some((c) => c.action === 'cancel_reply'),
    false,
    'clicking disabled cancel on in_flight reply must NEVER invoke cancel_reply'
  );

  // Pending (non-in-flight) reply cancel button remains enabled.
  const pendingRow = container.findAll((el) => el.getAttribute('data-reply-id') === 'rep_pending')[0];
  const pendingCancelBtn = pendingRow.findAll((el) => el.getAttribute('data-action') === 'cancel-reply')[0];
  assert.notEqual(pendingCancelBtn.disabled, true);
  assert.equal(pendingCancelBtn.getAttribute('aria-disabled'), null);

  // 2. Worker status banner renders backing_off state + sanitized error (no XSS/BiDi).
  const okStatus = await panel.refreshWorkerStatus();
  assert.equal(okStatus, true);
  const banner = container.findAll((el) => el.className === 'naru-worker-status')[0];
  assert.equal(banner.getAttribute('data-worker-state'), 'backing_off');
  assert.match(banner.textContent, /백오프 대기/);
  assert.match(banner.textContent, /2023-11-14 22:21:40 UTC/);
  assert.match(banner.textContent, /실행된 트리거: 4회/);
  assert.match(banner.textContent, /연속 오류: 2회/);
  const workerErr = container.findAll((el) => el.className === 'naru-worker-error')[0];
  assert.ok(workerErr);
  assert.equal(workerErr.textContent.includes('\u202E'), false);
  assert.match(workerErr.textContent, /temporary timeout/);
  assert.deepEqual(
    container.findAll((el) => el.tagName === 'SCRIPT' || el.tagName === 'IMG'),
    []
  );

  // 3. Worker controls block untrusted or inactive user activation clicks.
  win.navigator.userActivation.isActive = false;
  const startBtn = container.findAll((el) => el.getAttribute('data-action') === 'worker-start')[0];
  const stopBtn = container.findAll((el) => el.getAttribute('data-action') === 'worker-stop')[0];
  const pollBtn = container.findAll((el) => el.getAttribute('data-action') === 'worker-poll-now')[0];
  const callsBefore = calls.length;
  await startBtn.click({ isTrusted: false });
  await startBtn.click({ isTrusted: true });
  await stopBtn.click({ isTrusted: true });
  await pollBtn.click({ isTrusted: true });
  assert.equal(calls.length, callsBefore, 'untrusted/inactive worker clicks must be blocked');

  // 4. Trusted + active clicks invoke worker_start -> worker_poll_now -> worker_stop cleanly.
  win.navigator.userActivation.isActive = true;
  await startBtn.click({ isTrusted: true });
  assert.deepEqual(calls[calls.length - 1], { action: 'worker_start' });
  assert.equal(
    container.findAll((el) => el.className === 'naru-worker-status')[0].getAttribute('data-worker-state'),
    'running'
  );
  assert.match(
    container.findAll((el) => el.className === 'naru-worker-status')[0].textContent,
    /실행 중/
  );

  const pollBtn2 = container.findAll((el) => el.getAttribute('data-action') === 'worker-poll-now')[0];
  await pollBtn2.click({ isTrusted: true });
  assert.deepEqual(calls[calls.length - 1], { action: 'worker_poll_now' });
  assert.match(
    container.findAll((el) => el.className === 'naru-worker-status')[0].textContent,
    /실행된 트리거: 6회/
  );

  const stopBtn2 = container.findAll((el) => el.getAttribute('data-action') === 'worker-stop')[0];
  await stopBtn2.click({ isTrusted: true });
  assert.deepEqual(calls[calls.length - 1], { action: 'worker_stop' });
  assert.equal(
    container.findAll((el) => el.className === 'naru-worker-status')[0].getAttribute('data-worker-state'),
    'stopped'
  );
  assert.match(
    container.findAll((el) => el.className === 'naru-worker-status')[0].textContent,
    /중지됨/
  );
});

test('validatePluginExePath blocks UNC/relative/ADS/non-exe and plugin_health button is trusted-gated', async () => {
  assert.equal(panelMod.validatePluginExePath('').ok, true);
  assert.equal(panelMod.validatePluginExePath('').path, null);
  assert.equal(
    panelMod.validatePluginExePath('C:\\Tools\\slack-plugin.exe').path,
    'C:\\Tools\\slack-plugin.exe'
  );
  for (const badPath of [
    '\\\\server\\share\\plugin.exe',
    '\\\\?\\C:\\Tools\\plugin.exe',
    'relative\\plugin.exe',
    '/usr/local/bin/plugin.exe',
    'C:\\Tools\\..\\plugin.exe',
    'C:\\Tools\\plugin.exe:stream',
    'C:\\Tools\\.exe',
    'C:\\Tools\\plugin.bat',
    'C:\\Tools\\bad\u202E.exe',
    'C:\\Tools\\bad\u{E0001}.exe',
  ]) {
    assert.equal(
      panelMod.validatePluginExePath(badPath).ok,
      false,
      `expected plugin path rejection: ${badPath}`
    );
  }
  assert.equal(panelMod.sanitizeDisplayText('ok\u{E0001}text'), 'oktext');
  assert.equal(
    panelMod.maskOutboundUrl('https://hooks.slack.com/services/T000/B000/SECRETTOKEN'),
    'https://hooks.slack.com/•••'
  );

  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: false } } };
  const calls = [];
  const statuses = [];

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    onStatus: (msg, isError) => statuses.push({ msg, isError }),
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [
            {
              id: 'ch_plug',
              kind: 'slack',
              label: 'Plugged Slack',
              outbound_url: 'https://hooks.slack.com/services/T/B/X',
              sender_allowlist: ['U1'],
              enabled: true,
              plugin_exe_path: 'C:\\Tools\\slack-plugin.exe',
            },
            {
              id: 'ch_plain',
              kind: 'discord',
              label: 'Plain Discord',
              outbound_url: 'https://discord.com/api/webhooks/1/2SECRET',
              sender_allowlist: [],
              enabled: true,
            },
            {
              id: 'ch_disabled_plug',
              kind: 'slack',
              label: 'Disabled Plug',
              outbound_url: 'https://hooks.slack.com/services/T/B/SECRET',
              sender_allowlist: ['U1'],
              enabled: false,
              plugin_exe_path: 'C:\\Tools\\disabled.exe',
            },
          ],
          pendingReplies: [],
          seenDeliveryCount: 0,
        };
      }
      if (payload.action === 'plugin_health') {
        return { ok: true, channelId: payload.id, ready: true, pluginVersion: '1.5.0-dev' };
      }
      if (payload.action === 'upsert_channel') {
        return { ok: true, channels: [] };
      }
      return { ok: true };
    },
  });

  await panel.refresh();
  // Verify token path is masked and empty allowlist displays fail-closed warning (M-3, M-4).
  const plainRow = container.findAll((el) => el.getAttribute('data-channel-id') === 'ch_plain')[0];
  assert.equal(plainRow.textContent.includes('2SECRET'), false);
  assert.match(plainRow.textContent, /https:\/\/discord\.com\/•••/);
  assert.match(plainRow.textContent, /미설정 \(수신 차단\)/);

  const healthBtns = container.findAll((el) => el.getAttribute('data-action') === 'plugin-health');
  assert.equal(healthBtns.length, 2, 'channels with plugin_exe_path expose health button');
  assert.equal(healthBtns[1].disabled, true, 'disabled channel health button must be disabled');

  // Untrusted, inactive, or disabled clicks blocked.
  await healthBtns[0].click({ isTrusted: false });
  await healthBtns[0].click({ isTrusted: true });
  await healthBtns[1].click({ isTrusted: true });
  assert.equal(calls.length, 1);

  // Trusted + active invokes plugin_health and updates status cleanly.
  win.navigator.userActivation.isActive = true;
  await healthBtns[0].click({ isTrusted: true });
  assert.deepEqual(calls[1], { action: 'plugin_health', id: 'ch_plug' });
  assert.match(statuses[statuses.length - 1].msg, /정상 준비됨 \(1\.5\.0-dev\)/);
  assert.equal(statuses[statuses.length - 1].isError, false);

  // Invalid plugin_exe_path in submitChannel fails client-side before IPC call.
  const badRes = await panel.submitChannel(
    { isTrusted: true },
    {
      id: 'ch_bad_plug',
      kind: 'slack',
      label: 'Bad',
      sender_allowlist: ['U1'],
      plugin_exe_path: '\\\\127.0.0.1\\c$\\bad.exe',
    }
  );
  assert.equal(badRes.ok, false);
  assert.equal(calls.length, 2);

  // Valid plugin_exe_path, project_id & session_id forward normalized metadata to host IPC.
  assert.equal(panelMod.validateOptionalRoutingId('bad/proj').ok, false);
  const badSessionRes = await panel.submitChannel(
    { isTrusted: true },
    {
      id: 'ch_bad_sess',
      kind: 'slack',
      label: 'BadSess',
      sender_allowlist: ['U1'],
      session_id: 'bad..sess',
    }
  );
  assert.equal(badSessionRes.ok, false);
  assert.equal(calls.length, 2);

  const okRes = await panel.submitChannel(
    { isTrusted: true },
    {
      id: 'ch_good_plug',
      kind: 'slack',
      label: 'Good',
      sender_allowlist: ['U1'],
      plugin_exe_path: ' C:\\Tools\\good.exe ',
      plugin_sha256: 'A'.repeat(64),
      confirm_repin: true,
      vault_secret_name: ' slack-ops-secret ',
      project_id: ' proj_ops ',
      session_id: ' sess_main ',
    }
  );
  assert.equal(okRes.ok, true);
  assert.equal(calls[2].action, 'upsert_channel');
  assert.equal(calls[2].plugin_exe_path, 'C:\\Tools\\good.exe');
  assert.equal(calls[2].plugin_sha256, 'a'.repeat(64));
  assert.equal(calls[2].vault_secret_name, 'slack-ops-secret');
  assert.equal(calls[2].project_id, 'proj_ops');
  assert.equal(calls[2].session_id, 'sess_main');
});

test('Phase 7: enforces confirm_repin for plugin_sha256, validates vault_secret_name, and 2-step arms/disarms abandon_stale_reply', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  /** @type {Array<{ fn: () => void, ms: number }>} */
  const scheduled = [];
  const win = {
    navigator: { userActivation: { isActive: true } },
    setTimeout(fn, ms) {
      scheduled.push({ fn, ms });
      return scheduled.length;
    },
    clearTimeout() {},
  };
  const calls = [];
  const statuses = [];

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    onStatus: (msg, isError) => statuses.push({ msg, isError }),
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [
            {
              id: 'ch_v',
              kind: 'slack',
              label: 'Vault',
              sender_allowlist: ['U1'],
              enabled: true,
              vault_secret_name: 'slack-token',
            },
          ],
          pendingReplies: [
            {
              id: 'rep_stale',
              channel_id: 'ch_v',
              recipient_id: 'U1',
              text: 'Stuck',
              approved_at_unix: 100,
              in_flight_since_unix: 110,
              attempt_count: 1,
              routed_project_id: 'proj_1',
              routed_session_id: 'sess_1',
            },
          ],
        };
      }
      if (payload.action === 'abandon_stale_reply') {
        return { ok: true, pendingReplies: [] };
      }
      return { ok: true, channels: [] };
    },
  });

  await panel.refresh();
  assert.match(container.textContent, /Vault 비밀 참조: slack-token/);
  assert.match(container.textContent, /대상 라우팅: 프로젝트=proj_1 · 세션=sess_1/);

  // Rejects raw secret prefix in vault_secret_name
  const badSecretRes = await panel.submitChannel(
    { isTrusted: true },
    {
      id: 'ch_bad_sec',
      kind: 'slack',
      label: 'Bad',
      sender_allowlist: ['U1'],
      vault_secret_name: 'xoxb-plaintext-secret',
    }
  );
  assert.equal(badSecretRes.ok, false);

  // Rejects plugin_sha256 without explicit confirm_repin: true
  const unconfirmedRepin = await panel.submitChannel(
    { isTrusted: true },
    {
      id: 'ch_repin',
      kind: 'slack',
      label: 'Repin',
      sender_allowlist: ['U1'],
      plugin_exe_path: 'C:\\Tools\\good.exe',
      plugin_sha256: 'b'.repeat(64),
    }
  );
  assert.equal(unconfirmedRepin.ok, false);
  assert.equal(calls.length, 1);

  // Abandon stale reply: 1st click arms; blur disarms; re-arm + 10s timer expires disarms; 2nd click fires IPC
  let abandonBtn = container.findAll((el) => el.getAttribute('data-action') === 'abandon-stale-reply')[0];
  assert.ok(abandonBtn);
  assert.equal(abandonBtn.getAttribute('data-armed'), 'false');

  await abandonBtn.click({ isTrusted: true });
  assert.equal(abandonBtn.getAttribute('data-armed'), 'true');
  assert.equal(calls.length, 1, '1st click must only arm');

  // Blur disarms without calling IPC
  await abandonBtn.dispatch('blur', {});
  assert.equal(abandonBtn.getAttribute('data-armed'), 'false');

  // Re-arm and expire 10s timer -> disarms
  await abandonBtn.click({ isTrusted: true });
  assert.equal(abandonBtn.getAttribute('data-armed'), 'true');
  assert.equal(scheduled[scheduled.length - 1].ms, 10_000);
  scheduled[scheduled.length - 1].fn();
  assert.equal(abandonBtn.getAttribute('data-armed'), 'false');

  // Two consecutive trusted clicks -> executes abandon_stale_reply
  await abandonBtn.click({ isTrusted: true });
  await abandonBtn.click({ isTrusted: true });
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1], { action: 'abandon_stale_reply', id: 'rep_stale' });
  assert.equal(statuses[statuses.length - 1].isError, false);
});

test('P2 channels: repin hash comparison unchecks confirm on input change, dispatch review cancels safely, and approve mentions send step', async () => {
  const doc = createFakeDocument();
  const origCreate = doc.createElement.bind(doc);
  doc.activeElement = null;
  doc.createElement = (tag) => {
    const node = origCreate(tag);
    node.focus = () => { doc.activeElement = node; };
    node.removeAttribute = (name) => { node.attributes.delete(name); };
    return node;
  };
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  const statuses = [];
  const prevHash = 'a'.repeat(64);
  const nextHash = 'b'.repeat(64);

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    onStatus: (msg, isError) => statuses.push({ msg, isError }),
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [{
            id: 'ch_plug',
            kind: 'slack',
            label: 'Slack Ops',
            sender_allowlist: ['U1'],
            enabled: true,
            plugin_exe_path: 'C:\\Tools\\slack.exe',
            plugin_sha256: prevHash,
          }],
          pendingReplies: [{
            id: 'rep_1',
            channel_id: 'ch_plug',
            recipient_id: 'U1',
            text: 'Deploy?',
            approved_at_unix: null,
          }],
        };
      }
      if (payload.action === 'approve_reply') {
        return {
          ok: true,
          pendingReplies: [{
            id: 'rep_1',
            channel_id: 'ch_plug',
            recipient_id: 'U1',
            text: 'Deploy?',
            approved_at_unix: 1000,
          }],
        };
      }
      return { ok: true };
    },
  });

  await panel.refresh();

  // Existing channel shows full SHA-256 without truncation
  assert.match(container.textContent, new RegExp(prevHash));

  // Changing repin inputs clears prior confirm checkbox and renders both hashes side by side
  const idIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-id-input')[0];
  const exeIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-plugin-exe-input')[0];
  const shaIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-plugin-sha256-input')[0];
  const confirmCb = container.findAll((el) => el.getAttribute('data-role') === 'channel-confirm-repin-checkbox')[0];
  confirmCb.checked = true;
  idIn.value = 'ch_plug';
  exeIn.value = 'C:\\Tools\\slack.exe';
  await idIn.dispatch('input', {});
  assert.equal(confirmCb.checked, false, 'changing channel target must uncheck confirm_repin');
  shaIn.value = nextHash;
  await shaIn.dispatch('input', {});
  const compareBox = container.findAll((el) => el.getAttribute('data-role') === 'channel-repin-compare')[0];
  assert.equal(compareBox.hidden, false);
  assert.match(compareBox.textContent, /플러그인 변경 재핀/);
  assert.match(compareBox.textContent, new RegExp(prevHash));
  assert.match(compareBox.textContent, new RegExp(nextHash));

  // Approving explains separate dispatch step and moves focus to dispatch button
  const approveBtn = container.findAll((el) => el.getAttribute('data-action') === 'approve-reply')[0];
  await approveBtn.click({ isTrusted: true });
  assert.match(statuses.at(-1).msg, /승인했습니다.*승인된 응답 전송/);
  const dispatchBtn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply')[0];
  assert.equal(doc.activeElement, dispatchBtn);

  // Opening dispatch review focuses cancel first and cancelling skips dispatch_reply IPC
  await dispatchBtn.click({ isTrusted: true });
  const reviewCancel = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-review-cancel')[0];
  assert.equal(doc.activeElement, reviewCancel);
  assert.equal(calls.some((c) => c.action === 'dispatch_reply'), false);
  await reviewCancel.click({ isTrusted: true });
  assert.equal(calls.some((c) => c.action === 'dispatch_reply'), false);
  const restoredDispatchBtn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply')[0];
  assert.equal(doc.activeElement, restoredDispatchBtn);
});

test('Audit M-08/M-09: empty plugin path shows detach preview, hash update clears confirm_repin, and double dispatch+list error still clears confirm button', async () => {
  const prevHash = 'a'.repeat(64);
  const rotatedHash = 'b'.repeat(64);
  let currentHash = prevHash;
  let dispatchFail = true;
  const doc = createFakeDocument();
  const origCreate = doc.createElement.bind(doc);
  doc.activeElement = null;
  doc.createElement = (tag) => {
    const node = origCreate(tag);
    node.focus = () => { doc.activeElement = node; };
    node.removeAttribute = (name) => { node.attributes.delete(name); };
    return node;
  };
  const win = { navigator: { userActivation: { isActive: true } }, Date, setTimeout: () => 1, clearTimeout() {} };
  const container = doc.createElement('div');
  const statuses = [];
  const calls = [];
  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    onStatus: (msg, isError) => statuses.push({ msg, isError }),
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        if (dispatchFail && calls.some((c) => c.action === 'dispatch_reply')) {
          throw new Error('list failed');
        }
        return {
          ok: true,
          webhooks: [],
          channels: [{
            id: 'ch_plug',
            kind: 'slack',
            label: 'Slack',
            sender_allowlist: ['U1'],
            enabled: true,
            plugin_exe_path: 'C:\\Tools\\slack.exe',
            plugin_sha256: currentHash,
          }],
          pendingReplies: [{
            id: 'rep_1',
            channel_id: 'ch_plug',
            recipient_id: 'U1',
            text: 'Hi',
            approved_at_unix: 100,
          }],
        };
      }
      if (payload.action === 'dispatch_reply') {
        return { ok: false, error: '전송 오류' };
      }
      return { ok: true };
    },
  });

  await panel.refresh();
  const idIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-id-input')[0];
  const exeIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-plugin-exe-input')[0];
  const confirmCb = container.findAll((el) => el.getAttribute('data-role') === 'channel-confirm-repin-checkbox')[0];
  idIn.value = 'ch_plug';
  exeIn.value = '';
  await exeIn.dispatch('input', {});
  const compareBox = container.findAll((el) => el.getAttribute('data-role') === 'channel-repin-compare')[0];
  assert.match(compareBox.textContent, /플러그인 분리/);
  assert.match(compareBox.textContent, /연결 해제/);

  confirmCb.checked = true;
  currentHash = rotatedHash;
  await panel.refresh();
  assert.equal(confirmCb.checked, false, 'baseline plugin hash change on refresh must clear confirm_repin');

  const dispatchBtn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply')[0];
  await dispatchBtn.click({ isTrusted: true });
  const confirmBtn = container.findAll((el) => el.getAttribute('data-action') === 'dispatch-review-confirm')[0];
  await confirmBtn.click({ isTrusted: true });
  assert.equal(container.findAll((el) => el.getAttribute('data-action') === 'dispatch-review-confirm').length, 0);
  assert.equal(doc.activeElement, container.findAll((el) => el.getAttribute('data-action') === 'dispatch-reply')[0]);
  assert.match(statuses.at(-1).msg, /전송 오류/);
});

test('Phase C channels UX: renders routedNotices with trusted open-routed-session and reply status badges', async () => {
  const doc = createFakeDocument();
  const win = {
    navigator: { userActivation: { isActive: true } },
    Date,
    setTimeout: () => 1,
    clearTimeout() {},
  };
  const container = doc.createElement('div');
  const openedPages = [];
  const validSid = '11111111-2222-4333-8444-555555555555';
  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    openPage: async (page) => {
      openedPages.push(page);
    },
    api: async (payload) => {
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [],
          channels: [],
          pendingReplies: [
            { id: 'r-wait', channel_id: 'ch1', recipient_id: 'u1', text: 'pending' },
            { id: 'r-fail', channel_id: 'ch1', recipient_id: 'u1', text: 'failed', approved_at_unix: 100, last_error_redacted: 'timeout' },
          ],
          routedNotices: [
            { channel_id: 'ch1', reply_id: 'r-inbound', project_id: 'p-1', session_id: validSid, routed_at_unix: 1700000100 },
          ],
        };
      }
      return { ok: true };
    },
  });

  await panel.refresh();
  const badges = container.findAll((el) => el.getAttribute('data-role') === 'reply-status-badge');
  assert.deepEqual(badges.map((b) => b.textContent), ['대기 중', '실패']);

  const openBtn = container.findAll((el) => el.getAttribute('data-action') === 'open-routed-session')[0];
  assert.ok(openBtn);
  assert.equal(openBtn.textContent, '연결 대화 열기');
  await openBtn.click({ isTrusted: false });
  assert.equal(openedPages.length, 0);
  await openBtn.click({ isTrusted: true });
  assert.deepEqual(openedPages, [`conversation.html?session=${validSid}`]);
});

test('Track AB-1: webhook rules render Ch.3 ceiling badge, worker telemetry formats counters & last_success_unix, and preset selector updates hints without altering upsert_webhook payload', async () => {
  const doc = createFakeDocument();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const panel = panelMod.createChannelsPanel({
    document: doc,
    window: win,
    container,
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return {
          ok: true,
          webhooks: [
            { hook_id: 'hook_ops', label: 'Ops Alert', routine_id: 'r_ops', enabled: true },
          ],
          channels: [],
          pendingReplies: [],
          workerStatus: {
            state: 'running',
            consecutive_errors: 0,
            last_poll_unix: 1700000500,
            last_success_unix: null,
            total_triggers_dispatched: 7,
            total_inbound_queued: 3,
          },
        };
      }
      if (payload.action === 'worker_status') {
        return {
          ok: true,
          workerStatus: {
            state: 'running',
            consecutive_errors: 0,
            last_poll_unix: 1700000600,
            last_success_unix: 1700000400,
            total_triggers_dispatched: 9,
            total_inbound_queued: 5,
          },
        };
      }
      if (payload.action === 'upsert_webhook') {
        return {
          ok: true,
          webhooks: [
            { hook_id: payload.hook_id, label: payload.label, routine_id: payload.routine_id, enabled: payload.enabled },
          ],
        };
      }
      return { ok: true };
    },
  });

  await panel.refresh();

  // 1. Ch.3 execution ceiling badge on section and webhook item
  const sectionCeiling = container.findAll((el) => el.getAttribute('data-role') === 'webhook-section-ceiling')[0];
  assert.ok(sectionCeiling);
  assert.match(sectionCeiling.textContent, /읽기 전용 · 자동 승인 차단 상한 적용/);

  const hookBadges = container.findAll((el) => el.getAttribute('data-role') === 'webhook-ceiling-badge');
  assert.equal(hookBadges.length, 1);
  assert.equal(hookBadges[0].textContent, '읽기 전용 · 자동 승인 차단 상한 적용');

  // 2. Worker telemetry formatting with null last_success_unix -> '-'
  let telemetry = container.findAll((el) => el.getAttribute('data-role') === 'worker-telemetry')[0];
  assert.ok(telemetry);
  assert.match(telemetry.textContent, /실행 트리거 7건/);
  assert.match(telemetry.textContent, /수신 대기열 3건/);
  assert.match(telemetry.textContent, /마지막 성공 시각: -/);

  // Refresh worker status with non-null last_success_unix -> formatted UTC timestamp
  await panel.refreshWorkerStatus();
  telemetry = container.findAll((el) => el.getAttribute('data-role') === 'worker-telemetry')[0];
  assert.match(telemetry.textContent, /실행 트리거 9건/);
  assert.match(telemetry.textContent, /수신 대기열 5건/);
  assert.match(telemetry.textContent, /마지막 성공 시각: 2023-11-14 22:20:00 UTC/);

  // 3. Webhook source preset selector updates Korean hints & placeholders without mutating backend payload
  const presetSelect = container.findAll((el) => el.getAttribute('data-role') === 'webhook-preset-select')[0];
  const presetHint = container.findAll((el) => el.getAttribute('data-role') === 'webhook-preset-hint')[0];
  const hookIdIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-hook-id')[0];
  const hookLabelIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-hook-label')[0];
  const hookRoutineIn = container.findAll((el) => el.getAttribute('data-role') === 'channel-hook-routine')[0];
  const createHookBtn = container.findAll((el) => el.getAttribute('data-action') === 'create-webhook')[0];

  assert.ok(presetSelect && presetHint && hookIdIn && hookLabelIn && hookRoutineIn && createHookBtn);
  assert.deepEqual(
    presetSelect.children.map((opt) => opt.value),
    ['generic_webhook', 'slack', 'telegram', 'discord']
  );

  for (const [kind, expectedPattern] of [
    ['slack', /X-Slack-Signature/],
    ['telegram', /X-Telegram-Bot-Api-Secret-Token/],
    ['discord', /X-Signature-Ed25519/],
    ['generic_webhook', /X-Naru-Signature/],
  ]) {
    presetSelect.value = kind;
    await presetSelect.dispatch('change', {});
    assert.match(presetHint.textContent, expectedPattern);
  }

  presetSelect.value = 'slack';
  await presetSelect.dispatch('change', {});
  assert.match(hookIdIn.getAttribute('placeholder'), /hook_slack_ops/);

  hookIdIn.value = 'hook_slack_1';
  hookLabelIn.value = 'Slack Ops';
  hookRoutineIn.value = 'r_daily';
  await createHookBtn.click({ isTrusted: true });

  const upsertCall = calls.find((c) => c.action === 'upsert_webhook');
  assert.deepEqual(upsertCall, {
    action: 'upsert_webhook',
    hook_id: 'hook_slack_1',
    label: 'Slack Ops',
    routine_id: 'r_daily',
    enabled: true,
  });
});

test('settings-channels uses ai.workspace.projects (active and archived), excludes archived for new selection, and persists across reopen', async () => {
  const D = require('./fake-dom.cjs');
  const { mountPage } = require('../../cef-host/extension/settings-channels.js');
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
  win.crypto = { randomUUID: () => 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee' };
  const scope = new AbortController();
  const cleanup = [];
  const state = { channels: [], webhooks: [], pendingReplies: [] };
  let onSnapshot = () => {};
  const api = {
    subscribe(fn) {
      onSnapshot = fn;
      return () => {};
    },
    async channels(cmd) {
      if (cmd.action === 'list') return { ok: true, ...state };
      if (cmd.action === 'upsert_channel') {
        const { action: _action, ...record } = cmd;
        state.channels = state.channels.some((c) => c.id === record.id)
          ? state.channels.map((c) => (c.id === record.id ? record : c))
          : [...state.channels, record];
        return { ok: true, channels: state.channels };
      }
      return { ok: true };
    },
  };
  await mountPage({ pageId: 'channels' }, {
    doc,
    main: doc.app,
    signal: scope.signal,
    own: (release) => cleanup.push(release),
    section(id) {
      const el = doc.createElement('section');
      el.setAttribute('id', id);
      return doc.app.appendChild(el);
    },
  }, { win, api });

  onSnapshot({
    ai: {
      workspace: {
        projects: [
          { id: 'p_active', name: '운영 프로젝트', archived: false },
          { id: 'p_archived', name: '보관 프로젝트', archived: true },
        ],
      },
    },
  });

  const btn = (action) => D.all(doc.app, (el) => el.getAttribute('data-action') === action)[0];
  await btn('add-channel').fire('click', { isTrusted: true });
  assert.deepEqual(
    D.one(doc.app, 'messenger-project').children.map((opt) => opt.getAttribute('value')),
    ['', 'p_active']
  );
  D.one(doc.app, 'messenger-name').value = '운영 채널';
  D.one(doc.app, 'messenger-project').value = 'p_active';
  await btn('save-messenger').fire('click', { isTrusted: true });
  assert.equal(state.channels[0].project_id, 'p_active');

  await btn('edit-channel').fire('click', { isTrusted: true });
  assert.equal(D.one(doc.app, 'messenger-project').value, 'p_active');
  scope.abort();
  for (const release of cleanup.reverse()) release();
});
