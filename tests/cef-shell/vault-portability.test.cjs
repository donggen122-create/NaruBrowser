'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const PORTABILITY_JS_PATH = path.join(
  __dirname,
  '..',
  '..',
  'cef-host',
  'extension',
  'vault_portability.js'
);
const portability = require(PORTABILITY_JS_PATH);

function makeRichDoc() {
  const doc = D.makeDoc();
  const baseCreate = doc.createElement;
  doc.createElement = (tag) => {
    const node = baseCreate(tag);
    node.append = function (...children) {
      for (const child of children) {
        this.appendChild(child);
      }
    };
    node.replaceChildren = function (...children) {
      for (const existing of [...this.children]) {
        this.removeChild(existing);
      }
      for (const child of children) {
        this.appendChild(child);
      }
    };
    return node;
  };
  return doc;
}

function collectText(node) {
  let out = node.textContent || '';
  for (const child of Array.from(node.children || [])) {
    out += ' ' + collectText(child);
  }
  return out;
}

test('vault_portability.js has zero forbidden DOM sinks, zero .children array methods, and zero raw API path strings', () => {
  const src = fs.readFileSync(PORTABILITY_JS_PATH, 'utf8');
  const FORBIDDEN_SINKS =
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;
  const FORBIDDEN_CHILDREN_METHODS =
    /\.children\s*\.\s*(map|forEach|filter|find|some)\s*\(/;
  const FORBIDDEN_API_PATH = /\/v1\//;

  assert.equal(FORBIDDEN_SINKS.test(src), false, 'forbidden DOM/eval sink found');
  assert.equal(FORBIDDEN_CHILDREN_METHODS.test(src), false, 'forbidden .children.<arrayMethod> found');
  assert.equal(FORBIDDEN_API_PATH.test(src), false, 'forbidden /v1/ path string found');
  assert.equal(globalThis.NaruVaultPortability, portability);
});

test('trusted user activation gate blocks untrusted clicks and inactive userActivation', async () => {
  const doc = makeRichDoc();
  const statusEl = doc.createElement('p');
  const calls = [];
  const win = { navigator: { userActivation: { isActive: true } } };

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      return { ok: true };
    },
  });

  // Untrusted event
  assert.equal(await ctrl.runHealthAudit({ isTrusted: false }), null);
  assert.equal(await ctrl.previewImport('bitwarden_json', { isTrusted: false }), null);
  assert.equal(
    await ctrl.fillFocusedField(
      { entryName: 'Bank', savedOrigin: 'https://bank.example', fieldType: 'password' },
      { isTrusted: false }
    ),
    null
  );

  // Trusted event but inactive userActivation
  win.navigator.userActivation.isActive = false;
  assert.equal(await ctrl.runHealthAudit({ isTrusted: true }), null);
  assert.equal(await ctrl.bindOrigin('Bank', 'https://bank.example', 'alice', { isTrusted: true }), null);
  assert.equal(await ctrl.commitImport({ isTrusted: true }), null);
  assert.equal(
    await ctrl.fillFocusedField(
      { entryName: 'Bank', savedOrigin: 'https://bank.example', fieldType: 'password' },
      { isTrusted: true }
    ),
    null
  );

  assert.deepEqual(calls, []);
});

test('health audit renders score, Korean flag labels, and reuse group badges without secrets', async () => {
  const doc = makeRichDoc();
  const healthEl = doc.createElement('section');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };

  const calls = [];
  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    healthContainer: healthEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      return {
        ok: true,
        report: {
          score: 62,
          totalEntries: 3,
          passwordEntries: 2,
          totpEntries: 1,
          weakCount: 1,
          shortCount: 1,
          reusedCount: 2,
          missingTotpCount: 1,
          unexpectedSecretField: 'MUST-NEVER-RENDER',
          items: [
            {
              name: '<script>alert(1)</script>Bank',
              isTotp: false,
              charLengthBucket: 'lt8',
              flags: ['too_short', 'low_entropy', 'reused', 'missing_totp'],
              reuseGroupId: 1,
              hasOriginBinding: true,
              hasCompanionTotp: false,
              leakedPassword: 'SHOULD-BE-STRIPPED',
            },
            {
              name: 'Portal',
              isTotp: false,
              charLengthBucket: '16_plus',
              flags: ['reused'],
              reuseGroupId: 1,
              hasOriginBinding: false,
              hasCompanionTotp: true,
            },
            {
              name: 'Portal (TOTP)',
              isTotp: true,
              charLengthBucket: 'totp',
              flags: [],
              reuseGroupId: null,
              hasOriginBinding: false,
              hasCompanionTotp: true,
            },
          ],
        },
      };
    },
  });

  const report = await ctrl.runHealthAudit({ isTrusted: true });
  assert.equal(report.score, 62);
  assert.deepEqual(calls, [{ action: 'audit_health' }]);

  const rendered = collectText(healthEl);
  assert.match(rendered, /보안 점수: 62 \/ 100/);
  assert.match(rendered, /너무 짧음/);
  assert.match(rendered, /낮은 복잡도/);
  assert.match(rendered, /중복 암호/);
  assert.match(rendered, /2FA\(TOTP\) 미설정/);
  assert.match(rendered, /중복 그룹 #1/);
  assert.match(rendered, /오리진 연결됨/);
  // Rendered via textContent safely, and unexpected secret fields stripped
  assert.doesNotMatch(rendered, /MUST-NEVER-RENDER/);
  assert.doesNotMatch(rendered, /SHOULD-BE-STRIPPED/);
});

test('two-phase import preview and explicit trusted commit flow works end-to-end', async () => {
  const doc = makeRichDoc();
  const previewEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    importPreviewContainer: previewEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'preview_import') {
        return {
          ok: true,
          importToken: 'imp_0123456789abcdef0123456789abcdef',
          format: 'onepassword_csv',
          summary: { total: 3, ready: 1, duplicate: 1, invalid: 0, overLimit: 1 },
          rows: [
            {
              index: 0,
              name: 'GitHub',
              origin: 'https://github.com',
              usernameLabel: 'octocat',
              hasTotp: true,
              status: 'ready',
              reasonCode: null,
            },
            {
              index: 1,
              name: 'Existing',
              origin: 'https://existing.example',
              usernameLabel: null,
              hasTotp: false,
              status: 'duplicate',
              reasonCode: 'duplicate_entry',
            },
            {
              index: 2,
              name: 'Overflow',
              origin: 'https://overflow.example',
              usernameLabel: null,
              hasTotp: false,
              status: 'over_limit',
              reasonCode: 'vault_full',
            },
          ],
        };
      }
      if (payload.action === 'commit_import') {
        return {
          ok: true,
          imported: 1,
          totpImported: 1,
          skippedDuplicates: 1,
          invalid: 0,
          overLimit: 1,
        };
      }
      throw new Error('unexpected action');
    },
  });

  // Committing before preview fails cleanly without calling host
  assert.equal(await ctrl.commitImport({ isTrusted: true }), null);
  assert.equal(calls.length, 0);

  // Phase 1: preview
  const preview = await ctrl.previewImport('onepassword_csv', { isTrusted: true });
  assert.equal(preview.importToken, 'imp_0123456789abcdef0123456789abcdef');
  assert.equal(ctrl.getStagedPreview().importToken, preview.importToken);
  const previewText = collectText(previewEl);
  assert.match(previewText, /GitHub/);
  assert.match(previewText, /TOTP 포함/);
  assert.match(previewText, /중복 건너뜀/);
  assert.match(previewText, /한도 초과\(32개\)/);

  // Phase 2: commit
  const outcome = await ctrl.commitImport({ isTrusted: true });
  assert.deepEqual(outcome, {
    imported: 1,
    totpImported: 1,
    skippedDuplicates: 1,
    invalid: 0,
    overLimit: 1,
  });
  assert.equal(ctrl.getStagedPreview(), null);
  assert.deepEqual(calls, [
    { action: 'preview_import', format: 'onepassword_csv' },
    { action: 'commit_import', import_token: 'imp_0123456789abcdef0123456789abcdef' },
  ]);
  assert.match(statusEl.textContent, /항목 1개\(TOTP 1개 포함\)를 가져왔습니다/);
  assert.match(statusEl.textContent, /평문 내보내기 파일\(\.csv\/\.json\)을 즉시 영구 삭제/);
  assert.equal(
    portability.IMPORT_REASON_LABELS.encrypted_item,
    '보안상 암호화된 항목은 원본 브라우저의 공식 내보내기 기능을 이용해 주세요.'
  );
});

