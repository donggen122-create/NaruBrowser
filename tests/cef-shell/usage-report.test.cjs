'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { makeDoc } = require('./fake-dom.cjs');
const {
  CUSTOM_PRICING_STORAGE_KEY,
  dateRange,
  monthRange,
  parseBudget,
  providerUsage,
  budgetSummary,
  csv,
  customPriceKey,
  parseCustomPriceRate,
  normalizeCustomPricingMap,
  lookupReferencePricing,
  summarizeUsageAnalytics,
  formatUsd,
  mount,
} = require('../../cef-host/extension/usage-report.js');

test('usage date range includes the full last UTC day across a leap year', () => {
  const range = dateRange('2024-01-01','2024-12-31');
  assert.equal(new Date(range.until_ms).toISOString(), '2025-01-01T00:00:00.000Z');
  assert.equal(range.until_ms - range.from_ms, 366 * 86400000);
  for (const [start,end] of [['2024-01-01','2025-01-01'], ['2026-02-29','2026-03-01'],['2026-01-02','2026-01-01'],['','']])
    assert.throws(() => dateRange(start,end));
});

test('month uses UTC and budgets accept exact positive token counts', () => {
  assert.deepEqual(monthRange(Date.parse('2027-01-01T02:15:00+09:00')), {start:'2026-12-01',end:'2026-12-31'});
  assert.equal(parseBudget('9007199254740991'), Number.MAX_SAFE_INTEGER);
  for (const bad of ['0','-3','12.0','1e4','','9007199254740992']) assert.throws(() => parseBudget(bad));
});

test('monthly budgets aggregate by provider without estimating missing totals', () => {
  const summary = providerUsage([
    {provider:'a', total_tokens:Number.MAX_SAFE_INTEGER, missing_total_rows:0},
    {provider:'a', total_tokens:4, missing_total_rows:1},
    {provider:'b', total_tokens:0, missing_total_rows:0}
  ]);
  assert.equal(summary.get('a').tokens, 9007199254740995n);
  assert.match(budgetSummary(summary.get('a'), Number.MAX_SAFE_INTEGER, false), /최소 4토큰 초과/);
  assert.match(budgetSummary(summary.get('b'), 1000, false), /남은 예산 1,000토큰/);
  assert.match(budgetSummary(summary.get('b'), 1000, true), /확정할 수 없습니다/);
  assert.match(budgetSummary({tokens:10n,missing:1},100,false), /확정할 수 없습니다/);
  assert.match(budgetSummary({tokens:100n,missing:0},100,false), /도달/);
});

test('CSV preserves anonymized counts, quotes model labels and neutralizes spreadsheet formulas', () => {
  const row = {day:'2026-11-20', provider:' =수식', model:'가,"나"', reported_rows:1, unreported_rows:2,
    input:3, output:4, cache_read:5, cache_write:6, total_tokens:18, missing_total_rows:2, text:'private'};
  const data = csv([row],true);
  assert.ok(data.startsWith('\uFEFF'));
  assert.ok(data.includes('"\' =수식","가,""나""",1,2,3,4,5,6,18,2,"일부 기록"\r\n'));
  assert.ok(!data.includes('private'));
});

