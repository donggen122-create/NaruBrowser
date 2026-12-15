'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ACTIVITY_SUMMARY_PATH = path.join(
  __dirname,
  '..',
  '..',
  'cef-host',
  'extension',
  'activity_summary.js'
);
const ActivitySummary = require(ACTIVITY_SUMMARY_PATH);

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

test('activity_summary.js passes static hygiene checks and exports both CommonJS and globalThis', () => {
  const src = fs.readFileSync(ACTIVITY_SUMMARY_PATH, 'utf8');
  const FORBIDDEN_SINKS =
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;
  const FORBIDDEN_CHILDREN_METHODS =
    /\.children\s*\.\s*(map|forEach|filter|find|some)\s*\(/;
  const FORBIDDEN_API_PATH = /\/v1\//;

  assert.equal(FORBIDDEN_SINKS.test(src), false);
  assert.equal(FORBIDDEN_CHILDREN_METHODS.test(src), false);
  assert.equal(FORBIDDEN_API_PATH.test(src), false);
  assert.equal(globalThis.NaruActivitySummary, ActivitySummary);
});

test('renders privacy badge, defaults include_ocr to false, strips BiDi, excludes per-item origin, and hands off edited draft only on trusted click', async () => {
  const doc = makeRichDoc();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };

  const requests = [];
  const sentDrafts = [];

  const ctrl = ActivitySummary.createActivitySummaryController({
    win,
    doc,
    container,
    maxItems: 16,
    requestDigest: async (payload) => {
      requests.push(payload);
      const excluded = new Set(payload.excluded_origins || []);
      const allItems = [
        {
          origin: 'https://docs.example.com',
          title: 'Rust\u202E Docs\u0007',
          visited_at_unix: 1_730_000_100,
          scrubbed_ocr_snippet: payload.include_ocr ? 'OCR\u202E line 1\nline 2' : undefined,
        },
        {
          origin: 'https://news.example.org',
          title: 'Daily Briefing',
          visited_at_unix: 1_730_000_200,
        },
      ].filter((item) => !excluded.has(item.origin));

      return {
        ok: true,
        digest: {
          generated_at_unix: 1_730_000_500,
          included_count: allItems.length,
          excluded_private_count: 2,
          excluded_sensitive_count: 3 + excluded.size,
          items: allItems,
          editable_prompt_draft: `<untrusted_activity_digest>\n${allItems.map((i) => i.title).join('\n')}\n</untrusted_activity_digest>`,
        },
      };
    },
    onSendDraft: async (editedText) => {
      sentDrafts.push(editedText);
    },
  });

  // Default state: include_ocr === false, never auto-sends or auto-fetches without trusted gesture
  assert.equal(ctrl.getState().includeOcr, false);
  assert.equal(requests.length, 0);
  assert.equal(sentDrafts.length, 0);

  // Trusted refresh sends build_digest with include_ocr: false and NEVER sends client-forged samples
  const digest = await ctrl.refreshDigest({ isTrusted: true });
  assert.ok(digest);
  assert.deepEqual(requests[0], {
    action: 'build_digest',
    include_ocr: false,
    max_items: 16,
    excluded_origins: [],
  });
  assert.equal('samples' in requests[0], false);

  const rendered = collectText(container);
  assert.match(rendered, /비공개 창 제외: 2건 · 민감 페이지 제외: 3건/);
  assert.match(rendered, /Rust Docs/);
  assert.equal(rendered.includes('\u202E'), false);
  assert.equal(rendered.includes('\u0007'), false);

  // Toggle OCR on via trusted event and refresh
  assert.equal(ctrl.setIncludeOcr(true, { isTrusted: true }), true);
  await ctrl.refreshDigest({ isTrusted: true });
  assert.equal(requests[1].include_ocr, true);
  const renderedWithOcr = collectText(container);
  assert.match(renderedWithOcr, /OCR line 1/);
  assert.equal(renderedWithOcr.includes('\u202E'), false);

  // Exclude one item origin -> sends updated excluded_origins to host
  await ctrl.excludeOrigin('https://docs.example.com', { isTrusted: true });
  assert.deepEqual(requests[2].excluded_origins, ['https://docs.example.com']);
  assert.equal(ctrl.getState().digest.included_count, 1);

  // Edit draft textarea and hand off explicitly
  const textarea = ctrl.getDraftTextarea();
  textarea.value = '사용자 편집 요약:\nDaily Briefing\u202E';
  const sent = await ctrl.sendDraftToChat({ isTrusted: true });
  assert.equal(sent, true);
  assert.deepEqual(sentDrafts, ['사용자 편집 요약:\nDaily Briefing']);
});