test('clearing the vault view invalidates an import preview still waiting for the native picker', async () => {
  const doc = makeRichDoc();
  const win = { navigator: { userActivation: { isActive: true } } };
  const container = doc.createElement('div');
  const status = doc.createElement('p');
  const calls = [];
  let reply;
  const controller = portability.createVaultPortabilityController({
    doc, win, importPreviewContainer: container, statusElement: status,
    vaultRequest: (payload) => {
      calls.push(payload);
      return new Promise((resolve) => { reply = resolve; });
    },
  });
  const trusted = { isTrusted: true };
  const preview = controller.previewImport('browser_csv', trusted);
  controller.clearView();
  reply({ ok: true, preview: {
    importToken: 'imp_0123456789abcdef0123456789abcdef',
    format: 'browser_csv',
    summary: { total: 1, ready: 1, duplicate: 0, invalid: 0, overLimit: 0 },
    rows: [{ index: 0, name: 'stale-entry', origin: null, usernameLabel: null, hasTotp: false, status: 'ready', reasonCode: null }],
  } });
  assert.equal(await preview, null);
  assert.equal(controller.getStagedPreview(), null);
  assert.doesNotMatch(collectText(container), /stale-entry/);
  assert.equal(await controller.commitImport(trusted), null);
  assert.deepEqual(calls, [{ action: 'preview_import', format: 'browser_csv' }]);
});

test('origin binding validates HTTPS/loopback and rejects insecure HTTP or BiDi characters', async () => {
  const doc = makeRichDoc();
  const originsEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    originsContainer: originsEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      return {
        ok: true,
        bindings: {
          Bank: { origin: 'https://bank.example', usernameLabel: 'alice@bank.example' },
        },
      };
    },
  });

  // Insecure non-loopback HTTP rejected client-side
  assert.equal(
    await ctrl.bindOrigin('Bank', 'http://bank.example/login', 'alice', { isTrusted: true }),
    null
  );
  // BiDi override in username label rejected client-side
  assert.equal(
    await ctrl.bindOrigin('Bank', 'https://bank.example/login', 'alice\u202Ebob', { isTrusted: true }),
    null
  );
  assert.equal(calls.length, 0);

  // Valid HTTPS origin canonicalized & bound
  const bindings = await ctrl.bindOrigin(
    'Bank',
    'https://bank.example:443/signin',
    'alice@bank.example',
    { isTrusted: true }
  );
  assert.ok(bindings);
  assert.deepEqual(calls, [
    {
      action: 'bind_origin',
      name: 'Bank',
      origin: 'https://bank.example',
      username_label: 'alice@bank.example',
    },
  ]);
  assert.match(collectText(originsEl), /https:\/\/bank\.example/);
  assert.match(collectText(originsEl), /alice@bank\.example/);
});

test('active host autofill displays locked-vault refusal and handles trusted fill success', async () => {
  const doc = makeRichDoc();
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  let nextReply;

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      return nextReply;
    },
  });

  // 1. Locked vault refusal
  nextReply = {
    ok: true,
    filled: false,
    decision: 'deny_origin_mismatch',
    rejectReason: 'vault_locked',
    vaultLocked: true,
  };
  const lockedOut = await ctrl.fillFocusedField(
    { entryName: 'Bank', savedOrigin: 'https://bank.example/login', fieldType: 'password' },
    { isTrusted: true }
  );
  assert.equal(lockedOut.filled, false);
  assert.equal(lockedOut.vaultLocked, true);
  assert.match(statusEl.textContent, /Vault가 잠겨 있습니다/);
  assert.equal(statusEl.getAttribute('data-state'), 'error');

  // 2. TOCTOU frame change refusal
  nextReply = {
    ok: true,
    filled: false,
    decision: 'deny_cross_origin_ancestor',
    rejectReason: 'toctou_frame_changed',
    vaultLocked: false,
  };
  const toctouOut = await ctrl.fillFocusedField(
    { entryName: 'Bank', savedOrigin: 'https://bank.example', fieldType: 'totp_code', tabId: 7 },
    { isTrusted: true }
  );
  assert.equal(toctouOut.filled, false);
  assert.match(statusEl.textContent, /포커스 대상이 변경되어 안전하게 중단/);

  // 3. Success path
  nextReply = {
    ok: true,
    filled: true,
    decision: 'allow',
    rejectReason: null,
    vaultLocked: false,
  };
  const okOut = await ctrl.fillFocusedField(
    { entryName: 'Bank', savedOrigin: 'https://bank.example', fieldType: 'username' },
    { isTrusted: true }
  );
  assert.equal(okOut.filled, true);
  assert.match(statusEl.textContent, /현재 탭 입력란에 안전하게 채웠습니다/);
  assert.equal(statusEl.getAttribute('data-state'), 'info');
  assert.equal(calls.length, 3);
  assert.deepEqual(calls[1], {
    action: 'fill_focused_field',
    entry_name: 'Bank',
    saved_origin: 'https://bank.example',
    field_type: 'totp_code',
    tab_id: 7,
  });
});

test('mounts interactive portability controls, origin fill/unbind handlers, and payment policy actions', async () => {
  const doc = makeRichDoc();
  const controlsEl = doc.createElement('div');
  const originsEl = doc.createElement('div');
  const paymentEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const vaultCalls = [];
  const payCalls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    controlsContainer: controlsEl,
    originsContainer: originsEl,
    paymentPolicyContainer: paymentEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      vaultCalls.push(payload);
      if (payload.action === 'list_origins' || payload.action === 'bind_origin') {
        return {
          ok: true,
          bindings: {
            Bank: { origin: 'https://bank.example', usernameLabel: 'alice@bank.example' },
          },
        };
      }
      if (payload.action === 'unbind_origin') {
        return { ok: true, bindings: {} };
      }
      return { ok: true };
    },
    paymentPolicyRequest: async (payload) => {
      payCalls.push(payload);
      if (payload.action === 'list') {
        return { ok: true, cards: [], ledgerCount: 1, maxLedgerEntries: 512 };
      }
      if (payload.action === 'verify_ledger') {
        return { ok: true, chainValid: true, ledgerEntries: 1 };
      }
      if (payload.action === 'reset_ledger') {
        return { ok: true, checkpointSeq: 1 };
      }
      return { ok: true };
    },
  });

  // Mounted controls render Audit button & import format selector
  assert.match(collectText(controlsEl), /비밀번호 보안 점검 실행/);
  assert.match(collectText(controlsEl), /가져오기 파일 미리보기/);

  // refreshOrigins renders fill & unbind action buttons via handlers
  await ctrl.refreshOrigins();
  const originText = collectText(originsEl);
  assert.match(originText, /아이디 채우기/);
  assert.match(originText, /현재 탭 입력란에 안전하게 채우기/);
  assert.match(originText, /연결 해제/);

  // Payment policy controller methods
  await ctrl.refreshPaymentPolicy();
  assert.match(collectText(paymentEl), /결제 카드와 사용 한도/);
  const verified = await ctrl.verifyPaymentLedger({ isTrusted: true });
  assert.equal(verified.chainValid, true);
  const rotated = await ctrl.resetPaymentLedger({ isTrusted: true });
  assert.equal(rotated.checkpointSeq, 1);
  assert.deepEqual(
    payCalls.map((c) => c.action),
    ['list', 'verify_ledger', 'reset_ledger', 'list']
  );

  ctrl.clearView();
  assert.equal(originsEl.children.length, 0);
  assert.equal(paymentEl.children.length, 0);
});