test('lookupReferencePricing handles local-openai, subscriptions, BYOK models, and unknown custom models', () => {
  assert.deepEqual(lookupReferencePricing('local-openai', 'qwen2.5-coder:32b'), {
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheWrite: 0,
  });
  assert.deepEqual(lookupReferencePricing('local-openai', ''), {
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheWrite: 0,
  });

  assert.equal(lookupReferencePricing('openai-codex', 'gpt-5'), null);
  assert.equal(lookupReferencePricing('claude-code', 'claude-sonnet-4'), null);

  // Prefix/substring specificity: mini/nano must not fall through to base model rates
  const gpt41Nano = lookupReferencePricing('openai-api', 'gpt-4.1-nano-2025-04-14');
  const gpt41Mini = lookupReferencePricing('openai-api', 'gpt-4.1-mini-2025-04-14');
  const gpt41 = lookupReferencePricing('openai-api', 'gpt-4.1');
  assert.ok(gpt41Nano && gpt41Mini && gpt41);
  assert.ok(gpt41Nano.input < gpt41Mini.input && gpt41Mini.input < gpt41.input);

  const gpt5Mini = lookupReferencePricing('openai-api', 'gpt-5-mini');
  const gpt5 = lookupReferencePricing('openai-api', 'gpt-5');
  assert.ok(gpt5Mini && gpt5 && gpt5Mini.input < gpt5.input);

  const gpt4oMini = lookupReferencePricing('openai-api', 'gpt-4o-mini');
  const gpt4o = lookupReferencePricing('openai-api', 'gpt-4o-2024-11-20');
  assert.ok(gpt4oMini && gpt4o && gpt4oMini.input < gpt4o.input);

  assert.ok(lookupReferencePricing('openai-api', 'o4-mini'));
  assert.ok(lookupReferencePricing('openai-api', 'o3'));

  for (const m of [
    'claude-haiku-4-5',
    'claude-3-5-haiku-20241022',
    'claude-sonnet-4-5',
    'claude-3-7-sonnet-20250219',
    'claude-3-5-sonnet-20241022',
    'claude-opus-4-1',
  ]) {
    const rate = lookupReferencePricing('anthropic-api', m);
    assert.ok(rate && rate.cacheWrite > rate.input && rate.cacheRead < rate.input, `expected anthropic rate for ${m}`);
  }

  for (const m of ['gemini-2.5-flash', 'gemini-2.0-flash-001', 'gemini-2.5-pro', 'gemini-3-pro']) {
    const rate = lookupReferencePricing('gemini-api', m);
    assert.ok(rate && rate.input > 0 && rate.cacheRead <= rate.input, `expected gemini rate for ${m}`);
  }

  assert.equal(lookupReferencePricing('openai-api', 'ft:custom-my-model'), null);
  assert.equal(lookupReferencePricing('anthropic-api', 'custom-claude-99'), null);
  assert.equal(lookupReferencePricing('unknown-provider', 'gpt-4o'), null);
});

test('formatUsd formats null/non-finite, zero, sub-dime, and regular dollar values', () => {
  assert.equal(formatUsd(null), '—');
  assert.equal(formatUsd(undefined), '—');
  assert.equal(formatUsd(NaN), '—');
  assert.equal(formatUsd(Infinity), '—');
  assert.equal(formatUsd(0), '$0.00');
  assert.equal(formatUsd(0.0124), '$0.0124');
  assert.equal(formatUsd(0.0999), '$0.0999');
  assert.equal(formatUsd(0.1), '$0.10');
  assert.equal(formatUsd(1.234), '$1.23');
});

