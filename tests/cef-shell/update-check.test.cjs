'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const { makeDoc, one, text, fakeChrome, fakeWin } = require('./fake-dom.cjs');
const UpdateCheck = require('../../cef-host/extension/update-check.js');

const SCRIPT_PATH = path.join(__dirname, '..', '..', 'cef-host', 'extension', 'update-check.js');

function makeUpdateApi(handler) {
  const calls = [];
  return {
    calls,
    async updateCheck(payload) {
      calls.push(payload);
      return handler(payload);
    },
  };
}

test('renders unconfigured status on mount and unconfigured check reply', async () => {
  const doc = makeDoc();
  const chrome = fakeChrome();
  const win = fakeWin();
  const api = makeUpdateApi((payload) => {
    if (payload.action === 'status') {
      return { ok: true, status: 'unconfigured', currentVersion: '1.0.0', configured: false };
    }
    return { ok: true, status: 'unconfigured', currentVersion: '1.0.0', updateAvailable: false };
  });

  const panel = UpdateCheck.createPanel({ doc, win, chrome, api });
  await panel.ready;

  assert.deepEqual(api.calls, [{ action: 'status' }]);
  assert.match(text(one(panel.el, 'update-check-version')), /v1\.0\.0/);
  assert.match(text(one(panel.el, 'update-check-status')), /설정되어 있지 않습니다/);
  assert.equal(one(panel.el, 'update-release-notes').hidden, true);
  assert.equal(one(panel.el, 'update-check-error').hidden, true);

  const checkBtn = one(panel.el, 'update-check-button');
  await checkBtn.fire('click', { isTrusted: true });
  assert.deepEqual(api.calls, [{ action: 'status' }, { action: 'check' }]);
  assert.match(text(one(panel.el, 'update-check-status')), /설정되어 있지 않습니다/);
});

test('configured status transitions to up_to_date on trusted click', async () => {
  const doc = makeDoc();
  const chrome = fakeChrome();
  const win = fakeWin();
  const api = makeUpdateApi((payload) => {
    if (payload.action === 'status') {
      return { ok: true, status: 'configured', currentVersion: '1.0.0', configured: true };
    }
    return {
      ok: true,
      status: 'up_to_date',
      currentVersion: '1.0.0',
      latestVersion: '1.0.0',
      channel: 'stable',
      updateAvailable: false,
    };
  });

  const panel = UpdateCheck.createPanel({ doc, win, chrome, api });
  await panel.ready;

  assert.match(text(one(panel.el, 'update-check-status')), /업데이트 확인을 눌러/);
  const checkBtn = one(panel.el, 'update-check-button');
  await checkBtn.fire('click', { isTrusted: true });

  assert.match(text(one(panel.el, 'update-check-status')), /최신 버전입니다 \(v1\.0\.0\)/);
  assert.equal(one(panel.el, 'update-release-notes').hidden, true);
});

test('update_available renders metadata and opens safe HTTPS release notes on trusted click only', async () => {
  const doc = makeDoc();
  const chrome = fakeChrome();
  const win = fakeWin();
  const notesUrl = 'https://downloads.example/naru/1.1.0/notes';
  const api = makeUpdateApi((payload) => {
    if (payload.action === 'status') {
      return { ok: true, status: 'configured', currentVersion: '1.0.0', configured: true };
    }
    return {
      ok: true,
      status: 'update_available',
      currentVersion: '1.0.0',
      latestVersion: '1.1.0',
      channel: 'stable',
      publishedAt: '2026-12-01T00:00:00Z',
      msiBytes: 12 * 1024 * 1024,
      releaseNotesUrl: notesUrl,
      updateAvailable: true,
    };
  });

  const panel = UpdateCheck.createPanel({ doc, win, chrome, api });
  await panel.ready;

  const checkBtn = one(panel.el, 'update-check-button');
  // Untrusted click MUST be ignored
  await checkBtn.fire('click', { isTrusted: false });
  await checkBtn.fire('click', {});
  assert.equal(api.calls.length, 1);

  // Trusted click triggers check
  await checkBtn.fire('click', { isTrusted: true });
  assert.equal(api.calls.length, 2);
  assert.match(text(one(panel.el, 'update-check-status')), /새 버전 v1\.1\.0/);
  assert.match(text(one(panel.el, 'update-check-detail')), /정식 채널/);
  assert.match(text(one(panel.el, 'update-check-detail')), /12\.0 MiB/);

  const notesBtn = one(panel.el, 'update-release-notes');
  assert.equal(notesBtn.hidden, false);

  // Untrusted release-notes click MUST NOT open a tab
  await notesBtn.fire('click', { isTrusted: false });
  assert.equal(chrome.log.created.length, 0);

  // Trusted release-notes click opens tab
  await notesBtn.fire('click', { isTrusted: true });
  assert.deepEqual(chrome.log.created, [{ url: notesUrl }]);
});