test('passphrase generation, idle timeout selection, and backup header inspection enforce trusted activation and zero plaintext', async () => {
  const doc = makeRichDoc();
  const controlsEl = doc.createElement('div');
  const headerEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    controlsContainer: controlsEl,
    backupHeaderContainer: headerEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'generate_passphrase') {
        return {
          ok: true,
          names: ['WorkVPN'],
          totpNames: [],
          cancelled: false,
          wordCount: payload.options.word_count,
          entropyBits: 63,
          plaintext: 'MUST-NEVER-BE-RETURNED',
        };
      }
      if (payload.action === 'set_auto_lock_timeout') {
        return {
          ok: true,
          lock: { state: 'unlocked', idleTimeoutSecs: payload.idle_secs },
        };
      }
      if (payload.action === 'inspect_backup_header') {
        return {
          ok: true,
          cancelled: false,
          header: {
            formatVersion: 3,
            fileBytes: 512,
            includesOrigins: true,
            supportsTotp: true,
            salt: 'SECRET-SALT-MUST-BE-STRIPPED',
            nonce: 'SECRET-NONCE-MUST-BE-STRIPPED',
          },
        };
      }
      return { ok: true };
    },
  });

  // Mounted controls include v1.2.0 controls
  const controlsText = collectText(controlsEl);
  assert.match(controlsText, /암호구 생성 및 저장/);
  assert.match(controlsText, /자동 잠금 시간 적용/);
  assert.match(controlsText, /백업 파일 정보 확인/);

  // Untrusted events are blocked before calling host
  assert.equal(await ctrl.generatePassphrase('WorkVPN', { word_count: 6 }, { isTrusted: false }), null);
  assert.equal(await ctrl.setAutoLockTimeout(600, { isTrusted: false }), null);
  assert.equal(await ctrl.inspectBackupHeader({ isTrusted: false }), null);
  assert.equal(calls.length, 0);

  // Client-side validation rejects invalid passphrase options and out-of-range idle timeouts
  assert.equal(await ctrl.generatePassphrase('WorkVPN', { word_count: 3 }, { isTrusted: true }), null);
  assert.equal(await ctrl.generatePassphrase('WorkVPN', { word_count: 9 }, { isTrusted: true }), null);
  assert.equal(await ctrl.generatePassphrase('WorkVPN', { separator: '/' }, { isTrusted: true }), null);
  assert.equal(await ctrl.setAutoLockTimeout(299, { isTrusted: true }), null);
  assert.equal(await ctrl.setAutoLockTimeout(3601, { isTrusted: true }), null);
  assert.equal(await ctrl.setAutoLockTimeout(600.5, { isTrusted: true }), null);
  assert.equal(calls.length, 0);

  // Valid passphrase generation sends exact payload and strips any unexpected plaintext
  const passOut = await ctrl.generatePassphrase(
    'WorkVPN',
    { word_count: 6, separator: '_', capitalize: true, include_number: true },
    { isTrusted: true }
  );
  assert.deepEqual(passOut, { name: 'WorkVPN', wordCount: 6, entropyBits: 63 });
  assert.equal('plaintext' in passOut, false);
  assert.match(statusEl.textContent, /WorkVPN/);
  assert.match(statusEl.textContent, /6단어/);

  // Valid idle auto-lock timeout update (300..=3600s)
  const idleOut = await ctrl.setAutoLockTimeout(600, { isTrusted: true });
  assert.equal(idleOut.idleTimeoutSecs, 600);
  assert.match(statusEl.textContent, /10분\(600초\)/);

  // Valid v3 backup header inspection renders metadata cleanly and strips secret fields
  const headerOut = await ctrl.inspectBackupHeader({ isTrusted: true });
  assert.deepEqual(headerOut, {
    formatVersion: 3,
    fileBytes: 512,
    includesOrigins: true,
    supportsTotp: true,
  });
  const headerText = collectText(headerEl);
  assert.match(headerText, /백업 포맷 v3/);
  assert.match(headerText, /512바이트/);
  assert.match(headerText, /TOTP 지원/);
  assert.match(headerText, /오리진 연결 포함/);
  assert.doesNotMatch(headerText, /SECRET-SALT/);
  assert.doesNotMatch(headerText, /SECRET-NONCE/);

  assert.deepEqual(calls, [
    {
      action: 'generate_passphrase',
      name: 'WorkVPN',
      options: { word_count: 6, separator: '_', capitalize: true, include_number: true },
    },
    { action: 'set_auto_lock_timeout', idle_secs: 600 },
    { action: 'inspect_backup_header' },
  ]);

  ctrl.clearView();
  assert.equal(headerEl.children.length, 0);
});

test('mounted v1.2.0 controls expose accessible labels and sync idle timeout with lock snapshots', () => {
  const doc = makeRichDoc();
  const controlsEl = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    controlsContainer: controlsEl,
    initialIdleTimeoutSecs: 900,
    vaultRequest: async () => ({ ok: true }),
  });

  function findById(node, id) {
    if (node.getAttribute?.('id') === id) return node;
    for (const child of node.children || []) {
      const hit = findById(child, id);
      if (hit) return hit;
    }
    return null;
  }

  const capInput = findById(controlsEl, 'vault-passphrase-cap');
  const numInput = findById(controlsEl, 'vault-passphrase-num');
  const idleSel = findById(controlsEl, 'vault-auto-lock-timeout');
  assert.ok(capInput?.getAttribute('aria-label'));
  assert.ok(capInput?.getAttribute('title'));
  assert.ok(numInput?.getAttribute('aria-label'));
  assert.ok(numInput?.getAttribute('title'));
  assert.equal(idleSel?.value, '900');

  ctrl.syncLockState({ idleTimeoutSecs: 1200 });
  assert.equal(idleSel?.value, '1200');
});

