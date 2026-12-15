'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { pathToFileURL } = require('node:url');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ROOT = path.resolve(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ROOT, 'pages.js'));
const importExt = (rel) => import(pathToFileURL(path.join(ROOT, rel)).href);

function sampleSixProviders(connectedSet = new Set(['openai-codex'])) {
  return [
    'openai-codex',
    'claude-code',
    'openai-api',
    'anthropic-api',
    'gemini-api',
    'local-openai',
  ].map((provider) => ({
    provider,
    available: true,
    connected: connectedSet.has(provider),
    account: connectedSet.has(provider) ? (provider === 'local-openai' ? 'http://127.0.0.1:11434' : 'API 키 (••••9876)') : null,
    detail: connectedSet.has(provider) ? '준비됨' : '',
  }));
}

test('Settings accounts view renders Subscription, Commercial BYOK, and Local LLM groups and clears password inputs on save', async () => {
  const { accounts } = await importExt('ai/accounts.js');
  const { normalizeAi } = await importExt('ai/state.js');
  const sent = [];
  const doc = D.makeDoc();
  let snap = {
    ai: normalizeAi({
      provider: 'openai-codex',
      model: 'gpt-5.4',
      providers: sampleSixProviders(new Set(['openai-codex'])),
      models: [{ id: 'gpt-5.4', name: 'GPT-5.4' }],
      workspace: { ready: true, projects: [], conversations: [] },
    }),
  };
  const ctrl = {
    snapshot: () => snap,
    send: (cmd) => sent.push(cmd),
  };

  const view = accounts(doc, ctrl);
  view.render(snap);

  assert.ok(D.one(view.el, 'account-group-subscription'));
  assert.ok(D.one(view.el, 'account-group-byok'));
  const localGroup = D.one(view.el, 'account-group-local');
  assert.equal(localGroup.tagName, 'DETAILS');
  assert.equal(localGroup.open, false);
  assert.equal(D.one(view.el, 'byok-test-openai-api').hidden, true);
  assert.equal(D.one(view.el, 'disconnect-openai-api').hidden, true);

  // Save Gemini BYOK key + custom model and verify input clears immediately
  const gmKey = D.one(view.el, 'byok-key-gemini-api');
  const gmModels = D.one(view.el, 'byok-models-gemini-api');
  gmKey.value = '  AIzaTestSecretKey9876  ';
  gmModels.value = 'gemini-2.5-pro, gemini-2.5-flash';
  await D.one(view.el, 'byok-save-gemini-api').click();

  assert.equal(gmKey.value, '');
  assert.deepEqual(sent.at(-1), {
    type: 'ai_byok_save',
    provider: 'gemini-api',
    api_key: 'AIzaTestSecretKey9876',
    models: ['gemini-2.5-pro', 'gemini-2.5-flash'],
    replace_models: true,
  });

  // Save Local OpenAI endpoint + models
  const localUrl = D.one(view.el, 'byok-url-local-openai');
  const localModels = D.one(view.el, 'byok-models-local-openai');
  localUrl.value = 'http://127.0.0.1:11434';
  localModels.value = 'llama3.2, qwen2.5';
  await D.one(view.el, 'byok-save-local-openai').click();
  assert.deepEqual(sent.at(-1), {
    type: 'ai_byok_save',
    provider: 'local-openai',
    api_key: '',
    base_url: 'http://127.0.0.1:11434',
    models: ['llama3.2', 'qwen2.5'],
    replace_models: true,
  });

  // Once connected, test & disconnect buttons become visible and dispatch commands
  const connectedProviders = sampleSixProviders(new Set(['gemini-api', 'local-openai']));
  connectedProviders.find((p) => p.provider === 'gemini-api').custom_models = ['gemini-2.5-pro', 'gemini-2.5-flash'];
  snap = {
    ai: normalizeAi({
      provider: 'gemini-api',
      model: 'gemini-2.5-pro',
      providers: connectedProviders,
      models: [{ id: 'gemini-2.5-pro', name: 'Gemini 2.5 Pro' }],
      workspace: { ready: true, projects: [], conversations: [] },
    }),
  };
  view.render(snap);
  assert.equal(localGroup.open, true);
  assert.equal(gmModels.value, 'gemini-2.5-pro, gemini-2.5-flash');
  assert.equal(D.one(view.el, 'byok-test-gemini-api').hidden, false);
  assert.equal(D.one(view.el, 'disconnect-gemini-api').hidden, false);

  // Clearing modelsInput sends models: [] with replace_models: true
  gmModels.value = '';
  await D.one(view.el, 'byok-save-gemini-api').click();
  assert.deepEqual(sent.at(-1), {
    type: 'ai_byok_save',
    provider: 'gemini-api',
    api_key: '',
    models: [],
    replace_models: true,
  });

  await D.one(view.el, 'byok-test-gemini-api').click();
  assert.deepEqual(sent.at(-1), { type: 'ai_byok_test', provider: 'gemini-api' });

  // testing: true disables card controls and shows "테스트 중..."
  const testingProviders = sampleSixProviders(new Set(['gemini-api', 'local-openai']));
  testingProviders.find((p) => p.provider === 'gemini-api').testing = true;
  view.render({
    ai: normalizeAi({
      provider: 'gemini-api',
      model: 'gemini-2.5-pro',
      providers: testingProviders,
      models: [{ id: 'gemini-2.5-pro', name: 'Gemini 2.5 Pro' }],
      workspace: { ready: true, projects: [], conversations: [] },
    }),
  });
  assert.equal(D.one(view.el, 'byok-test-gemini-api').textContent, '테스트 중...');
  assert.equal(D.one(view.el, 'byok-test-gemini-api').disabled, true);
  assert.equal(D.one(view.el, 'byok-save-gemini-api').disabled, true);
  assert.equal(D.one(view.el, 'disconnect-gemini-api').disabled, true);
  assert.equal(gmKey.disabled, true);
  assert.equal(gmModels.disabled, true);
  assert.equal(D.one(view.el, 'byok-test-local-openai').textContent, '연결 테스트 · 모델 조회');
  assert.equal(D.one(view.el, 'byok-test-local-openai').disabled, false);

  // Restore testing: false and verify test button label & disconnect action
  view.render(snap);
  assert.equal(D.one(view.el, 'byok-test-gemini-api').textContent, '연결 테스트');
  assert.equal(D.one(view.el, 'disconnect-gemini-api').disabled, false);
  await D.one(view.el, 'disconnect-gemini-api').click();
  assert.deepEqual(sent.at(-1), { type: 'ai_disconnect', provider: 'gemini-api' });
});