test('rejects non-HTTPS, local, private, IPv6-mapped, userinfo, and BiDi releaseNotesUrl', async () => {
  const unsafeUrls = [
    '',
    'http://downloads.example/notes',
    'javascript:alert(1)',
    'file:///C:/notes.html',
    'https://user:pass@downloads.example/notes',
    'https://localhost/notes',
    'https://naru-api.localhost/notes',
    'https://device.local/notes',
    'https://meta.internal/notes',
    'https://127.0.0.1/notes',
    'https://10.0.0.1/notes',
    'https://172.16.0.1/notes',
    'https://192.168.1.5/notes',
    'https://169.254.169.254/latest/meta-data/',
    'https://100.64.0.1/notes',
    'https://0.0.0.0/notes',
    'https://224.0.0.1/notes',
    'https://[::1]/notes',
    'https://[::]/notes',
    'https://[fc00::1]/notes',
    'https://[fe80::1]/notes',
    'https://[::ffff:127.0.0.1]/notes',
    'https://[::ffff:169.254.169.254]/notes',
    'https://[::ffff:192.168.1.1]/notes',
    'https://intranet/notes',
    'https://intranet./notes',
    'https://192.0.0.1/notes',
    'https://192.0.2.1/notes',
    'https://198.18.0.1/notes',
    'https://198.51.100.1/notes',
    'https://203.0.113.1/notes',
    'https://[64:ff9b::7f00:1]/notes',
    'https://[64:ff9b:1::1]/notes',
    'https://[2001::1]/notes',
    'https://[2001:db8::1]/notes',
    'https://[2002:7f00:1::1]/notes',
    'https://downloads.example/\u202enotes',
    `https://downloads.example/${'a'.repeat(500)}`,
  ];

  for (const url of unsafeUrls) {
    assert.equal(
      UpdateCheck.isSafeReleaseNotesUrl(url),
      false,
      `expected unsafe releaseNotesUrl to be rejected: ${JSON.stringify(url)}`
    );
  }

  // Public HTTPS URLs pass
  assert.equal(UpdateCheck.isSafeReleaseNotesUrl('https://downloads.example/notes'), true);
  assert.equal(UpdateCheck.isSafeReleaseNotesUrl('https://93.184.216.34/notes'), true);

  // Unsafe URL in update_available keeps the release notes button hidden
  const doc = makeDoc();
  const chrome = fakeChrome();
  const win = fakeWin();
  const api = makeUpdateApi((payload) => {
    if (payload.action === 'status') {
      return { ok: true, status: 'configured', currentVersion: '1.0.0', configured: true };
    }
    return {
      ok: true,
      status: 'update_available',
      currentVersion: '1.0.0',
      latestVersion: '1.1.0',
      channel: 'stable',
      releaseNotesUrl: 'https://naru-api.localhost/evil',
      updateAvailable: true,
    };
  });
  const panel = UpdateCheck.createPanel({ doc, win, chrome, api });
  await panel.ready;
  await one(panel.el, 'update-check-button').fire('click', { isTrusted: true });

  const notesBtn = one(panel.el, 'update-release-notes');
  assert.equal(notesBtn.hidden, true);
  await notesBtn.fire('click', { isTrusted: true });
  assert.equal(chrome.log.created.length, 0);
});