test('summarizeUsageAnalytics computes cache hit rate, BYOK cost, cache savings, and status breakdown', () => {
  const empty = summarizeUsageAnalytics([]);
  assert.equal(empty.totalReportedTokens, 0);
  assert.equal(empty.cacheHitRate, null);
  assert.equal(empty.estimatedCostUsd, null);
  assert.equal(empty.estimatedCacheSavingsUsd, null);
  assert.equal(empty.unpricedRowCount, 0);
  assert.deepEqual(empty.byProviderModel, []);

  // Subscription-only rows -> unpriced, null cost/savings
  const subOnly = summarizeUsageAnalytics([
    { provider: 'openai-codex', model: 'gpt-5', input: 1000, output: 500, cache_read: 1000, cache_write: 0, total_tokens: 2500 },
    { provider: 'claude-code', model: 'claude-sonnet-4', input: 500, output: 500, cache_read: 0, cache_write: 0, total_tokens: 1000 },
  ]);
  assert.equal(subOnly.estimatedCostUsd, null);
  assert.equal(subOnly.estimatedCacheSavingsUsd, null);
  assert.equal(subOnly.unpricedRowCount, 2);
  assert.equal(subOnly.cacheHitRate, 1000 / 2500);
  assert.deepEqual(subOnly.byProviderModel.map((e) => e.pricing_status), ['subscription', 'subscription']);

  // Local-only rows -> $0 cost and $0 savings, 0 unpriced
  const localOnly = summarizeUsageAnalytics([
    { provider: 'local-openai', model: 'llama-3.3', input: 2000, output: 1000, cache_read: 500, cache_write: 0, total_tokens: 3500 },
  ]);
  assert.equal(localOnly.estimatedCostUsd, 0);
  assert.equal(localOnly.estimatedCacheSavingsUsd, 0);
  assert.equal(localOnly.unpricedRowCount, 0);
  assert.equal(localOnly.byProviderModel[0].pricing_status, 'local');

  // Mixed BYOK + subscription + local + unknown + multi-day aggregation + cache savings math
  const sonnetRate = lookupReferencePricing('anthropic-api', 'claude-sonnet-4');
  assert.ok(sonnetRate);
  const rows = [
    { day: '2026-11-20', provider: 'anthropic-api', model: 'claude-sonnet-4', input: 500_000, output: 100_000, cache_read: 1_000_000, cache_write: 200_000, total_tokens: 1_800_000 },
    { day: '2026-11-21', provider: 'anthropic-api', model: 'claude-sonnet-4', input: 500_000, output: 100_000, cache_read: 1_000_000, cache_write: 200_000, total_tokens: 1_800_000 },
    { day: '2026-11-21', provider: 'openai-api', model: 'custom-unpriced', input: 100, output: 100, cache_read: 0, cache_write: 0, total_tokens: 200 },
    { day: '2026-11-21', provider: 'local-openai', model: 'qwen-local', input: 400, output: 100, cache_read: 0, cache_write: 0, total_tokens: 500 },
  ];
  const mixed = summarizeUsageAnalytics(rows);
  const expectedCost =
    (1_000_000 * sonnetRate.input +
      200_000 * sonnetRate.output +
      2_000_000 * sonnetRate.cacheRead +
      400_000 * sonnetRate.cacheWrite) /
    1e6;
  const expectedSavings = (2_000_000 * (sonnetRate.input - sonnetRate.cacheRead)) / 1e6;

  assert.equal(mixed.totalInput, 1_000_500);
  assert.equal(mixed.totalOutput, 200_200);
  assert.equal(mixed.totalCacheRead, 2_000_000);
  assert.equal(mixed.totalCacheWrite, 400_000);
  assert.equal(mixed.totalReportedTokens, 3_600_700);
  assert.ok(Math.abs(mixed.estimatedCostUsd - expectedCost) < 1e-12);
  assert.ok(Math.abs(mixed.estimatedCacheSavingsUsd - expectedSavings) < 1e-12);
  assert.equal(mixed.unpricedRowCount, 1);
  assert.deepEqual(
    mixed.byProviderModel.map((e) => [e.provider, e.model, e.pricing_status]),
    [
      ['anthropic-api', 'claude-sonnet-4', 'priced'],
      ['local-openai', 'qwen-local', 'local'],
      ['openai-api', 'custom-unpriced', 'unknown'],
    ]
  );
});

