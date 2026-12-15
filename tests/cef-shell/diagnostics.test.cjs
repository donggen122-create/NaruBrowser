'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { makeDoc, one, byRole, text, tags, fakeWin } = require('./fake-dom.cjs');

const DIAG_PATH = path.join(__dirname, '..', '..', 'cef-host', 'extension', 'diagnostics.js');
const { createPanel } = require(DIAG_PATH);

function sampleReport(overrides = {}) {
  return {
    ok: true,
    overall: 'warn',
    version: '1.0.0',
    checked_at_ms: 1732345678901,
    checks: [
      { id: 'version_identity', label: '버전 및 빌드 식별', status: 'pass', detail: 'v1.0.0 (release)' },
      { id: 'sandbox_posture', label: '프로세스 샌드박스', status: 'pass', detail: '브라우저 호스트 샌드박스 활성' },
      { id: 'profile_dir_security', label: '프로필 폴더 보안', status: 'pass', detail: 'profile NTFS PROTECTED_DACL 정상' },
      { id: 'vault_health', label: 'Vault 잠금 상태', status: 'warn', detail: 'vault.dpapi 존재, 마스터 잠금 미설정' },
      { id: 'helper_binaries', label: '번들 바이너리 무결성', status: 'warn', detail: 'bin 7종 존재, unsigned_local_dev' },
      { id: 'storage_health', label: '저장소 및 디스크 상태', status: 'pass', detail: 'workspace.json 512B, cef-errors 0건, 여유 공간 4096 MiB' },
    ],
    ...overrides,
  };
}

test('createPanel ignores untrusted clicks on both run and copy buttons', async () => {
  const doc = makeDoc();
  const win = fakeWin();
  let apiCalls = 0;
  let copied = [];

  const panel = createPanel({
    doc,
    win,
    api: {
      async runDiagnostics() {
        apiCalls += 1;
        return sampleReport();
      },
    },
    clipboard: {
      async writeText(val) {
        copied.push(val);
      },
    },
  });

  const runBtn = one(panel.el, 'diagnostics-run');
  const copyBtn = one(panel.el, 'diagnostics-copy');
  assert.equal(copyBtn.disabled, true);

  // Untrusted click (default fake-dom click has no isTrusted: true)
  await runBtn.click();
  await runBtn.fire('click', { isTrusted: false });
  assert.equal(apiCalls, 0);

  // Run via trusted click so copy becomes enabled, then verify untrusted copy click is rejected
  await runBtn.fire('click', { isTrusted: true });
  assert.equal(apiCalls, 1);
  assert.equal(copyBtn.disabled, false);

  await copyBtn.click();
  await copyBtn.fire('click', { isTrusted: false });
  assert.equal(copied.length, 0);
});

test('renders pass, warn, and fail badges in Korean including ok=false report', async () => {
  const doc = makeDoc();
  const win = fakeWin();
  const failReport = sampleReport({
    ok: false,
    overall: 'fail',
    checks: [
      { id: 'version_identity', label: '버전 및 빌드 식별', status: 'pass', detail: 'v1.0.0 (release)' },
      { id: 'sandbox_posture', label: '프로세스 샌드박스', status: 'fail', detail: '브라우저 호스트 샌드박스 비활성' },
      { id: 'vault_health', label: 'Vault 잠금 상태', status: 'warn', detail: '마스터 잠금 미설정' },
    ],
  });

  const panel = createPanel({
    doc,
    win,
    api: { async runDiagnostics() { return failReport; } },
  });

  const runBtn = one(panel.el, 'diagnostics-run');
  await runBtn.fire('click', { isTrusted: true });

  const status = one(panel.el, 'diagnostics-status');
  assert.ok(status.textContent.includes('오류'));
  assert.ok(status.textContent.includes('v1.0.0'));

  const items = byRole(panel.el, 'diagnostics-item');
  assert.equal(items.length, 3);
  const badges = byRole(panel.el, 'diagnostics-badge').map((b) => b.textContent);
  assert.deepEqual(badges, ['정상', '오류', '주의']);
  assert.equal(one(panel.el, 'diagnostics-copy').disabled, false);
});

test('renders HTML-like detail strictly via textContent without injecting elements', async () => {
  const doc = makeDoc();
  const payload = '<img src=x onerror=alert(1)>';
  const panel = createPanel({
    doc,
    win: fakeWin(),
    api: {
      async runDiagnostics() {
        return sampleReport({
          overall: 'pass',
          checks: [{ id: 'version_identity', label: '버전', status: 'pass', detail: payload }],
        });
      },
    },
  });

  await one(panel.el, 'diagnostics-run').fire('click', { isTrusted: true });
  const detailEl = one(panel.el, 'diagnostics-detail');
  assert.equal(detailEl.textContent, payload);
  assert.ok(!tags(panel.el).includes('IMG'));
});

