'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');
const { createRequest, explicitAction, start } = require('../../cef-host/extension/vault.js');
const html = fs.readFileSync(path.join(__dirname, '../../cef-host/extension/vault.html'), 'utf8');

test('Vault commands send names only and return only the name list', async () => {
  const requests = [];
  const send = createRequest(async (...args) => {
    requests.push(args);
    return { json: { ok: true, names: ['fixture'], cancelled: false, ignored: 'synthetic data' } };
  });
  assert.deepEqual(await send({ action: 'list' }), { names: ['fixture'], totpNames: [], cancelled: false });
  assert.deepEqual(await send({ action: 'copy', name: 'fixture', ignored: 'synthetic data' }), {
    names: ['fixture'], totpNames: [], cancelled: false,
  });
  assert.deepEqual(requests, [
    ['POST', '/v1/vault', { action: 'list' }],
    ['POST', '/v1/vault', { action: 'copy', name: 'fixture' }],
  ]);
  await assert.rejects(createRequest(async () => ({ json: { ok: true, names: [4] } }))({ action: 'list' }));
});

test('Vault mutations require a trusted current activation and the page contains no value input', () => {
  assert.equal(explicitAction({ isTrusted: true }, { isActive: true }), true);
  assert.equal(explicitAction({ isTrusted: true }, { isActive: false }), false);
  assert.equal(explicitAction({ isTrusted: false }, { isActive: true }), false);
  assert.equal(explicitAction({ isTrusted: true }, null), false);
  assert.doesNotMatch(html, /type=["']password|textarea|contenteditable/i);
  assert.match(html, /connect-src https:\/\/naru-api\.localhost;/);
  assert.match(html, /form-action 'none'/);
  assert.match(html, /href="settings\.html#devices"/);
  assert.doesNotMatch(html, /settings\.html#channels/);
  assert.match(html, /aria-label="금고 섹션"/);
  assert.match(html, /aria-label="다른 관리 화면"/);
  assert.match(html, /href="#vault-items-section"[^>]*aria-current="location"/);
  assert.match(html, /href="settings\.html#access"><span class="ui-row-label">접근 권한<\/span>/);
  assert.match(html, /data-vault-requires-unlock="true"/);
  assert.match(html, /결제 · 주소/);
  assert.doesNotMatch(html, /1카드 결제 금고/);
});

test('backup requests carry only the action and results expose names and validated success counts', async () => {
  const requests = [];
  const exportResult = { names: ['fixture'], totpNames: [], exported: 1 };
  const restoreResult = { names: ['fixture', 'restored'], totpNames: ['restored'], imported: 1, skipped: 2 };
  const extra = { path: 'fixture path', value: 'fixture value', passphrase: 'fixture passphrase' };
  const send = createRequest(async (method, url, body) => {
    requests.push([method, url, body]);
    return { json: { ok: true, ...extra, ...(body.action === 'export_backup' ? exportResult : restoreResult) } };
  });
  assert.deepEqual(await send({ action: 'export_backup', name: 'fixture', ...extra }), { ...exportResult, cancelled: false });
  assert.deepEqual(await send({ action: 'restore_backup', name: 'fixture', ...extra }), { ...restoreResult, cancelled: false });
  assert.deepEqual(requests, [
    ['POST', '/v1/vault', { action: 'export_backup' }], ['POST', '/v1/vault', { action: 'restore_backup' }],
  ]);
  const respond = (json, action = 'restore_backup') => createRequest(async () => ({ json }))({ action });
  assert.deepEqual(await respond({ ok: true, cancelled: true, names: [], imported: 5 }), { names: [], totpNames: [], cancelled: true });
  for (const imported of [undefined, '1', -1, 0.2, Number.MAX_SAFE_INTEGER + 1]) {
    await assert.rejects(respond({ ok: true, ...restoreResult, imported }), /복원 결과를 확인하지 못했습니다/);
  }
  await assert.rejects(respond({ ok: true, names: ['fixture'] }, 'export_backup'), /백업 저장 결과를 확인하지 못했습니다/);
  await assert.rejects(respond({ ok: false, error: `${extra.path} ${extra.passphrase}` }), /복원 결과를 확인하지 못했습니다/);
  const known = '백업 암호를 확인하거나 손상되지 않은 나루 Vault 백업 파일을 선택하세요.';
  await assert.rejects(respond({ ok: false, error: known }), { message: known });
});

async function page(initialNames = [], initialTotpNames = []) {
  const doc = D.makeDoc();
  const flags = new Set();
  const create = doc.createElement;
  doc.createElement = (tag) => Object.assign(create(tag), {
    classList: { toggle(name, force) { if (force) flags.add(name); else flags.delete(name); } },
    append(...children) { children.forEach((child) => this.appendChild(child)); },
    replaceChildren() { for (const child of [...this.children]) this.removeChild(child); },
    querySelectorAll(selector) {
      const tags = selector.split(',').map((item) => item.trim().toUpperCase());
      return D.all(this, (node) => tags.includes(node.tagName));
    },
  });
  const nodes = new Map(Array.from(html.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g),
    ([, tag, id]) => [id, Object.assign(doc.createElement(tag), { id })]));
  doc.getElementById = (id) => nodes.get(id);
  const element = (id) => doc.getElementById(id);
  const form = element('vault-add');
  form.append(element('vault-name'), element('vault-generate'), element('vault-add-totp'));

  const calls = [];
  let answer;
  const userActivation = { isActive: true };
  const chrome = D.fakeChrome();
  let now = 1_800_000_010_000;
  const win = Object.assign(D.fakeWin(), { document: doc, chrome, Date: { now: () => now }, navigator: { userActivation }, naruApi: async (_method, _path, body) => {
    if (body && body.action === 'lock_status') {
      return {
        json: {
          ok: true,
          lock: {
            state: 'uninitialized',
            hasMasterPassword: false,
            hasWindowsHello: false,
            hasRecoveryKey: false,
            remainingIdleSecs: null,
            backoffRemainingSecs: 0,
            failedAttempts: 0,
          },
        },
      };
    }
    calls.push(body);
    return { json: await (answer ?? { ok: true, names: initialNames, totpNames: initialTotpNames }) };
  } });
  win.top = win;
  start(win);
  await new Promise((resolve) => setImmediate(resolve));
  const click = (id, isTrusted = true) => (typeof id === 'string' ? element(id) : id).fire('click', { isTrusted });
  const submit = (id, isTrusted = true) => form.fire('submit', { isTrusted, submitter: element(id) });
  const at = (seconds) => { now = seconds * 1000; win.runTimers(); };
  const setHidden = (hidden) => { doc.hidden = hidden; return doc.fire('visibilitychange'); };
  return { element, calls, click, submit, at, setHidden, win, userActivation, flags, chrome, reply: (json) => { answer = json; } };
}

test('the Vault keeps backup and browser CSV controls without a Chromium password-manager link', async () => {
  const { element, calls, chrome } = await page();
  assert.match(html, /암호화된 나루 백업 파일로 저장된 항목을 안전하게 내보내거나 복원합니다/);
  assert.equal(element('vault-login-import'), undefined);
  assert.doesNotMatch(html, /vault-login-import|chrome:\/\/password-manager|사이트 로그인 CSV는 비밀번호 관리자/);
  assert.doesNotMatch(fs.readFileSync(require.resolve('../../cef-host/extension/vault.js'), 'utf8'),
    /vault-login-import|chrome:\/\/password-manager/);
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(calls, [{ action: 'list' }]);
});

test('backup needs a trusted review and separately trusted confirmation, and disables competing operations', async () => {
  const { element, calls, click, userActivation, reply } = await page(['fixture']);
  assert.deepEqual(calls, [{ action: 'list' }]);
  assert.equal(element('vault-export').disabled, false);
  assert.equal(element('vault-backup-review').hidden, true);
  await click('vault-export', false);
  userActivation.isActive = false;
  await click('vault-export');
  userActivation.isActive = true;
  assert.equal(element('vault-backup-review').hidden, true);
  await click('vault-export');
  assert.equal(element('vault-backup-review').hidden, false);
  assert.match(element('vault-backup-review-detail').textContent, /새 백업 파일 이름.*암호를 잃어버리면/);
  assert.equal(calls.length, 1);
  await click('vault-backup-confirm', false);
  assert.equal(calls.length, 1);
  await click('vault-backup-cancel');
  assert.equal(calls.length, 1);
  assert.equal(element('vault-backup-review').hidden, true);

  await click('vault-export');
  let resolve;
  reply(new Promise((done) => { resolve = done; }));
  const pending = click('vault-backup-confirm');
  assert.deepEqual(calls, [{ action: 'list' }, { action: 'export_backup' }]);
  for (const id of ['vault-export', 'vault-restore', 'vault-name', 'vault-backup-confirm']) assert.equal(element(id).disabled, true);
  await click('vault-backup-confirm');
  await click('vault-restore');
  assert.equal(calls.length, 2);
  resolve({ ok: true, names: ['fixture'], exported: 1 });
  await pending;
  assert.match(element('vault-status').textContent, /항목 1개를 암호화해 백업했습니다/);
  assert.equal(element('vault-export').disabled, false);
  assert.equal(element('vault-restore').disabled, false);
});

test('restore remains available when empty and handles cancellation, safe failure and merged names', async () => {
  const { element, calls, click, flags, reply, win } = await page();
  assert.equal(element('vault-export').disabled, true);
  assert.equal(element('vault-restore').disabled, false);
  await click('vault-export');
  assert.equal(element('vault-backup-review').hidden, true);
  await click('vault-restore');
  assert.equal(win.document.activeElement, element('vault-backup-cancel'), 'restore review must default focus to cancel');
  assert.match(element('vault-backup-review-detail').textContent, /이름이 같은 항목은 기존 값을 유지합니다/);
  reply({ ok: true, cancelled: true, names: [] });
  await click('vault-backup-confirm');
  assert.match(element('vault-status').textContent, /복원을 취소/);
  assert.equal(element('vault-export').disabled, true);

  await click('vault-restore');
  reply({ ok: false, error: 'fixture path and passphrase' });
  await click('vault-backup-confirm');
  assert.match(element('vault-status').textContent, /복원 결과를 확인하지 못했습니다/);
  assert.doesNotMatch(element('vault-status').textContent, /fixture path and passphrase/);
  assert.equal(flags.has('vault-error'), true);
  assert.equal(element('vault-restore').disabled, false);

  await click('vault-restore');
  reply({ ok: true, names: ['restored', 'restored TOTP'], totpNames: ['restored TOTP'], imported: 2, skipped: 2, value: 'synthetic private value' });
  await click('vault-backup-confirm');
  assert.match(element('vault-status').textContent, /항목 2개.*같은 이름의 2개/);
  assert.equal(flags.has('vault-error'), false);
  assert.equal(element('vault-export').disabled, false);
  assert.equal(element('vault-items').children.length, 2);
  assert.equal(element('vault-items').children[1].getAttribute('data-vault-kind'), 'totp');
  assert.doesNotMatch(D.text(element('vault-items')), /synthetic private value/);
  const [copy] = D.all(element('vault-items'), (node) => node.tagName === 'BUTTON' && node.textContent === '복사');
  await click(copy);
  assert.deepEqual(calls, [{ action: 'list' }, ...Array(3).fill({ action: 'restore_backup' }), { action: 'copy', name: 'restored' }]);
});

test('TOTP requests carry only names and only the explicit reveal returns a timed code', async () => {
  const base = { names: ['fixture'], totpNames: ['fixture'], cancelled: false };
  const code = { code: '01234567', expiresAt: 1_800_000_030 };
  const requests = [];
  const send = createRequest(async (_method, _url, body) => {
    requests.push(body);
    return { json: { ok: true, ...base, ...code, secret: 'synthetic private token' } };
  });
  for (const action of ['add_totp', 'replace_totp', 'copy_totp', 'delete_totp', 'show_totp']) {
    const payload = { action, name: 'fixture', secret: 'synthetic private token' };
    assert.deepEqual(await send(payload), action === 'show_totp' ? { ...base, ...code } : base);
    assert.deepEqual(requests.at(-1), { action, name: 'fixture' });
  }
  const respond = (overrides) => createRequest(async () => ({ json: { ok: true, ...base, ...code, ...overrides } }))({ action: 'show_totp' });
  assert.deepEqual(await respond({ cancelled: true, code: undefined }), { ...base, cancelled: true });
  for (const totpNames of [null, ['unknown'], [42]]) await assert.rejects(respond({ totpNames }), /Vault 목록/);
  for (const code of [undefined, 123456, '1234567', '<script>']) await assert.rejects(respond({ code }), /인증 코드/);
  for (const expiresAt of [undefined, '1800000030', 0, 1.5]) await assert.rejects(respond({ expiresAt }), /인증 코드/);
});

const totpCode = { code: '012345', expiresAt: 1_800_000_030 };

function findAction(row, action) {
  const buttons = D.all(row, (node) => node.getAttribute('data-vault-action') === action);
  assert.equal(buttons.length, 1, `expected one ${action} button`);
  return buttons[0];
}

test('TOTP rows add, copy, replace and delete only through explicit native actions', async () => {
  const { element, reply, calls, click, submit } = await page(['plain']);
  const items = element('vault-items');
  const input = element('vault-name');
  input.value = '  fixture  ';
  await submit('vault-add-totp', false);
  assert.deepEqual(calls, [{ action: 'list' }]);
  reply({ ok: true, names: ['plain'], cancelled: true });
  await submit('vault-add-totp');
  assert.equal(input.value, '  fixture  ');
  assert.match(element('vault-status').textContent, /입력을 취소/);
  const saved = { ok: true, names: ['plain', 'fixture'], totpNames: ['fixture'] };
  reply(saved);
  await submit('vault-add-totp');
  assert.equal(input.value, '');
  const [plain, totp] = items.children;
  assert.equal(plain.getAttribute('data-vault-kind'), 'secret');
  assert.equal(totp.getAttribute('data-vault-kind'), 'totp');
  assert.match(findAction(totp, 'show_totp').getAttribute('aria-label'), /fixture.*코드 보기/);
  assert.equal(findAction(plain, 'copy').textContent, '복사');
  reply({ ...saved, ...totpCode });
  await click(findAction(totp, 'copy_totp'), false);
  await click(findAction(totp, 'copy_totp'));
  assert.match(element('vault-status').textContent, /Windows 클립보드에 복사/);
  assert.doesNotMatch(D.text(items), /012345/);
  await click(findAction(totp, 'replace_totp'));
  assert.match(element('vault-status').textContent, /설정 키를 교체/);
  await click(findAction(totp, 'delete'));
  const confirmedRow = items.children[1];
  assert.match(D.text(confirmedRow), /삭제할까요/);
  await click(findAction(confirmedRow, 'confirm_delete'), false);
  assert.equal(calls.length, 5);
  reply({ ok: true, names: ['plain'] });
  await click(findAction(confirmedRow, 'confirm_delete'));
  assert.equal(items.children.length, 1);
  assert.deepEqual(calls, [
    { action: 'list' }, ...Array(2).fill({ action: 'add_totp', name: 'fixture' }),
    { action: 'copy_totp', name: 'fixture' }, { action: 'replace_totp', name: 'fixture' },
    { action: 'delete_totp', name: 'fixture' },
  ]);
});

test('TOTP reveal clears at absolute expiry, on hide, on change and on page exit', async () => {
  const { element, reply, click, at, setHidden, win } = await page(['fixture'], ['fixture']);
  const row = element('vault-items').children[0];
  const [display] = D.all(row, (node) => node.className === 'vault-totp-code');
  const active = findAction(row, 'show_totp');
  const saved = { ok: true, names: ['fixture'], totpNames: ['fixture'] };
  const expectCleared = () => {
    assert.equal(display.hidden, true);
    assert.equal(display.textContent, '');
    assert.equal(display.getAttribute('data-expires-at'), null);
    assert.equal(active.getAttribute('aria-expanded'), 'false');
    assert.equal(active.getAttribute('aria-describedby'), null);
  };
  expectCleared();
  reply({ ...saved, ...totpCode });
  await click(active, false);
  expectCleared();
  await click(active);
  assert.equal(display.hidden, false);
  assert.equal(display.textContent, totpCode.code);
  assert.equal(display.getAttribute('data-expires-at'), String(totpCode.expiresAt));
  assert.equal(active.getAttribute('aria-expanded'), 'true');
  assert.equal(active.getAttribute('aria-describedby'), display.id);
  assert.doesNotMatch(element('vault-status').textContent, /012345/);
  at(totpCode.expiresAt - 1);
  assert.equal(display.hidden, false);
  at(totpCode.expiresAt);
  expectCleared();
  await click(active);
  assert.match(element('vault-status').textContent, /코드가 만료/);
  expectCleared();

  const fresh = { ...saved, code: '01234567', expiresAt: totpCode.expiresAt + 45 };
  reply(fresh);
  await click(active);
  assert.equal(display.textContent, fresh.code);
  await click(findAction(row, 'hide_totp'));
  expectCleared();
  await click(active);
  await setHidden(true);
  await setHidden(false);
  expectCleared();
  await click(active);
  await click(findAction(row, 'replace_totp'));
  expectCleared();
  await click(active);
  for (const listener of win.listeners.pagehide) listener();
  expectCleared();

  let resolve;
  reply(new Promise((done) => { resolve = done; }));
  const pending = click(active);
  await setHidden(true);
  await setHidden(false);
  resolve(fresh);
  await pending;
  expectCleared();

  // Regression: #save-prompt= opens add disclosure cleanly without breaking existing prompt checks.
  assert.match(html, /id="vault-add-disclosure"/);
  assert.match(html, /id="vault-view-passwords"/);
  assert.match(html, /id="vault-view-cards"/);
});