test('mount renders analytics KPIs, disclaimer, provider choices, and clears on invalidate via fake-dom', async () => {
  const doc = makeDoc();
  const ids = {};
  const register = (id, tag = 'div') => {
    const el = doc.createElement(tag);
    el.id = id;
    el.replaceChildren = (...nodes) => {
      el.children = [];
      for (const n of nodes) el.appendChild(n);
    };
    el.remove = () => {
      if (el.parent) el.parent.removeChild(el);
    };
    el.querySelector = () => submitBtn;
    el.requestSubmit = () => formEl.fire('submit');
    ids[id] = el;
    return el;
  };
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const node = origCreate(tag);
    node.replaceChildren = (...nodes) => {
      node.children = [];
      for (const n of nodes) node.appendChild(n);
    };
    node.remove = () => {
      if (node.parent) node.parent.removeChild(node);
    };
    return node;
  };
  doc.createDocumentFragment = () => doc.createElement('#frag');
  doc.getElementById = (id) => ids[id] || null;

  const formEl = register('usage-form', 'form');
  const submitBtn = doc.createElement('button');
  register('usage-from', 'input');
  register('usage-to', 'input');
  register('usage-read', 'button');
  register('usage-month', 'button');
  register('usage-save', 'button');
  register('usage-more', 'button');
  register('usage-status', 'p');
  register('usage-budget', 'form');
  register('usage-provider', 'select');
  register('usage-limit', 'input');
  register('usage-balance', 'p');
  register('usage-budget-note', 'p');
  register('usage-remove', 'button');
  register('usage-analytics', 'section').hidden = true;
  register('usage-kpi-tokens', 'strong');
  register('usage-kpi-cache-rate', 'strong');
  register('usage-kpi-cost', 'strong');
  register('usage-kpi-savings', 'strong');
  register('usage-pricing-note', 'p');
  register('usage-model-rows', 'tbody');
  register('usage-results', 'div').hidden = true;
  register('usage-head', 'tr');
  register('usage-rows', 'tbody');

  const sampleRows = [
    {
      day: '2026-11-20',
      provider: 'openai-api',
      model: 'gpt-4o',
      reported_rows: 1,
      unreported_rows: 0,
      input: 100_000,
      output: 50_000,
      cache_read: 100_000,
      cache_write: 0,
      total_tokens: 250_000,
      missing_total_rows: 0,
    },
    {
      day: '2026-11-20',
      provider: 'openai-codex',
      model: 'gpt-5',
      reported_rows: 1,
      unreported_rows: 0,
      input: 20_000,
      output: 10_000,
      cache_read: 0,
      cache_write: 0,
      total_tokens: 30_000,
      missing_total_rows: 0,
    },
    {
      day: '2026-11-20',
      provider: 'local-openai',
      model: 'llama-3',
      reported_rows: 1,
      unreported_rows: 0,
      input: 10_000,
      output: 5_000,
      cache_read: 0,
      cache_write: 0,
      total_tokens: 15_000,
      missing_total_rows: 0,
    },
    {
      day: '2026-11-20',
      provider: 'anthropic-api',
      model: 'custom-experimental',
      reported_rows: 1,
      unreported_rows: 0,
      input: 1_000,
      output: 1_000,
      cache_read: 0,
      cache_write: 0,
      total_tokens: 2_000,
      missing_total_rows: 0,
    },
  ];

  const win = {
    listeners: {},
    addEventListener(name, fn) {
      (this.listeners[name] ||= []).push(fn);
    },
    Option: function Option(text, value) {
      this.text = text;
      this.value = value;
    },
    chrome: {
      storage: {
        local: {
          getKeys: async () => [],
          get: async () => ({}),
          set: async () => {},
          remove: async () => {},
        },
        onChanged: {
          addListener() {},
          removeListener() {},
        },
      },
    },
    URL: { createObjectURL: () => 'blob:1', revokeObjectURL() {} },
    setTimeout: () => 1,
    naruApi: async () => ({
      status: 200,
      json: { rows: sampleRows, partial: false, duplicate_rows_skipped: 0 },
    }),
  };

  mount(doc, win);
  assert.equal(ids['usage-analytics'].hidden, true);

  // Month button triggers current-month report + refreshes provider budget selector choices
  await ids['usage-month'].fire('click');
  assert.equal(ids['usage-analytics'].hidden, false);
  assert.equal(ids['usage-kpi-tokens'].textContent, '297,000');
  assert.equal(ids['usage-kpi-cache-rate'].textContent, '43.3%');
  assert.equal(ids['usage-kpi-cost'].textContent, '$0.88');
  assert.equal(ids['usage-kpi-savings'].textContent, '$0.13');
  assert.equal(
    ids['usage-pricing-note'].textContent,
    '공식 정가표 기반 참고용 추정치이며 실제 공급자 청구서와 다를 수 있습니다. 구독 계정(Codex·Claude)은 별도 API 과금 대상이 아닙니다.'
  );

  const modelRowsText = ids['usage-model-rows'].children.map((tr) =>
    tr.children.map((td) => td.textContent)
  );
  assert.deepEqual(modelRowsText, [
    ['openai-api', 'gpt-4o', '50.0%', '$0.88', '$0.13', '참고 정가'],
    ['openai-codex', 'gpt-5', '0.0%', '—', '—', '구독 포함'],
    ['local-openai', 'llama-3', '0.0%', '$0.00', '$0.00', '로컬 $0'],
    ['anthropic-api', 'custom-experimental', '0.0%', '—', '—', '단가 미등록'],
  ]);

  const providerValues = ids['usage-provider'].children.map((opt) => opt.value);
  for (const p of [
    'anthropic-api',
    'claude-code',
    'gemini-api',
    'local-openai',
    'openai-api',
    'openai-codex',
  ]) {
    assert.ok(providerValues.includes(p), `expected provider option ${p}`);
  }

  // Changing date input invalidates analytics state cleanly
  await ids['usage-from'].fire('input');
  assert.equal(ids['usage-analytics'].hidden, true);
  assert.equal(ids['usage-kpi-tokens'].textContent, '');
  assert.equal(ids['usage-model-rows'].children.length, 0);
});