test('handles host error replies, rejected promises, and in-flight re-entrancy safely', async () => {
  const doc = makeDoc();
  const chrome = fakeChrome();
  const win = fakeWin();
  let resolveCheck;
  const api = makeUpdateApi((payload) => {
    if (payload.action === 'status') {
      return { ok: true, status: 'configured', currentVersion: '1.0.0', configured: true };
    }
    return new Promise((resolve) => {
      resolveCheck = resolve;
    });
  });

  const panel = UpdateCheck.createPanel({ doc, win, chrome, api });
  await panel.ready;

  const checkBtn = one(panel.el, 'update-check-button');
  const p1 = checkBtn.fire('click', { isTrusted: true });
  const p2 = checkBtn.fire('click', { isTrusted: true });
  // Second click while busy MUST NOT issue a duplicate request
  assert.equal(api.calls.length, 2);
  assert.equal(checkBtn.disabled, true);

  resolveCheck({ ok: false, error: '업데이트 서버에 연결하지 못했습니다.' });
  await Promise.all([p1, p2]);

  assert.equal(checkBtn.disabled, false);
  assert.equal(one(panel.el, 'update-check-error').hidden, false);
  assert.match(text(one(panel.el, 'update-check-error')), /업데이트 서버에 연결하지 못했습니다/);

  // Network throw path
  const throwApi = makeUpdateApi(() => Promise.reject(new Error('offline')));
  const panel2 = UpdateCheck.createPanel({ doc: makeDoc(), win, chrome, api: throwApi });
  await panel2.ready;
  assert.equal(one(panel2.el, 'update-check-error').hidden, false);
  assert.match(text(one(panel2.el, 'update-check-error')), /연결하지 못했습니다/);
});

test('general settings shows the installed build, then checks and retries via the host', async () => {
  const checked = [
    { ok: true, status: 'up_to_date', latestVersion: '1.0.1' },
    new Error('offline'),
    { ok: true, status: 'update_available', currentVersion: '1.0.0', latestVersion: '1.0.1' },
  ];
  const api = makeUpdateApi(({ action }) => {
    if (action === 'status') return { ok: true, status: 'configured', currentVersion: '1.0.0' };
    const reply = checked.shift();
    if (reply instanceof Error) throw reply;
    return reply;
  });
  const views = [];
  const controller = UpdateCheck.createController({ api, onChange: (view) => views.push(view) });
  assert.equal(views.at(-1).status, 'loading');
  await controller.ready;
  assert.equal(views.at(-1).currentVersion, '1.0.0');
  assert.equal(views.at(-1).status, 'configured');
  assert.deepEqual(api.calls, [{ action: 'status' }]);
  await controller.checkNow();
  assert.equal(views.at(-1).status, 'error');
  assert.equal(views.at(-1).buttonLabel, '다시 시도');
  await controller.checkNow();
  assert.equal(views.at(-1).status, 'error');
  assert.match(views.at(-1).message, /연결하지 못했습니다/);
  assert.equal(views.at(-1).currentVersion, '1.0.0');
  await controller.checkNow();
  assert.equal(views.at(-1).status, 'update_available');
  assert.match(views.at(-1).message, /1\.0\.1/);
  assert.equal(views.at(-1).busy, false);
  assert.deepEqual(api.calls, [{ action: 'status' }, { action: 'check' }, { action: 'check' }, { action: 'check' }]);
});

test('general settings discards late updates and ignores clicks after leaving the page', async () => {
  const lifecycle = new AbortController();
  let releaseCheck;
  const api = makeUpdateApi(({ action }) => {
    if (action === 'status') return { ok: true, status: 'configured', currentVersion: '1.0.0' };
    return new Promise((resolve) => { releaseCheck = resolve; });
  });
  const views = [];
  const controller = UpdateCheck.createController({
    api, signal: lifecycle.signal, onChange: (view) => views.push(view),
  });
  await controller.ready;
  const pending = controller.checkNow();
  assert.equal(views.at(-1).status, 'checking');
  assert.equal(views.at(-1).busy, true);
  assert.equal(await controller.checkNow(), null);
  lifecycle.abort();
  releaseCheck({ ok: true, status: 'up_to_date', currentVersion: '1.0.0', latestVersion: '1.0.0' });
  assert.equal(await pending, null);
  assert.equal(await controller.checkNow(), null);
  assert.deepEqual(views.map((view) => view.status), ['loading', 'configured', 'checking']);
  assert.deepEqual(api.calls, [{ action: 'status' }, { action: 'check' }]);
});