test('v1.3.0 Windows Hello toggle, locked unlock_windows_hello dispatch, and trusted activation gates', async () => {
  const doc = makeRichDoc();
  const helloEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    helloContainer: helloEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'configure_windows_hello') {
        return {
          ok: true,
          lock: {
            state: 'unlocked',
            hasMasterPassword: true,
            hasWindowsHello: payload.enabled,
            windowsHelloAvailable: true,
            hasRecoveryKey: true,
            remainingIdleSecs: 1800,
            backoffRemainingSecs: 0,
            failedAttempts: 0,
          },
        };
      }
      if (payload.action === 'unlock_windows_hello') {
        return {
          ok: true,
          cancelled: false,
          lock: {
            state: 'unlocked',
            hasMasterPassword: true,
            hasWindowsHello: true,
            windowsHelloAvailable: true,
            hasRecoveryKey: true,
            remainingIdleSecs: 1800,
            backoffRemainingSecs: 0,
            failedAttempts: 0,
          },
        };
      }
      return { ok: true };
    },
  });

  // Sync unlocked + available state -> renders Windows Hello activation button
  ctrl.syncLockState({
    state: 'unlocked',
    hasWindowsHello: false,
    windowsHelloAvailable: true,
  });
  assert.match(collectText(helloEl), /Windows Hello 잠금 해제가 꺼져 있습니다/);
  assert.match(collectText(helloEl), /Windows Hello 켜기/);

  // Untrusted event blocked
  assert.equal(await ctrl.configureWindowsHello(true, { isTrusted: false }), null);
  assert.equal(await ctrl.unlockWindowsHello({ isTrusted: false }), null);
  assert.equal(calls.length, 0);

  // Trusted toggle enables Windows Hello
  const enabledRes = await ctrl.configureWindowsHello(true, { isTrusted: true });
  assert.equal(enabledRes.hasWindowsHello, true);
  assert.match(collectText(helloEl), /Windows Hello 지문·PIN 잠금 해제가 켜져 있습니다/);
  assert.match(collectText(helloEl), /Windows Hello 끄기/);

  // Locked state with hasWindowsHello: true renders unlock trigger and dispatches unlock_windows_hello
  ctrl.syncLockState({
    state: 'locked',
    hasWindowsHello: true,
    windowsHelloAvailable: true,
  });
  assert.match(collectText(helloEl), /Windows Hello로 열기/);
  const unlockedRes = await ctrl.unlockWindowsHello({ isTrusted: true });
  assert.equal(unlockedRes.cancelled, false);
  assert.equal(unlockedRes.lock.state, 'unlocked');

  assert.deepEqual(calls, [
    { action: 'configure_windows_hello', enabled: true },
    { action: 'unlock_windows_hello' },
  ]);

  // Verify vault.js locked screen unlock_windows_hello button visibility & dispatch
  const vaultJs = require('../../cef-host/extension/vault.js');
  const vaultHtml = fs.readFileSync(
    path.join(__dirname, '..', '..', 'cef-host', 'extension', 'vault.html'),
    'utf8'
  );
  assert.match(vaultHtml, /id="vault-unlock-windows-hello"/);
  const vDoc = makeRichDoc();
  const baseCreate = vDoc.createElement;
  vDoc.createElement = (tag) =>
    Object.assign(baseCreate(tag), {
      classList: { toggle() {} },
      querySelectorAll(selector) {
        const tags = selector.split(',').map((item) => item.trim().toUpperCase());
        return D.all(this, (node) => tags.includes(node.tagName));
      },
    });
  const nodes = new Map(
    Array.from(vaultHtml.matchAll(/<(\w+)\b[^>]*\bid="([\w-]+)"/g), ([, tag, id]) => [
      id,
      Object.assign(vDoc.createElement(tag), { id }),
    ])
  );
  vDoc.getElementById = (id) => nodes.get(id);
  const form = vDoc.getElementById('vault-add');
  form.append(
    vDoc.getElementById('vault-name'),
    vDoc.getElementById('vault-generate'),
    vDoc.getElementById('vault-add-totp')
  );
  const vCalls = [];
  let vLock = {
    state: 'locked',
    hasMasterPassword: true,
    hasWindowsHello: true,
    windowsHelloAvailable: true,
    hasRecoveryKey: true,
    remainingIdleSecs: null,
    backoffRemainingSecs: 0,
    failedAttempts: 0,
  };
  const vWin = Object.assign(D.fakeWin(), {
    document: vDoc,
    chrome: D.fakeChrome(),
    Date: { now: () => 1_800_000_010_000 },
    navigator: { userActivation: { isActive: true } },
    naruApi: async (_m, _u, body) => {
      vCalls.push(body);
      if (body.action === 'lock_status') return { json: { ok: true, lock: vLock } };
      if (body.action === 'unlock_windows_hello') {
        vLock = { ...vLock, state: 'unlocked', remainingIdleSecs: 1800 };
        return { json: { ok: true, cancelled: false, lock: vLock } };
      }
      if (body.action === 'list') return { json: { ok: true, names: [], totpNames: [], cancelled: false } };
      return { json: { ok: true } };
    },
  });
  vWin.top = vWin;
  vaultJs.start(vWin);
  await new Promise((r) => setImmediate(r));
  const helloBtn = vDoc.getElementById('vault-unlock-windows-hello');
  assert.equal(helloBtn.hidden, false);
  await helloBtn.fire('click', { isTrusted: false });
  assert.deepEqual(vCalls, [{ action: 'lock_status' }]);
  await helloBtn.fire('click', { isTrusted: true });
  assert.deepEqual(vCalls, [
    { action: 'lock_status' },
    { action: 'unlock_windows_hello' },
    { action: 'list' },
  ]);
});

test('v1.3.0 per-TOTP-entry direct autofill button enforces Zero-Plaintext-JS', async () => {
  const doc = makeRichDoc();
  const originsEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    originsContainer: originsEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list_origins') {
        return {
          ok: true,
          bindings: {
            'GitHub (TOTP)': { origin: 'https://github.com', usernameLabel: 'octocat' },
          },
        };
      }
      if (payload.action === 'fill_focused_field') {
        return {
          ok: true,
          filled: true,
          decision: 'allow',
          rejectReason: null,
          vaultLocked: false,
          totpCode: '999888', // Must NEVER leak into returned object or DOM
        };
      }
      return { ok: true };
    },
  });

  await ctrl.refreshOrigins();
  const totpButtons = D.all(
    originsEl,
    (node) => node.getAttribute?.('data-action') === 'fill-focused-totp'
  );
  assert.equal(totpButtons.length, 1);

  // Untrusted click ignored
  await totpButtons[0].fire('click', { isTrusted: false });
  assert.equal(calls.length, 1);

  // Trusted click dispatches fill_focused_field with field_type: totp_code
  await totpButtons[0].fire('click', { isTrusted: true });
  assert.deepEqual(calls[1], {
    action: 'fill_focused_field',
    entry_name: 'GitHub (TOTP)',
    saved_origin: 'https://github.com',
    field_type: 'totp_code',
  });
  assert.match(statusEl.textContent, /현재 탭 입력란에 안전하게 채웠습니다/);
  assert.doesNotMatch(statusEl.textContent, /999888/);
  assert.doesNotMatch(collectText(originsEl), /999888/);

  // Convenience fillFocusedTotpByName also enforces Zero-Plaintext-JS
  const out = await ctrl.fillFocusedTotpByName('GitHub (TOTP)', { isTrusted: true });
  assert.equal(out.filled, true);
  assert.equal('totpCode' in out, false);
});

test('v1.3.0 Passkey metadata CRUD validates HTTPS + RP ID, strips private keys, and renders truncated fingerprints', async () => {
  const doc = makeRichDoc();
  const passkeysEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  let stored = [
    {
      id: '11111111-2222-4333-8444-555555555555',
      rp_id: 'example.com',
      origin: 'https://login.example.com',
      credential_id_b64url: 'AbCdEfGhIjKlMnOpQrStUvWxYz012345',
      user_display_name: 'Alice',
      created_at_unix: 1_730_000_000,
      private_key: 'MUST-BE-STRIPPED-PRIVATE-KEY',
    },
  ];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    passkeysContainer: passkeysEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list_passkeys') {
        return { ok: true, passkeys: stored };
      }
      if (payload.action === 'register_passkey_meta') {
        const entry = {
          id: 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee',
          rp_id: payload.rp_id,
          origin: payload.origin,
          credential_id_b64url: payload.credential_id_b64url,
          user_display_name: payload.user_display_name,
          created_at_unix: 1_730_000_123,
        };
        stored = [...stored, entry];
        return { ok: true, passkey: entry, passkeys: stored };
      }
      if (payload.action === 'delete_passkey_meta') {
        stored = stored.filter((e) => e.id !== payload.id);
        return { ok: true, deleted: true, passkeys: stored };
      }
      return { ok: true };
    },
  });

  const listed = await ctrl.refreshPasskeys();
  assert.equal(listed.length, 1);
  assert.equal('private_key' in listed[0], false);
  const initialText = collectText(passkeysEl);
  assert.match(initialText, /example\.com/);
  assert.match(initialText, /AbCdEfGh…2345/);
  assert.doesNotMatch(initialText, /MUST-BE-STRIPPED-PRIVATE-KEY/);

  // Client-side pre-checks reject HTTP origin, mismatched RP ID, and untrusted click
  assert.equal(
    await ctrl.registerPasskeyMeta(
      {
        rp_id: 'github.com',
        origin: 'http://github.com',
        credential_id_b64url: '0123456789abcdef012345',
        user_display_name: 'octocat',
      },
      { isTrusted: true }
    ),
    null
  );
  assert.equal(
    await ctrl.registerPasskeyMeta(
      {
        rp_id: 'github.com',
        origin: 'https://evil.example.org',
        credential_id_b64url: '0123456789abcdef012345',
        user_display_name: 'octocat',
      },
      { isTrusted: true }
    ),
    null
  );
  assert.equal(
    await ctrl.registerPasskeyMeta(
      {
        rp_id: 'github.com',
        origin: 'https://auth.github.com',
        credential_id_b64url: '0123456789abcdef012345',
        user_display_name: 'octocat',
      },
      { isTrusted: false }
    ),
    null
  );
  assert.equal(calls.length, 1);

  // Valid register strips any extra private_key field before sending to host
  const afterAdd = await ctrl.registerPasskeyMeta(
    {
      rp_id: 'github.com',
      origin: 'https://auth.github.com/passkey',
      credential_id_b64url: '0123456789abcdef012345',
      user_display_name: 'octocat',
      private_key: 'NEVER-SEND-PRIVATE-KEY',
    },
    { isTrusted: true }
  );
  assert.equal(afterAdd.length, 2);
  assert.deepEqual(calls[1], {
    action: 'register_passkey_meta',
    rp_id: 'github.com',
    origin: 'https://auth.github.com',
    credential_id_b64url: '0123456789abcdef012345',
    user_display_name: 'octocat',
  });
  assert.equal('private_key' in calls[1], false);

  // Delete metadata entry
  assert.equal(await ctrl.deletePasskeyMeta('aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', { isTrusted: false }), null);
  const afterDel = await ctrl.deletePasskeyMeta('aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee', { isTrusted: true });
  assert.equal(afterDel.length, 1);
  assert.deepEqual(calls[2], {
    action: 'delete_passkey_meta',
    id: 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee',
  });
});