test('customPriceKey, parseCustomPriceRate, and normalizeCustomPricingMap validate bounds and sanitize entries', () => {
  assert.equal(CUSTOM_PRICING_STORAGE_KEY, 'naru.usage.customPricing.v1');
  assert.equal(customPriceKey(' OpenAI-API ', ' GPT-4O '), 'openai-api::gpt-4o');
  assert.equal(customPriceKey('', 'gpt-4o'), '');
  assert.equal(customPriceKey('openai-api', ''), '');
  assert.equal(customPriceKey('bad::prov', 'model'), '');
  assert.equal(customPriceKey('openai-api\n', 'gpt-4o'), '');

  assert.equal(parseCustomPriceRate(0), 0);
  assert.equal(parseCustomPriceRate('0'), 0);
  assert.equal(parseCustomPriceRate(' 2.50 '), 2.5);
  assert.equal(parseCustomPriceRate('.25'), 0.25);
  assert.equal(parseCustomPriceRate(10000), 10000);
  for (const bad of ['', '   ', '-0.1', -1, NaN, Infinity, -Infinity, '10000.01', 10001, '1e3', 'abc', null, undefined, {}]) {
    assert.throws(() => parseCustomPriceRate(bad));
  }

  const huge = {
    'bad-no-sep': { input: 1, output: 2 },
    'openai-api::bad\u0007': { input: 1, output: 2 },
    'openai-api::neg': { input: -1, output: 2 },
    'openai-api::arr': [1, 2],
    ' OpenAI-API :: GPT-E2E-Custom ': { input: '1.5', output: 6 },
  };
  for (let i = 0; i < 70; i++) {
    huge[`prov::m${i}`] = { input: 1, output: 2, cacheRead: 0.5, cacheWrite: 0 };
  }
  const normalized = normalizeCustomPricingMap(huge);
  const keys = Object.keys(normalized);
  assert.equal(keys.length, 64);
  assert.deepEqual(normalized['openai-api::gpt-e2e-custom'], {
    input: 1.5,
    output: 6,
    cacheRead: 0,
    cacheWrite: 0,
  });
  assert.equal(normalized['bad-no-sep'], undefined);
  assert.equal(normalized['openai-api::neg'], undefined);
  assert.deepEqual(normalizeCustomPricingMap(null), {});
  assert.deepEqual(normalizeCustomPricingMap([]), {});
});

test('lookupReferencePricing and summarizeUsageAnalytics apply custom pricing overrides cleanly', () => {
  const customMap = normalizeCustomPricingMap({
    'openai-api::gpt-4o': { input: 5, output: 20, cacheRead: 1, cacheWrite: 0 },
    'anthropic-api::custom-experimental': { input: 4, output: 12, cacheRead: 0.4, cacheWrite: 5 },
  });

  // Custom entry overrides built-in pricing and fills unknown models
  assert.deepEqual(lookupReferencePricing('openai-api', 'gpt-4o', customMap), {
    input: 5,
    output: 20,
    cacheRead: 1,
    cacheWrite: 0,
    source: 'custom',
  });
  assert.deepEqual(lookupReferencePricing('anthropic-api', 'custom-experimental', customMap), {
    input: 4,
    output: 12,
    cacheRead: 0.4,
    cacheWrite: 5,
    source: 'custom',
  });
  // Unmatched built-in, local, and subscription retain exact previous behavior
  assert.equal(lookupReferencePricing('openai-api', 'gpt-4.1', customMap).source, undefined);
  assert.equal(lookupReferencePricing('openai-codex', 'gpt-5', customMap), null);
  assert.deepEqual(lookupReferencePricing('local-openai', 'llama', customMap), {
    input: 0,
    output: 0,
    cacheRead: 0,
    cacheWrite: 0,
  });

  const rows = [
    { day: '2026-11-20', provider: 'anthropic-api', model: 'custom-experimental', input: 500_000, output: 250_000, cache_read: 500_000, cache_write: 100_000, total_tokens: 1_350_000 },
    { day: '2026-11-20', provider: 'openai-codex', model: 'gpt-5', input: 1000, output: 500, cache_read: 0, cache_write: 0, total_tokens: 1500 },
  ];
  const summary = summarizeUsageAnalytics(rows, customMap);
  // cost = (0.5*4 + 0.25*12 + 0.5*0.4 + 0.1*5) = 2 + 3 + 0.2 + 0.5 = 5.7
  // savings = 0.5 * (4 - 0.4) = 1.8
  assert.ok(Math.abs(summary.estimatedCostUsd - 5.7) < 1e-12);
  assert.ok(Math.abs(summary.estimatedCacheSavingsUsd - 1.8) < 1e-12);
  assert.equal(summary.unpricedRowCount, 1);
  assert.deepEqual(
    summary.byProviderModel.map((e) => [e.provider, e.model, e.pricing_status]),
    [
      ['anthropic-api', 'custom-experimental', 'custom'],
      ['openai-codex', 'gpt-5', 'subscription'],
    ]
  );
});