test('Models settings uses the existing provider commands and clears credentials on failure and disposal', async () => {
  const { accounts } = await importExt('ai/accounts.js');
  const { normalizeAi } = await importExt('ai/state.js');
  const doc = D.makeDoc();
  const sent = [];
  const secret = 'synthetic-key-echo';
  const view = accounts(doc, { async send(plan) {
    sent.push(plan);
    return plan.type === 'ai_byok_save' ? { ok: false, error: secret } : { ok: true };
  } }, { settings: true });
  const providers = sampleSixProviders(new Set(['openai-api', 'local-openai']));
  view.render({ ai: normalizeAi({ providers }) });
  assert.deepEqual(Object.keys(view.groups), ['subscription-providers', 'api-providers', 'local-provider']);
  const inputs = (group) => D.all(view.groups[group], (el) => el.tagName === 'INPUT').map((el) => el.getAttribute('placeholder'));
  assert.deepEqual(inputs('api-providers'), ['API 키', '모델 ID', 'API 키', '모델 ID', 'API 키', '모델 ID']);
  assert.deepEqual(inputs('local-provider'), ['서버 주소', '모델 ID', 'API 키']);
  assert.equal(D.all(view.el, (el) => el.className === 'account-group-hint').length, 0);
  await D.one(view.el, 'connect-claude-code').click();
  view.render({ ai: normalizeAi({ providers, login_busy: true, login_url: 'opaque-login-url' }) });
  await D.one(view.el, 'cancel-login').click();
  assert.doesNotMatch(D.text(view.el), /opaque-login-url/);
  view.render({ ai: normalizeAi({ providers }) });

  const key = D.one(view.el, 'byok-key-openai-api');
  key.value = secret;
  await D.one(view.el, 'byok-save-openai-api').click();
  assert.equal(key.value, '');
  assert.doesNotMatch(D.text(view.el), /synthetic-key-echo/);
  assert.match(D.one(view.el, 'account-error-openai-api').textContent, /저장하지 못했습니다/);
  await D.one(view.el, 'byok-test-local-openai').click();
  await D.one(view.el, 'disconnect-local-openai').click();
  assert.deepEqual(sent, [
    { type: 'ai_connect', provider: 'claude-code' },
    { type: 'ai_cancel_login' },
    { type: 'ai_byok_save', provider: 'openai-api', api_key: secret, models: [], replace_models: true },
    { type: 'ai_byok_test', provider: 'local-openai' },
    { type: 'ai_disconnect', provider: 'local-openai' },
  ]);
  key.value = 'unsaved-key';
  view.dispose();
  assert.equal(key.value, '');
});