test('v1.3.0 E2EE Vault Sync export renders opaque envelope JSON (zero plaintext) and import displays merge counts', async () => {
  const doc = makeRichDoc();
  const originsEl = doc.createElement('div');
  const syncEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const sampleEnvelope = {
    magic_b64: 'TkFSVVZZTkMB',
    account_id: 'acct-main',
    object_id: 'vault-primary',
    version: 3,
    salt_b64: 'c2FsdF8zMl9ieXRlc19leGFtcGxlX29wYXF1ZQ==',
    nonce_b64: 'bm9uY2VfMTJfYnl0ZXM=',
    ciphertext_b64: 'Y2lwaGVydGV4dF9vcGFxdWVfdGFn',
  };

  let refreshedOrigins = false;
  let refreshedPasskeys = false;
  let vaultChangedCount = 0;
  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    originsContainer: originsEl,
    syncContainer: syncEl,
    statusElement: statusEl,
    onVaultChanged: () => {
      vaultChangedCount += 1;
    },
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list_origins') {
        refreshedOrigins = true;
        return { ok: true, bindings: {} };
      }
      if (payload.action === 'list_passkeys') {
        refreshedPasskeys = true;
        return { ok: true, passkeys: [] };
      }
      if (payload.action === 'export_sync_envelope') {
        return {
          ok: true,
          envelope: {
            ...sampleEnvelope,
            plaintextEntries: [{ name: 'Bank', password: 'SECRET-MUST-BE-STRIPPED' }],
          },
        };
      }
      if (payload.action === 'import_sync_envelope') {
        return {
          ok: true,
          added: 2,
          updated: 1,
          conflictsPreserved: 1,
          tombstonesApplied: 3,
          version: 4,
        };
      }
      return { ok: true };
    },
  });

  // Untrusted blocked
  assert.equal(await ctrl.exportSyncEnvelope({ accountId: 'acct-main', objectId: 'vault-primary' }, { isTrusted: false }), null);
  assert.equal(
    await ctrl.importSyncEnvelope(
      { accountId: 'acct-main', objectId: 'vault-primary', envelopeJson: JSON.stringify(sampleEnvelope) },
      { isTrusted: false }
    ),
    null
  );
  assert.equal(calls.length, 0);

  // Export opaque envelope -> strips unexpected plaintext fields
  const exported = await ctrl.exportSyncEnvelope(
    { accountId: 'acct-main', objectId: 'vault-primary' },
    { isTrusted: true }
  );
  assert.deepEqual(exported.envelope, sampleEnvelope);
  assert.equal('plaintextEntries' in exported.envelope, false);
  const afterExportText = collectText(syncEl);
  assert.match(afterExportText, /TkFSVVZZTkMB/);
  assert.match(afterExportText, /v3/);
  assert.doesNotMatch(afterExportText, /SECRET-MUST-BE-STRIPPED/);

  // Malformed JSON rejected client-side before calling host
  assert.equal(
    await ctrl.importSyncEnvelope(
      { accountId: 'acct-main', objectId: 'vault-primary', envelopeJson: '{not-valid-json' },
      { isTrusted: true }
    ),
    null
  );
  assert.equal(calls.length, 1);

  // Import opaque envelope -> displays added, updated, conflictsPreserved, tombstonesApplied
  const imported = await ctrl.importSyncEnvelope(
    {
      accountId: 'acct-main',
      objectId: 'vault-primary',
      minVersion: 3,
      envelopeJson: exported.json,
    },
    { isTrusted: true }
  );
  assert.deepEqual(imported, {
    added: 2,
    updated: 1,
    conflictsPreserved: 1,
    tombstonesApplied: 3,
    version: 4,
  });
  const afterImportText = collectText(syncEl);
  assert.match(afterImportText, /추가 2건/);
  assert.match(afterImportText, /갱신 1건/);
  assert.match(afterImportText, /충돌 보존 1건/);
  assert.match(afterImportText, /삭제 반영 3건/);
  assert.match(afterImportText, /v4/);

  assert.deepEqual(calls.slice(0, 2), [
    { action: 'export_sync_envelope', account_id: 'acct-main', object_id: 'vault-primary' },
    {
      action: 'import_sync_envelope',
      account_id: 'acct-main',
      object_id: 'vault-primary',
      min_version: 3,
      envelope: sampleEnvelope,
    },
  ]);
  await new Promise((r) => setImmediate(r));
  assert.equal(refreshedOrigins, true);
  assert.equal(refreshedPasskeys, true);
  assert.equal(vaultChangedCount, 1);

  ctrl.clearView();
  assert.equal(syncEl.children.length, 0);
});


test('v1.4.0 Windows Hello WebAuthn status, make_credential, get_assertion, and trusted activation gates', async () => {
  const doc = makeRichDoc();
  const passkeysEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    passkeysContainer: passkeysEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'webauthn_status') {
        return { ok: true, available: true, apiVersion: 6 };
      }
      if (payload.action === 'webauthn_make_credential') {
        return {
          ok: true,
          result: { credential_id_b64url: 'cred_winhello_0123456789' },
          passkey: {
            id: '11111111-2222-4333-8444-555555555555',
            rp_id: 'example.com',
            origin: 'https://login.example.com',
            credential_id_b64url: 'cred_winhello_0123456789',
            user_display_name: 'Alice',
            created_at_unix: 1795500000,
          },
        };
      }
      if (payload.action === 'webauthn_get_assertion') {
        return {
          ok: true,
          result: { credential_id_b64url: 'cred_winhello_0123456789' },
        };
      }
      return { ok: true };
    },
  });

  const waStatus = await ctrl.refreshWebAuthnStatus();
  assert.deepEqual(waStatus, { loaded: true, available: true, apiVersion: 6 });
  assert.match(collectText(passkeysEl), /이 PC에서 Windows Hello 패스키를 사용할 수 있습니다/);

  // Untrusted activation is blocked synchronously
  assert.equal(
    await ctrl.webauthnMakeCredential(
      {
        rp_id: 'example.com',
        rp_name: 'Example',
        origin: 'https://login.example.com',
        challenge_b64url: '0123456789abcdef',
        user_id_b64url: 'dXNlci0x',
        user_name: 'alice@example.com',
        user_display_name: 'Alice',
      },
      { isTrusted: false }
    ),
    null
  );
  assert.equal(calls.length, 1);

  const mk = await ctrl.webauthnMakeCredential(
    {
      rp_id: 'example.com',
      rp_name: 'Example',
      origin: 'https://login.example.com/auth',
      challenge_b64url: '0123456789abcdef',
      user_id_b64url: 'dXNlci0x',
      user_name: 'alice@example.com',
      user_display_name: 'Alice',
    },
    { isTrusted: true }
  );
  assert.equal(mk.passkeys.length, 1);
  assert.equal(calls[1].action, 'webauthn_make_credential');
  assert.equal(calls[1].origin, 'https://login.example.com');

  const assertion = await ctrl.webauthnGetAssertion(
    {
      rp_id: 'example.com',
      origin: 'https://login.example.com',
      challenge_b64url: 'fedcba9876543210',
    },
    { isTrusted: true }
  );
  assert.equal(assertion.result.credential_id_b64url, 'cred_winhello_0123456789');
  assert.equal(calls[2].action, 'webauthn_get_assertion');
});