test('mount persists custom pricing in chrome.storage.local, syncs via onChanged, recalculates live, and cleans up on pagehide', async () => {
  const doc = makeDoc();
  const ids = {};
  const register = (id, tag = 'div') => {
    const el = doc.createElement(tag);
    el.id = id;
    el.replaceChildren = (...nodes) => {
      el.children = [];
      for (const n of nodes) el.appendChild(n);
    };
    el.remove = () => {
      if (el.parent) el.parent.removeChild(el);
    };
    el.querySelector = () => submitBtn;
    el.requestSubmit = () => formEl.fire('submit');
    ids[id] = el;
    return el;
  };
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const node = origCreate(tag);
    node.replaceChildren = (...nodes) => {
      node.children = [];
      for (const n of nodes) node.appendChild(n);
    };
    node.remove = () => {
      if (node.parent) node.parent.removeChild(node);
    };
    return node;
  };
  doc.createDocumentFragment = () => doc.createElement('#frag');
  doc.getElementById = (id) => ids[id] || null;

  const formEl = register('usage-form', 'form');
  const submitBtn = doc.createElement('button');
  register('usage-from', 'input');
  register('usage-to', 'input');
  register('usage-read', 'button');
  register('usage-month', 'button');
  register('usage-save', 'button');
  register('usage-more', 'button');
  register('usage-status', 'p');
  register('usage-budget', 'form');
  register('usage-provider', 'select');
  register('usage-limit', 'input');
  register('usage-balance', 'p');
  register('usage-budget-note', 'p');
  register('usage-remove', 'button');
  register('usage-analytics', 'section').hidden = true;
  register('usage-kpi-tokens', 'strong');
  register('usage-kpi-cache-rate', 'strong');
  register('usage-kpi-cost', 'strong');
  register('usage-kpi-savings', 'strong');
  register('usage-pricing-note', 'p');
  register('usage-model-rows', 'tbody');
  register('usage-custom-pricing-box', 'details');
  register('usage-custom-pricing-form', 'form');
  register('usage-custom-provider', 'input');
  register('usage-custom-model', 'input');
  register('usage-custom-input', 'input');
  register('usage-custom-output', 'input');
  register('usage-custom-cache-read', 'input');
  register('usage-custom-cache-write', 'input');
  register('usage-custom-save', 'button');
  register('usage-custom-status', 'p');
  register('usage-custom-list', 'ul');
  register('usage-results', 'div').hidden = true;
  register('usage-head', 'tr');
  register('usage-rows', 'tbody');

  const backing = {};
  const storageListeners = new Set();
  const win = {
    listeners: {},
    addEventListener(name, fn) {
      (this.listeners[name] ||= []).push(fn);
    },
    Option: function Option(text, value) {
      this.text = text;
      this.value = value;
    },
    chrome: {
      storage: {
        local: {
          getKeys: async () => Object.keys(backing),
          get: async (keys) => {
            const arr = Array.isArray(keys) ? keys : [keys];
            const res = {};
            for (const k of arr) if (k in backing) res[k] = backing[k];
            return res;
          },
          set: async (items) => {
            const changes = {};
            for (const [k, v] of Object.entries(items)) {
              changes[k] = { oldValue: backing[k], newValue: v };
              backing[k] = v;
            }
            for (const fn of storageListeners) fn(changes, 'local');
          },
          remove: async (k) => {
            delete backing[k];
          },
        },
        onChanged: {
          addListener(fn) {
            storageListeners.add(fn);
          },
          removeListener(fn) {
            storageListeners.delete(fn);
          },
        },
      },
    },
    URL: { createObjectURL: () => 'blob:1', revokeObjectURL() {} },
    setTimeout: () => 1,
    naruApi: async () => ({
      status: 200,
      json: {
        rows: [
          {
            day: '2026-11-20',
            provider: 'openai-api',
            model: 'gpt-e2e-custom',
            reported_rows: 1,
            unreported_rows: 0,
            input: 1_000_000,
            output: 500_000,
            cache_read: 500_000,
            cache_write: 0,
            total_tokens: 2_000_000,
            missing_total_rows: 0,
          },
        ],
        partial: false,
        duplicate_rows_skipped: 0,
      },
    }),
  };

  mount(doc, win);
  // Wait microtasks for initial storage load
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(ids['usage-custom-list'].children.length, 1);
  assert.equal(ids['usage-custom-list'].children[0].textContent, '등록된 사용자 단가가 없습니다.');

  // Load usage report -> initially unknown pricing
  await ids['usage-form'].fire('submit');
  assert.equal(ids['usage-kpi-cost'].textContent, '—');
  assert.equal(ids['usage-model-rows'].children[0].children[5].textContent, '단가 미등록');

  // Invalid input rejects cleanly
  ids['usage-custom-provider'].value = 'openai-api';
  ids['usage-custom-model'].value = 'gpt-e2e-custom';
  ids['usage-custom-input'].value = '-5';
  ids['usage-custom-output'].value = '4';
  await ids['usage-custom-pricing-form'].fire('submit');
  assert.match(ids['usage-custom-status'].textContent, /0 이상/);
  assert.equal(backing[CUSTOM_PRICING_STORAGE_KEY], undefined);

  // Valid save persists and immediately recalculates analytics
  ids['usage-custom-provider'].value = 'openai-api';
  ids['usage-custom-model'].value = 'gpt-e2e-custom';
  ids['usage-custom-input'].value = '2';
  ids['usage-custom-output'].value = '8';
  ids['usage-custom-cache-read'].value = '0.5';
  ids['usage-custom-cache-write'].value = '';
  await ids['usage-custom-pricing-form'].fire('submit');

  assert.equal(ids['usage-custom-status'].textContent, '사용자 단가를 저장했습니다.');
  assert.deepEqual(backing[CUSTOM_PRICING_STORAGE_KEY], {
    'openai-api::gpt-e2e-custom': { input: 2, output: 8, cacheRead: 0.5, cacheWrite: 0 },
  });
  // Cost = 1*2 + 0.5*8 + 0.5*0.5 = 2 + 4 + 0.25 = $6.25; Savings = 0.5 * (2 - 0.5) = $0.75
  assert.equal(ids['usage-kpi-cost'].textContent, '$6.25');
  assert.equal(ids['usage-kpi-savings'].textContent, '$0.75');
  assert.equal(ids['usage-model-rows'].children[0].children[5].textContent, '사용자 단가');

  // Live sync via chrome.storage.onChanged updates analytics immediately
  for (const fn of storageListeners) {
    fn(
      {
        [CUSTOM_PRICING_STORAGE_KEY]: {
          newValue: {
            'openai-api::gpt-e2e-custom': { input: 4, output: 10, cacheRead: 1, cacheWrite: 0 },
          },
        },
      },
      'local'
    );
  }
  // Cost = 1*4 + 0.5*10 + 0.5*1 = 9.50; Savings = 0.5 * (4 - 1) = 1.50
  assert.equal(ids['usage-kpi-cost'].textContent, '$9.50');
  assert.equal(ids['usage-kpi-savings'].textContent, '$1.50');

  // Click remove button -> updates storage & restores unpriced status
  const removeBtn = ids['usage-custom-list'].children[0].children.find(
    (c) => c.tagName === 'BUTTON' && c.getAttribute('data-role') === 'usage-custom-remove'
  );
  assert.ok(removeBtn);
  await removeBtn.fire('click');
  assert.deepEqual(backing[CUSTOM_PRICING_STORAGE_KEY], {});
  assert.equal(ids['usage-kpi-cost'].textContent, '—');
  assert.equal(ids['usage-model-rows'].children[0].children[5].textContent, '단가 미등록');

  // pagehide (non-persisted) removes storage listener
  assert.equal(storageListeners.size, 1);
  for (const fn of win.listeners.pagehide || []) fn({ persisted: false });
  assert.equal(storageListeners.size, 0);
});