test('Shared conversation modelPicker still selects the current provider and model with ai_select', async () => {
  const { modelPicker } = await importExt('ai/accounts.js');
  const { normalizeAi } = await importExt('ai/state.js');
  const doc = D.makeDoc();
  const sent = [];
  const snap = { ai: normalizeAi({ provider: 'openai-codex', model: 'current',
    models: [{ id: 'current' }, { id: 'other' }] }) };
  const picker = modelPicker(doc, { snapshot: () => snap, send: (plan) => sent.push(plan) });
  picker.render(snap);
  const model = D.one(picker.el, 'model');
  model.value = 'other';
  await model.fire('change');
  const provider = D.one(picker.el, 'provider');
  provider.value = 'claude-code';
  await provider.fire('change');
  assert.deepEqual(sent, [
    { type: 'ai_select', provider: 'openai-codex', model: 'other' },
    { type: 'ai_select', provider: 'claude-code', model: '' },
  ]);
});

test('Composer model menu lists connected BYOK and Local LLM providers and switches on selection', async () => {
  const flush = async () => { for (let i = 0; i < 4; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const chrome = D.fakeChrome();
  const api = D.fakeApi((cmd) => (cmd.type === 'ai_session_rows' ? { ok: true, revision: 1, rows: [], more: false } : { ok: true, revision: 1 }));
  P.PAGES.conversation({ doc, win, chrome, api });
  api.commands.length = 0;

  const ai = D.sampleAi({
    messages: [],
    provider: 'openai-codex',
    model: 'gpt-5.4',
    providers: sampleSixProviders(new Set(['openai-codex', 'anthropic-api', 'local-openai'])),
    models: [{ id: 'gpt-5.4', name: 'GPT-5.4', thinking_levels: ['low', 'medium', 'high'] }],
    agent_settings: {
      default_permission_mode: 'guard',
      follow_up_behavior: 'queue',
    },
  });
  ai.workspace.conversations[0].runtime = 'v1';
  ai.session = { id: 'c1', status: 'idle', permission_mode: 'guard', final_confirm: false, run_id: null, last_row_id: null, live: null, running_tools: [], todos: [], queued: [], steering: [], retry: null, error: null };

  api.push(ai);
  await flush();

  await D.one(doc.app, 'model-button').click();
  const providerOpts = D.byRole(doc.app, 'composer-provider-option');
  const labels = providerOpts.map((el) => D.text(el));
  assert.ok(labels.some((t) => t.includes('Anthropic API')), `expected Anthropic API in ${JSON.stringify(labels)}`);
  assert.ok(labels.some((t) => t.includes('로컬 모델')), `expected 로컬 모델 in ${JSON.stringify(labels)}`);

  const antBtn = providerOpts.find((el) => D.text(el).includes('Anthropic API'));
  await antBtn.click();
  assert.deepEqual(api.commands.at(-1), { type: 'ai_select', provider: 'anthropic-api', model: '' });
});

test('Accounts UI distinguishes saved unverified config, verified connection, and JSON/HTML test failures', async () => {
  const { accounts } = await importExt('ai/accounts.js');
  const { normalizeAi } = await importExt('ai/state.js');

  for (const settings of [false, true]) {
    const doc = D.makeDoc();
    const view = accounts(doc, { snapshot: () => ({ ai: normalizeAi({}) }), send: async () => ({ ok: true }) }, { settings });

    const savedOnly = sampleSixProviders(new Set(['openai-codex', 'local-openai', 'openai-api']));
    savedOnly.find((p) => p.provider === 'local-openai').verified = false;
    savedOnly.find((p) => p.provider === 'local-openai').detail = '설정 저장됨 (미확인) · 로컬 모델 1개';
    savedOnly.find((p) => p.provider === 'openai-api').verified = false;
    view.render({ ai: normalizeAi({ providers: savedOnly }) });

    assert.match(D.one(view.el, 'status-openai-codex').textContent, /^연결됨/);
    assert.match(D.one(view.el, 'status-local-openai').textContent, /설정 저장됨 \(미확인\)/);
    assert.match(D.one(view.el, 'status-openai-api').textContent, /설정 저장됨 \(미확인\)/);

    const verifiedProviders = sampleSixProviders(new Set(['openai-codex', 'local-openai', 'openai-api']));
    verifiedProviders.find((p) => p.provider === 'local-openai').verified = true;
    verifiedProviders.find((p) => p.provider === 'local-openai').detail = '연결 테스트 성공 · 로컬 모델 2개 감지됨';
    verifiedProviders.find((p) => p.provider === 'openai-api').verified = true;
    verifiedProviders.find((p) => p.provider === 'openai-api').detail = '연결 확인됨 · Windows DPAPI로 암호화되어 저장되었습니다.';
    view.render({ ai: normalizeAi({ providers: verifiedProviders }) });

    assert.match(D.one(view.el, 'status-local-openai').textContent, /연결 확인됨/);
    assert.match(D.one(view.el, 'status-openai-api').textContent, /연결 확인됨/);

    // Obsolete "설정된 로컬 모델 사용 가능" detail must NOT be treated as a test-success status string in settings mode.
    for (const [verifiedFlag, expected] of [
      [false, '설정 저장됨 (미확인)'],
      [true, '연결 확인됨'],
    ]) {
      const obsoleteProviders = sampleSixProviders(new Set(['local-openai']));
      const localObsolete = obsoleteProviders.find((p) => p.provider === 'local-openai');
      localObsolete.verified = verifiedFlag;
      localObsolete.detail = '연결 테스트 성공 · 설정된 로컬 모델 사용 가능';
      view.render({ ai: normalizeAi({ providers: obsoleteProviders }) });
      if (settings) {
        assert.equal(D.one(view.el, 'status-local-openai').textContent, expected);
      } else {
        assert.match(D.one(view.el, 'status-local-openai').textContent, new RegExp(`^${expected.replace(/[()]/g, '\\$&')}`));
      }
    }

    for (const detail of [
      '모델 목록 응답이 올바른 JSON 형식이 아닙니다. 서버 주소와 응답을 확인해 주세요.',
      '모델 목록 응답에 사용 가능한 모델이 없습니다.',
      '응답 본문을 읽지 못했습니다.',
      'AI 요청 시간이 초과되었습니다.',
    ]) {
      const failedProviders = sampleSixProviders(new Set(['local-openai']));
      failedProviders.find((p) => p.provider === 'local-openai').verified = false;
      failedProviders.find((p) => p.provider === 'local-openai').detail = detail;
      view.render({ ai: normalizeAi({ providers: failedProviders }) });

      if (settings) {
        assert.equal(D.one(view.el, 'status-local-openai').textContent, '연결 테스트에 실패했습니다.');
      } else {
        assert.match(D.one(view.el, 'status-local-openai').textContent, /설정 저장됨 \(미확인\)/);
        assert.ok(D.one(view.el, 'status-local-openai').textContent.includes(detail));
      }
    }
    view.dispose();
  }
});

test('normalizeAi preserves cached models and verified state across all connected providers', async () => {
  const { normalizeAi } = await importExt('ai/state.js');
  const ai = normalizeAi({
    provider: 'openai-codex',
    model: 'gpt-5.4',
    providers: [
      {
        provider: 'openai-codex',
        available: true,
        connected: true,
        detail: '연결됨',
        models: [{ id: 'gpt-5.4', name: 'GPT-5.4' }],
      },
      {
        provider: 'claude-code',
        available: true,
        connected: true,
        detail: '연결됨',
        models: [{ id: 'sonnet', name: 'Claude sonnet (CLI)' }, { bad: true }],
      },
      {
        provider: 'local-openai',
        available: true,
        connected: true,
        verified: true,
        detail: '연결 확인됨',
        custom_models: ['llama3.2'],
        models: [{ id: 'llama3.2', name: 'llama3.2' }],
      },
    ],
  });

  assert.equal(ai.providers.length, 3);
  assert.deepEqual(ai.providers[0].models, [{ id: 'gpt-5.4', name: 'GPT-5.4' }]);
  assert.deepEqual(ai.providers[1].models, [{ id: 'sonnet', name: 'Claude sonnet (CLI)' }]);
  assert.equal(ai.providers[2].verified, true);
  assert.deepEqual(ai.providers[2].models, [{ id: 'llama3.2', name: 'llama3.2' }]);
});