test('v1.4.0 Server E2EE Vault Sync status, sync_vault_now, sync_vault_pull, and UI refresh', async () => {
  const doc = makeRichDoc();
  const originsEl = doc.createElement('div');
  const syncEl = doc.createElement('div');
  const identityEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  let vaultChangedCount = 0;

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    originsContainer: originsEl,
    syncContainer: syncEl,
    identityContainer: identityEl,
    statusElement: statusEl,
    onVaultChanged: () => {
      vaultChangedCount += 1;
    },
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'sync_vault_status') {
        return {
          ok: true,
          objectId: 'default',
          enrolled: true,
          masterLockEnabled: true,
          accountId: 'acct-sync',
          endpoint: 'https://127.0.0.1:4443',
          lastVersion: 5,
        };
      }
      if (payload.action === 'sync_vault_now') {
        return {
          ok: true,
          objectId: 'default',
          version: 6,
          added: 1,
          updated: 2,
          conflictsPreserved: 1,
          tombstonesApplied: 0,
        };
      }
      if (payload.action === 'sync_vault_pull') {
        return {
          ok: true,
          objectId: 'default',
          exists: false,
          changed: false,
          version: 6,
        };
      }
      if (payload.action === 'list_origins') return { ok: true, bindings: {} };
      if (payload.action === 'identity_list') return { ok: true, profiles: [] };
      if (payload.action === 'card_secret_status') return { ok: true, hasCardSecret: false, cardId: null, last4: null };
      return { ok: true };
    },
  });

  const ss = await ctrl.refreshServerSyncStatus();
  assert.equal(ss.enrolled, true);
  assert.equal(ss.lastVersion, 5);
  assert.match(collectText(syncEl), /acct-sync/);

  assert.equal(await ctrl.syncVaultNow({ isTrusted: false }), null);
  const nowRes = await ctrl.syncVaultNow({ isTrusted: true });
  assert.equal(nowRes.version, 6);
  assert.equal(nowRes.conflictsPreserved, 1);
  assert.equal(vaultChangedCount, 1);
  assert.match(collectText(syncEl), /서버 동기화\(v6\)/);

  const pullEmpty = await ctrl.syncVaultPull({ isTrusted: true });
  assert.equal(pullEmpty.exists, false);
  assert.match(collectText(syncEl), /아직 저장된 E2EE Vault 봉투가 없습니다/);
});

test('v1.4.0 Encrypted Identity masked summaries, autofill triggers, 1-Card native secret vault (zero PAN input), and clearView wipe', async () => {
  const doc = makeRichDoc();
  const identityEl = doc.createElement('div');
  const paymentEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  let paymentCards = [
    {
      card_id: 'primary',
      label: '생활비 카드',
      last4: '4242',
      currency: 'KRW',
      per_tx_limit_minor: 100000,
      monthly_limit_minor: 500000,
      allowed_merchants: ['https://pay.example.com'],
    },
  ];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    identityContainer: identityEl,
    paymentPolicyContainer: paymentEl,
    statusElement: statusEl,
    paymentPolicyRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list') {
        return { ok: true, cards: paymentCards, ledgerCount: 0, maxLedgerEntries: 512 };
      }
      if (payload.action === 'delete_card') {
        paymentCards = [];
        return { ok: true };
      }
      return { ok: true };
    },
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'identity_list') {
        return {
          ok: true,
          maxProfiles: 8,
          profiles: [
            {
              id: 'id-1',
              label: '집',
              maskedName: '홍*동',
              maskedEmail: 'h***@example.com',
              maskedPhone: '***-5678',
              hasAddress: true,
              hasPostalCode: true,
              hasCountry: true,
              updatedAtUnix: 1795500000,
              full_name: 'SECRET-PLAINTEXT-MUST-STRIP',
            },
          ],
        };
      }
      if (payload.action === 'identity_upsert') {
        return {
          ok: true,
          profiles: [
            {
              id: 'id-1',
              label: payload.profile.label,
              maskedName: '김*수',
              maskedEmail: 'k***@example.com',
              maskedPhone: '***-0000',
              hasAddress: true,
              hasPostalCode: true,
              hasCountry: true,
              updatedAtUnix: 1795500010,
            },
          ],
        };
      }
      if (payload.action === 'identity_delete') {
        return { ok: true, deleted: true, profiles: [] };
      }
      if (payload.action === 'card_secret_status') {
        return { ok: true, hasCardSecret: false, cardId: null, last4: null };
      }
      if (payload.action === 'card_secret_enroll_prompt') {
        return { ok: true, cancelled: false, hasCardSecret: true, cardId: payload.card_id, last4: '4242' };
      }
      if (payload.action === 'card_secret_delete') {
        return { ok: true, deleted: true };
      }
      if (payload.action === 'fill_focused_field') {
        return { ok: true, filled: true, decision: 'allow', vaultLocked: false };
      }
      return { ok: true };
    },
  });

  await ctrl.refreshIdentities();
  assert.match(collectText(identityEl), /홍\*동/);
  assert.doesNotMatch(collectText(identityEl), /SECRET-PLAINTEXT-MUST-STRIP/);

  const fillIdentity = await ctrl.fillFocusedField(
    { entryName: 'id-1', savedOrigin: 'https://shop.example.com', fieldType: 'identity_email' },
    { isTrusted: true }
  );
  assert.equal(fillIdentity.filled, true);

  await ctrl.refreshPaymentPolicy();
  await ctrl.refreshCardSecretStatus();
  const enrollRes = await ctrl.enrollCardSecretPrompt('primary', { isTrusted: true });
  assert.equal(enrollRes.hasCardSecret, true);
  assert.match(collectText(paymentEl), /카드 번호가 안전하게 등록됨 \(끝자리 4242\)/);

  // Confirm ZERO PAN / CVV / CVC input fields exist anywhere in rendered Payment DOM
  const checkNoPanInputs = (root) => {
    for (const child of root.children || []) {
      const attrs = child.attributes || {};
      const joined = `${attrs.id || ''} ${attrs.name || ''} ${attrs.placeholder || ''}`.toLowerCase();
      assert.equal(/\b(cvv|cvc|card_pan|cardnumber)\b/.test(joined), false);
      checkNoPanInputs(child);
    }
  };
  checkNoPanInputs(paymentEl);

  const fillCard = await ctrl.fillFocusedField(
    { entryName: 'primary', savedOrigin: 'https://pay.example.com', fieldType: 'card_number' },
    { isTrusted: true }
  );
  assert.equal(fillCard.filled, true);

  await ctrl.deletePaymentCard('primary', { isTrusted: true });
  assert.doesNotMatch(collectText(paymentEl), /카드 번호가 안전하게 등록됨/);

  await ctrl.deleteIdentity('id-1', { isTrusted: true });
  assert.match(collectText(identityEl), /저장된 주소·연락처가 없습니다/);

  ctrl.clearView();
  assert.equal(identityEl.children.length, 0);
  assert.equal(paymentEl.children.length, 0);
});