test('trusted copy button serializes report JSON to clipboard and handles failure', async () => {
  const doc = makeDoc();
  const win = fakeWin();
  const report = sampleReport();
  const copied = [];

  const panel = createPanel({
    doc,
    win,
    api: { async runDiagnostics() { return report; } },
    clipboard: {
      async writeText(val) {
        copied.push(val);
      },
    },
  });

  await one(panel.el, 'diagnostics-run').fire('click', { isTrusted: true });
  await one(panel.el, 'diagnostics-copy').fire('click', { isTrusted: true });

  assert.equal(copied.length, 1);
  assert.deepEqual(JSON.parse(copied[0]), report);
  assert.ok(one(panel.el, 'diagnostics-copy-status').textContent.includes('복사했습니다'));

  // Failure path when clipboard throws
  const panelErr = createPanel({
    doc: makeDoc(),
    win: fakeWin(),
    api: { async runDiagnostics() { return report; } },
    clipboard: {
      async writeText() {
        throw new Error('denied');
      },
    },
  });
  await one(panelErr.el, 'diagnostics-run').fire('click', { isTrusted: true });
  await one(panelErr.el, 'diagnostics-copy').fire('click', { isTrusted: true });
  assert.ok(one(panelErr.el, 'diagnostics-copy-status').textContent.includes('복사하지 못했습니다'));
});

test('handles API error replies and rejected promises cleanly without leaving busy lock', async () => {
  const doc = makeDoc();
  let mode = 'errReply';
  const panel = createPanel({
    doc,
    win: fakeWin(),
    api: {
      async runDiagnostics() {
        if (mode === 'errReply') return { ok: false, error: '나루 호스트가 이 화면의 요청을 허용하지 않았습니다.' };
        if (mode === 'throw') throw new Error('network down');
        return sampleReport({ overall: 'pass' });
      },
    },
  });

  const runBtn = one(panel.el, 'diagnostics-run');
  const copyBtn = one(panel.el, 'diagnostics-copy');

  await runBtn.fire('click', { isTrusted: true });
  assert.equal(runBtn.disabled, false);
  assert.equal(copyBtn.disabled, true);
  assert.ok(one(panel.el, 'diagnostics-status').textContent.includes('허용하지 않았습니다'));

  mode = 'throw';
  await runBtn.fire('click', { isTrusted: true });
  assert.equal(runBtn.disabled, false);
  assert.equal(copyBtn.disabled, true);
  assert.ok(one(panel.el, 'diagnostics-status').textContent.includes('오류가 발생했습니다'));

  mode = 'ok';
  await runBtn.fire('click', { isTrusted: true });
  assert.equal(copyBtn.disabled, false);
  assert.ok(text(panel.el).includes('정상'));
});

test('in-flight guard drops duplicate trusted clicks while request is pending', async () => {
  const doc = makeDoc();
  let calls = 0;
  let release;
  const pending = new Promise((resolve) => {
    release = resolve;
  });

  const panel = createPanel({
    doc,
    win: fakeWin(),
    api: {
      async runDiagnostics() {
        calls += 1;
        return pending;
      },
    },
  });

  const runBtn = one(panel.el, 'diagnostics-run');
  const p1 = runBtn.fire('click', { isTrusted: true });
  const p2 = runBtn.fire('click', { isTrusted: true });
  assert.equal(calls, 1);

  release(sampleReport());
  await Promise.all([p1, p2]);
  assert.equal(calls, 1);
  assert.equal(runBtn.disabled, false);
});

test('diagnostics.js satisfies strict extension hygiene invariants', () => {
  const src = fs.readFileSync(DIAG_PATH, 'utf8');
  const forbiddenSinkRe =
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;
  const forbiddenChildrenArrayRe = /\.children\.(map|forEach|filter|find|some)\s*\(/;

  assert.equal(forbiddenSinkRe.test(src), false, 'forbidden DOM/eval sink found in diagnostics.js');
  assert.equal(forbiddenChildrenArrayRe.test(src), false, 'direct .children array method found in diagnostics.js');
  assert.equal(src.includes('/v1/'), false, 'raw /v1/ path literal must not appear anywhere in diagnostics.js');
});

test('naru-api runDiagnostics preserves valid overall=fail report without injecting error property', async () => {
  const { createNaruApi } = require('../../cef-host/extension/naru-api.js');
  const failReport = sampleReport({ ok: false, overall: 'fail' });
  let mode = 'diagFail';
  const api = createNaruApi({
    fetch: async () => ({
      status: 200,
      text: async () => JSON.stringify(
        mode === 'diagFail'
          ? failReport
          : { ok: false, updateAvailable: false },
      ),
    }),
  });

  const diagRes = await api.runDiagnostics();
  assert.equal(diagRes.ok, false);
  assert.equal(diagRes.overall, 'fail');
  assert.equal(Array.isArray(diagRes.checks), true);
  assert.equal(Object.hasOwn(diagRes, 'error'), false);

  mode = 'plainFail';
  const errRes = await api.updateCheck({ action: 'status' });
  assert.equal(errRes.ok, false);
  assert.equal(errRes.error, '업데이트 확인 요청을 처리하지 못했습니다.');
});