test('update-check.js passes syntax check and static DOM/route hygiene gates', () => {
  execFileSync(process.execPath, ['--check', SCRIPT_PATH], { stdio: 'pipe' });
  const src = fs.readFileSync(SCRIPT_PATH, 'utf8');

  const forbiddenSinks =
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;
  assert.equal(forbiddenSinks.test(src), false, 'forbidden DOM or eval sink detected');

  const forbiddenChildrenMethod = /\.children\s*\.\s*(map|forEach|filter|find|some)\s*\(/;
  assert.equal(forbiddenChildrenMethod.test(src), false, 'HTMLCollection array method detected');

  assert.equal(/\/v1\//.test(src), false, 'must not contain any /v1/ route literal or comment');
});

test('general settings hides and disables update-check button when status is unconfigured', async () => {
  const Personal = require('../../cef-host/extension/settings-personal.js');
  const UI = require('../../cef-host/extension/settings-ui.js');
  const makeTestDoc = () => {
    const d = makeDoc();
    const createEl = d.createElement;
    d.createElement = (tag) => {
      const el = createEl(tag);
      el.getBoundingClientRect = () => ({ top: 0, left: 0, width: 40 });
      return el;
    };
    return d;
  };
  const win = fakeWin();
  win.top = win;
  win.location = { pathname: '/settings.html', hash: '#general' };
  const chrome = fakeChrome();
  const updateCalls = [];
  let updateStatus = 'unconfigured';
  const api = {
    async updateCheck(payload) {
      updateCalls.push(payload);
      return { ok: true, status: updateStatus, currentVersion: '1.0.0', configured: updateStatus !== 'unconfigured' };
    },
    async browserSettings() {
      return { ok: true, searchEngine: 'google', engines: [{ id: 'google', name: 'Google' }] };
    },
    async settingsControls() {
      return {
        ok: true,
        settings: { screenshot_enabled: true },
        preferred_languages: { supported: false, reason: 'unregistered' },
        spellcheck_enabled: { supported: false, reason: 'unregistered' },
      };
    },
  };

  let ready;
  const doc = makeTestDoc();
  const view = UI.mount(doc.app, {
    doc,
    win,
    chrome,
    isAvailable: () => false,
    mountPage(route, context) {
      ready = Personal.mountPage(route, context, { doc, win, chrome, api });
      return ready;
    },
  });
  await ready;

  const row = require('./fake-dom.cjs').all(doc.app, (n) => n.getAttribute('data-settings-row') === 'check-for-updates')[0];
  const btn = require('./fake-dom.cjs').all(row, (n) => n.tagName === 'BUTTON')[0];
  assert.equal(btn.hidden, true);
  assert.equal(btn.disabled, true);
  await btn.fire('click', { isTrusted: true });
  assert.deepEqual(updateCalls, [{ action: 'status' }]);
  view.dispose();

  updateStatus = 'configured';
  const doc2 = makeTestDoc();
  const view2 = UI.mount(doc2.app, {
    doc: doc2,
    win,
    chrome,
    isAvailable: () => false,
    mountPage(route, context) {
      ready = Personal.mountPage(route, context, { doc: doc2, win, chrome, api });
      return ready;
    },
  });
  await ready;
  const row2 = require('./fake-dom.cjs').all(doc2.app, (n) => n.getAttribute('data-settings-row') === 'check-for-updates')[0];
  const btn2 = require('./fake-dom.cjs').all(row2, (n) => n.tagName === 'BUTTON')[0];
  assert.equal(btn2.hidden, false);
  assert.equal(btn2.disabled, false);
  view2.dispose();
});