test('v1.4.0 refreshServerSyncStatus sends explicit object_id and syncVaultNow/Pull await all post-sync refreshes sequentially', async () => {
  const doc = makeRichDoc();
  const originsEl = doc.createElement('div');
  const syncEl = doc.createElement('div');
  const identityEl = doc.createElement('div');
  const paymentEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  const completedRefreshes = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    originsContainer: originsEl,
    syncContainer: syncEl,
    identityContainer: identityEl,
    paymentPolicyContainer: paymentEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'sync_vault_status') {
        return {
          ok: true,
          objectId: payload.object_id || 'vault-primary',
          enrolled: true,
          masterLockEnabled: true,
          accountId: 'acct-1',
          endpoint: 'https://127.0.0.1:4443',
          lastVersion: 3,
        };
      }
      if (payload.action === 'sync_vault_now' || payload.action === 'sync_vault_pull') {
        completedRefreshes.length = 0;
        return {
          ok: true,
          objectId: payload.object_id || 'vault-primary',
          version: 4,
          added: 1,
          updated: 0,
          conflictsPreserved: 0,
          tombstonesApplied: 0,
        };
      }
      if (['list_origins', 'list_passkeys', 'identity_list', 'card_secret_status'].includes(payload.action)) {
        await new Promise((r) => setTimeout(r, 2));
        completedRefreshes.push(payload.action);
        if (payload.action === 'list_origins') return { ok: true, bindings: {} };
        if (payload.action === 'identity_list') return { ok: true, profiles: [] };
        if (payload.action === 'card_secret_status') return { ok: true, hasCardSecret: false, cardId: null, last4: null };
        return { ok: true, passkeys: [] };
      }
      return { ok: true };
    },
  });

  const status = await ctrl.refreshServerSyncStatus();
  assert.equal(status.objectId, 'vault-primary');
  assert.equal(calls[0].action, 'sync_vault_status');
  assert.equal(calls[0].object_id, 'vault-primary');

  await ctrl.syncVaultNow({ isTrusted: true });
  assert.deepEqual(completedRefreshes, [
    'list_origins',
    'list_passkeys',
    'identity_list',
    'card_secret_status',
  ]);

  await ctrl.syncVaultPull({ isTrusted: true });
  assert.deepEqual(completedRefreshes, [
    'list_origins',
    'list_passkeys',
    'identity_list',
    'card_secret_status',
  ]);
});

test('Phase C vault UX: sync recovery guidance banner and autofill userReason display', async () => {
  const doc = makeRichDoc();
  const syncEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    syncContainer: syncEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      if (payload.action === 'sync_vault_status') {
        return {
          ok: true,
          objectId: 'vault-primary',
          enrolled: true,
          masterLockEnabled: true,
          accountId: 'acct-1',
          lastVersion: 5,
          requiresSharedDek: true,
          dekRecoveryGuidance: '다른 기기 복구 키 또는 동일 마스터 비밀번호가 필요합니다.',
        };
      }
      if (payload.action === 'fill_focused_field') {
        return {
          ok: true,
          filled: false,
          decision: 'deny_cross_origin_ancestor',
          rejectReason: 'non_main_frame_unsupported',
          userReason: '다른 출처의 하위 프레임 입력 칸에는 보안을 위해 자동 완성을 지원하지 않습니다.',
          vaultLocked: false,
        };
      }
      return { ok: true };
    },
  });

  const status = await ctrl.refreshServerSyncStatus();
  assert.equal(status.requiresSharedDek, true);
  const banner = D.all(syncEl, (n) => n.getAttribute?.('data-role') === 'vault-sync-recovery-note')[0];
  assert.ok(banner);
  assert.match(banner.textContent, /동일 마스터 비밀번호/);

  const outcome = await ctrl.fillFocusedField(
    { entryName: 'GitHub', savedOrigin: 'https://github.com', fieldType: 'password' },
    { isTrusted: true }
  );
  assert.equal(outcome.filled, false);
  assert.match(statusEl.textContent, /다른 출처의 하위 프레임/);
});

test('multi-device NARUDEK1 transfer, Workspace E2EE sync, and active-tab passkey context fill enforce gates and contracts', async () => {
  const doc = makeRichDoc();
  const syncEl = doc.createElement('div');
  const passkeysEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const sentActions = [];
  let lockSnapshots = 0;

  assert.equal(portability.validateSasCode6('123456').ok, true);
  assert.equal(portability.validateSasCode6('12-34 56').code, '123456');
  assert.equal(portability.validateSasCode6('12ab56').ok, false);

  const sampleEnvelope = {
    magic_b64: 'TkFSVURFSzE=',
    schema_version: 1,
    key_generation_id: 'kg-1234',
    created_at_unix: 1700000000,
    expires_at_unix: 1700000900,
    kdf_iterations: 600000,
    salt_b64: 'c2FsdA==',
    nonce_b64: 'bm9uY2U=',
    ciphertext_b64: 'Y2lwaGVy',
  };
  assert.equal(portability.validateDekTransferEnvelope(JSON.stringify(sampleEnvelope)).ok, true);
  assert.equal(portability.validateDekTransferEnvelope({ ...sampleEnvelope, kdf_iterations: 100 }).ok, false);
  assert.equal(portability.validateWorkspaceSyncResult({ added: 2, updated: 1, conflictsPreserved: 0, version: 4 }).conflictCount, 0);

  let cancelHello = false;
  let tabSupported = true;
  let wsExists = false;

  const ctrl = portability.createVaultPortabilityController({
    win: { navigator: { userActivation: { isActive: true } } },
    doc,
    syncContainer: syncEl,
    passkeysContainer: passkeysEl,
    statusElement: statusEl,
    onLockSnapshot: () => {
      lockSnapshots += 1;
    },
    vaultRequest: async (payload) => {
      sentActions.push(payload.action);
      switch (payload.action) {
        case 'inspect_tab_passkey_context':
          return tabSupported
            ? { ok: true, supported: true, origin: 'https://login.example.com', rpId: 'login.example.com', title: 'Login' }
            : { ok: true, supported: false, reason: '내부 페이지에서는 지원되지 않습니다.' };
        case 'export_dek_transfer':
          if (cancelHello) return { ok: true, cancelled: true };
          return { ok: true, cancelled: false, keyGenerationId: 'kg-1234', sasCode: '654321', envelope: sampleEnvelope };
        case 'import_dek_transfer':
          return {
            ok: true,
            cancelled: false,
            imported: true,
            keyGenerationId: 'kg-1234',
            lock: { initialized: true, unlocked: true },
          };
        case 'sync_workspace_now':
          return { ok: true, objectId: payload.object_id, version: 3, added: 1, updated: 2, conflictsPreserved: 0 };
        case 'sync_workspace_pull':
          return wsExists
            ? { ok: true, exists: true, objectId: payload.object_id, version: 5, added: 0, updated: 1, conflictsPreserved: 1 }
            : { ok: true, exists: false, version: 0 };
        case 'sync_vault_status':
          return {
            ok: true,
            enrolled: true,
            objectId: 'vault-primary',
            accountId: 'acct-1',
            lastVersion: 2,
            keyGenerationId: 'kg-1234',
            workspaceObjectId: 'workspace-sessions',
            workspaceLastVersion: 3,
          };
        default:
          return { ok: true };
      }
    },
  });

  // Untrusted click must be blocked
  assert.equal(await ctrl.inspectTabPasskeyContext({ isTrusted: false }), null);
  assert.equal(sentActions.length, 0);

  // Supported & unsupported active tab passkey context
  const pkOk = await ctrl.inspectTabPasskeyContext({ isTrusted: true });
  assert.deepEqual(pkOk, { supported: true, origin: 'https://login.example.com', rpId: 'login.example.com', reason: '' });
  tabSupported = false;
  const pkBad = await ctrl.inspectTabPasskeyContext({ isTrusted: true });
  assert.equal(pkBad.supported, false);

  // Export DEK transfer (normal + cancelled)
  const exp = await ctrl.exportDekTransfer({ isTrusted: true });
  assert.equal(exp.sasCode, '654321');
  assert.ok(D.one(syncEl, 'vault-dek-sas-output').textContent.includes('654321'));
  cancelHello = true;
  const expCancelled = await ctrl.exportDekTransfer({ isTrusted: true });
  assert.equal(expCancelled.cancelled, true);

  // Invalid SAS rejected client-side before transport
  const beforeCount = sentActions.length;
  assert.equal(await ctrl.importDekTransfer({ envelopeJson: JSON.stringify(sampleEnvelope), expectedSas: 'bad' }, { isTrusted: true }), null);
  assert.equal(sentActions.length, beforeCount);

  // Valid import DEK transfer succeeds and refreshes lock snapshot
  const imp = await ctrl.importDekTransfer({ envelope: sampleEnvelope, expectedSas: '654321' }, { isTrusted: true });
  assert.equal(imp.imported, true);
  assert.equal(lockSnapshots, 1);

  // Workspace sync push & pull (exists: false and exists: true)
  const wsPush = await ctrl.syncWorkspaceNow('workspace-sessions', { isTrusted: true });
  assert.equal(wsPush.version, 3);
  const wsEmpty = await ctrl.syncWorkspacePull('workspace-sessions', { isTrusted: true });
  assert.equal(wsEmpty.exists, false);
  wsExists = true;
  const wsPull = await ctrl.syncWorkspacePull('workspace-sessions', { isTrusted: true });
  assert.equal(wsPull.conflictCount, 1);
  assert.ok(D.one(syncEl, 'vault-ws-sync-version').textContent.includes('v5'));
});