test('blocks untrusted events and inactive userActivation on refresh, OCR toggle, exclude, and send', async () => {
  const doc = makeRichDoc();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  const requests = [];
  const sentDrafts = [];

  const ctrl = ActivitySummary.createActivitySummaryController({
    win,
    doc,
    container,
    requestDigest: async (payload) => {
      requests.push(payload);
      return {
        ok: true,
        generated_at_unix: 100,
        included_count: 0,
        excluded_private_count: 0,
        excluded_sensitive_count: 0,
        items: [],
        editable_prompt_draft: '<untrusted_activity_digest>\n</untrusted_activity_digest>',
      };
    },
    onSendDraft: async (text) => {
      sentDrafts.push(text);
    },
  });

  ctrl.getDraftTextarea().value = 'Edited draft';

  // Untrusted events
  assert.equal(await ctrl.refreshDigest({ isTrusted: false }), null);
  assert.equal(ctrl.setIncludeOcr(true, { isTrusted: false }), false);
  assert.equal(await ctrl.excludeOrigin('https://example.com', { isTrusted: false }), null);
  assert.equal(await ctrl.sendDraftToChat({ isTrusted: false }), false);

  // Trusted event but inactive userActivation
  win.navigator.userActivation.isActive = false;
  assert.equal(await ctrl.refreshDigest({ isTrusted: true }), null);
  assert.equal(ctrl.setIncludeOcr(true, { isTrusted: true }), false);
  assert.equal(await ctrl.excludeOrigin('https://example.com', { isTrusted: true }), null);
  assert.equal(await ctrl.sendDraftToChat({ isTrusted: true }), false);

  assert.equal(requests.length, 0);
  assert.equal(sentDrafts.length, 0);
  assert.equal(ctrl.getState().includeOcr, false);
});

test('v1.4.0 refreshOcrSettings works without user activation, shares live revision, and resets stale cached revision on error', async () => {
  const doc = makeRichDoc();
  const container = doc.createElement('div');
  const win = { navigator: { userActivation: { isActive: true } } };
  const calls = [];
  let cachedRevision = '10';
  let hostRevision = '10';
  let ocrEnabled = false;
  let failOnce = true;

  const ctrl = ActivitySummary.createActivitySummaryController({
    win,
    doc,
    container,
    requestDigest: async () => ({
      ok: true,
      generated_at_unix: 100,
      included_count: 0,
      excluded_private_count: 0,
      excluded_sensitive_count: 0,
      items: [],
      editable_prompt_draft: '',
    }),
    getRevision: () => cachedRevision,
    onSettingsChanged: (next) => {
      if (next && next.revision) cachedRevision = next.revision;
    },
    requestSettings: async (payload) => {
      calls.push(payload);
      if (payload.op === 'view') {
        return {
          ok: true,
          revision: hostRevision,
          ocr_enabled: ocrEnabled,
          ocr_available: true,
          ocr_snippet_count: 2,
        };
      }
      if (payload.op === 'set_ocr_enabled') {
        if (failOnce) {
          failOnce = false;
          throw new Error('설정이 변경되었습니다.');
        }
        hostRevision = String(Number(hostRevision) + 1);
        ocrEnabled = Boolean(payload.enabled);
        return {
          ok: true,
          revision: hostRevision,
          ocr_enabled: ocrEnabled,
          ocr_available: true,
          ocr_snippet_count: ocrEnabled ? 2 : 0,
        };
      }
      return { ok: true, revision: hostRevision };
    },
  });

  // Read-only refresh succeeds with no synthetic click event.
  const view = await ctrl.refreshOcrSettings();
  assert.equal(view.ocr_available, true);
  assert.equal(ctrl.getState().ocrAvailable, true);
  assert.equal(ctrl.getState().ocrSnippetCount, 2);

  // External revision advance via shared context-activity controller is picked up automatically.
  cachedRevision = '15';
  assert.equal(await ctrl.setOcrEnabled(true, { isTrusted: true }), false);
  assert.equal(calls.at(-1).revision, '15');

  // After failure (e.g., cross-tab host revision change where cachedRevision is still '15'),
  // retry forces op:'view' refresh, updates cachedRevision via onSettingsChanged, and succeeds.
  hostRevision = '16';
  assert.equal(await ctrl.setOcrEnabled(true, { isTrusted: true }), true);
  assert.equal(calls.at(-2).op, 'view');
  assert.equal(calls.at(-1).op, 'set_ocr_enabled');
  assert.equal(calls.at(-1).revision, '16');
  assert.equal(cachedRevision, '17');
  assert.equal(ctrl.getState().ocrEnabled, true);
});