test('Track T1 active-tab WebAuthn relay buttons, zero client origin, trusted activation, and sanitized result display', async () => {
  const doc = makeRichDoc();
  const passkeysEl = doc.createElement('div');
  const statusEl = doc.createElement('p');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];

  const ctrl = portability.createVaultPortabilityController({
    win,
    doc,
    passkeysContainer: passkeysEl,
    statusElement: statusEl,
    vaultRequest: async (payload) => {
      calls.push(payload);
      if (payload.action === 'relay_tab_webauthn_create') {
        return {
          ok: true,
          operation: 'create',
          verified_origin: 'https://accounts.example.co.kr:8443',
          verified_rp_id: payload.rp_id || 'accounts.example.co.kr',
          credential_id_b64url: 'credRelayAbCdEfGhIjKlMnOpQrStUv0123456789',
          client_data_json_b64url: 'eyJ0eXBlIjoid2ViYXV0aG4uY3JlYXRlIn0',
          passkey: {
            id: '22222222-3333-4444-8555-666666666666',
            rp_id: payload.rp_id || 'accounts.example.co.kr',
            origin: 'https://accounts.example.co.kr:8443',
            credential_id_b64url: 'credRelayAbCdEfGhIjKlMnOpQrStUv0123456789',
            user_display_name: 'Alice',
            created_at_unix: 1795600000,
          },
        };
      }
      if (payload.action === 'relay_tab_webauthn_get') {
        return {
          ok: true,
          operation: 'get',
          verified_origin: 'https://accounts.example.co.kr:8443',
          verified_rp_id: payload.rp_id || 'accounts.example.co.kr',
          credential_id_b64url: 'credRelayAbCdEfGhIjKlMnOpQrStUv0123456789',
          client_data_json_b64url: 'eyJ0eXBlIjoid2ViYXV0aG4uZ2V0In0',
        };
      }
      return { ok: true };
    },
  });

  const relayCreateBtn = D.one(passkeysEl, 'vault-webauthn-relay-create');
  const relayGetBtn = D.one(passkeysEl, 'vault-webauthn-relay-get');
  assert.ok(relayCreateBtn);
  assert.ok(relayGetBtn);
  assert.equal(relayCreateBtn.textContent, '현재 탭 패스키 등록 테스트');
  assert.equal(relayGetBtn.textContent, '현재 탭 패스키 로그인 테스트');

  // Untrusted clicks and inactive userActivation are blocked before transport
  assert.equal(
    await ctrl.relayTabWebAuthnCreate(
      {
        challenge_b64url: '0123456789abcdef012345',
        user_id_b64url: 'dXNlci0x',
        user_name: 'alice@example.co.kr',
      },
      { isTrusted: false }
    ),
    null
  );
  win.navigator.userActivation.isActive = false;
  assert.equal(
    await ctrl.relayTabWebAuthnGet(
      { challenge_b64url: '0123456789abcdef012345' },
      { isTrusted: true }
    ),
    null
  );
  assert.equal(calls.length, 0);
  win.navigator.userActivation.isActive = true;

  // Relay Create strips/omits any origin field even if caller supplies one
  const created = await ctrl.relayTabWebAuthnCreate(
    {
      rp_id: 'example.co.kr',
      origin: 'https://evil-spoofed.example',
      challenge_b64url: '0123456789abcdef012345',
      user_id_b64url: 'dXNlci0x',
      user_name: 'alice@example.co.kr',
      user_display_name: 'Alice',
    },
    { isTrusted: true }
  );
  assert.equal(created.operation, 'create');
  assert.equal(created.verified_origin, 'https://accounts.example.co.kr:8443');
  assert.equal(created.verified_rp_id, 'example.co.kr');
  assert.equal(created.passkeys.length, 1);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].action, 'relay_tab_webauthn_create');
  assert.equal('origin' in calls[0], false);

  const createSummary = collectText(D.one(passkeysEl, 'vault-webauthn-relay-result'));
  assert.match(createSummary, /https:\/\/accounts\.example\.co\.kr:8443/);
  assert.match(createSummary, /example\.co\.kr/);
  assert.match(createSummary, /credRela…6789/);

  // Relay Get works with omitted rp_id and never sends origin
  const got = await ctrl.relayTabWebAuthnGet(
    {
      origin: 'https://evil-spoofed.example',
      challenge_b64url: 'fedcba9876543210fedcba',
    },
    { isTrusted: true }
  );
  assert.equal(got.operation, 'get');
  assert.equal(got.verified_origin, 'https://accounts.example.co.kr:8443');
  assert.equal(got.verified_rp_id, 'accounts.example.co.kr');
  assert.equal(calls.length, 2);
  assert.equal(calls[1].action, 'relay_tab_webauthn_get');
  assert.equal('origin' in calls[1], false);
  assert.equal('rp_id' in calls[1], false);

  const getSummary = collectText(D.one(passkeysEl, 'vault-webauthn-relay-result'));
  assert.match(getSummary, /인증/);
  assert.match(getSummary, /accounts\.example\.co\.kr/);
  assert.match(getSummary, /credRela…6789/);

  // clearView wipes relay result UI and button click listeners trigger relay
  ctrl.clearView();
  assert.equal(D.byRole(passkeysEl, 'vault-webauthn-relay-result').length, 0);

  portability.renderPasskeyPanel(doc, passkeysEl, [], {
    onRelayWebAuthnCreate: (input, ev) => ctrl.relayTabWebAuthnCreate(input, ev),
    onRelayWebAuthnGet: (input, ev) => ctrl.relayTabWebAuthnGet(input, ev),
  });
  const waChallenge = D.all(passkeysEl, (node) => node.attributes.id === 'vault-webauthn-challenge')[0];
  const waUserId = D.all(passkeysEl, (node) => node.attributes.id === 'vault-webauthn-user-id')[0];
  const waUserName = D.all(passkeysEl, (node) => node.attributes.id === 'vault-webauthn-user-name')[0];
  waChallenge.value = '0123456789abcdef012345';
  waUserId.value = 'dXNlci0x';
  waUserName.value = 'alice@example.co.kr';
  D.one(passkeysEl, 'vault-webauthn-relay-create').listeners.click[0]({ isTrusted: true });
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.equal(calls.length, 3);
  assert.equal(calls[2].action, 'relay_tab_webauthn_create');
  assert.equal('origin' in calls[2], false);
  assert.equal(D.byRole(passkeysEl, 'vault-webauthn-relay-result').length, 1);
});
