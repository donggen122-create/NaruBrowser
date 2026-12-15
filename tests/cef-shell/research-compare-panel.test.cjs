'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const RC_PATH = path.join(__dirname, '..', '..', 'cef-host', 'extension', 'research_compare_panel.js');
const RC = require(RC_PATH);

function makeRichDoc() {
  const doc = D.makeDoc();
  const baseCreate = doc.createElement;
  doc.createElement = (tag) => {
    const node = baseCreate(tag);
    node.append = function (...children) {
      for (const child of children) {
        if (child !== undefined && child !== null) this.appendChild(child);
      }
    };
    node.replaceChildren = function (...children) {
      for (const existing of [...this.children]) {
        this.removeChild(existing);
      }
      for (const child of children) {
        if (child !== undefined && child !== null) this.appendChild(child);
      }
    };
    return node;
  };
  doc.body = doc.createElement('body');
  return doc;
}

test('sanitizeCsvCell neutralizes spreadsheet formula injection and control chars', () => {
  assert.equal(RC.sanitizeCsvCell('=CMD("calc")'), '"\'=CMD(""calc"")"');
  assert.equal(RC.sanitizeCsvCell('+1234'), '"\'+1234"');
  assert.equal(RC.sanitizeCsvCell('-SUM(A1:A2)'), '"\'-SUM(A1:A2)"');
  assert.equal(RC.sanitizeCsvCell('@evil'), '"\'@evil"');
  assert.equal(RC.sanitizeCsvCell('\t=1+1'), '"\'=1+1"');
  assert.equal(RC.sanitizeCsvCell('normal text'), '"normal text"');
});

test('buildCompareMarkdown and buildCompareCsv render rows fallback cleanly', () => {
  const report = {
    rows: [
      {
        topic: 'Latency | P99',
        status: 'conflict',
        conflict: true,
        summary: 'Differs across specs',
        claims: [
          { citation_label: '[S1]', citation_url: 'https://a.example', excerpt: '=42ms' },
          { citation_label: '[S2]', citation_url: 'https://b.example', excerpt: '120ms' },
        ],
      },
    ],
  };
  const md = RC.buildCompareMarkdown(report, 'Compare p99');
  assert.ok(md.includes('Latency \\| P99'));
  assert.ok(md.includes('[S1]'));
  const csv = RC.buildCompareCsv(report);
  assert.ok(csv.startsWith('topic,status,conflict,summary,citations,excerpts'));
  assert.ok(csv.includes('"[S1] =42ms | [S2] 120ms"'));
});

test('createResearchComparePanel loads open tabs, previews, compares, and sends to chat', async () => {
  const doc = makeRichDoc();
  const container = doc.createElement('div');
  const calls = [];
  const sentToChat = [];

  const panel = RC.createResearchComparePanel({
    doc,
    win: D.fakeWin(),
    container,
    isPrivate: false,
    onSendToChat: (md) => sentToChat.push(md),
    requestCompare: async (payload) => {
      calls.push(payload);
      if (payload.action === 'list_tabs') {
        return {
          ok: true,
          tabs: [
            { tab_id: 11, title: 'Spec Alpha', url: 'https://alpha.example/spec', active: true },
            { tab_id: 12, title: 'Spec Beta', url: 'https://beta.example/spec', active: false },
          ],
        };
      }
      if (payload.action === 'preview') {
        return {
          ok: true,
          preview: {
            included_count: payload.sources.length,
            excluded_count: 0,
            items: payload.sources.map((s, i) => ({
              source_id: `S${i + 1}`,
              title: s.title || `Source ${i + 1}`,
              citation_url: s.url || 'https://example.invalid',
              char_count: String(s.content_text || '').length,
              included: true,
            })),
          },
        };
      }
      if (payload.action === 'compare') {
        return {
          ok: true,
          report: {
            preview: {
              included_count: payload.sources.length,
              excluded_count: 0,
              items: payload.sources.map((s, i) => ({
                source_id: `S${i + 1}`,
                title: s.title || `Source ${i + 1}`,
                citation_url: s.url || 'https://example.invalid',
                char_count: String(s.content_text || '').length,
                included: true,
              })),
            },
            rows: [
              {
                topic: 'TLS',
                status: 'verified',
                conflict: false,
                summary: 'Both enforce TLS 1.3',
                claims: [{ citation_label: '[1]', citation_url: 'https://alpha.example/spec', excerpt: 'TLS 1.3 required' }],
              },
              {
                topic: 'Cache TTL',
                status: 'conflict',
                conflict: true,
                summary: 'Alpha=60s vs Beta=300s',
                claims: [],
              },
            ],
            warnings: ['상충 1건 발견'],
            markdown: '| TLS | verified |\n',
            csv: 'topic,status,conflict,summary,citations,excerpts\n"TLS","verified","false","Both enforce TLS 1.3","[1]","TLS 1.3 required"\n',
          },
        };
      }
      return { ok: false, error: 'unexpected action' };
    },
  });

  const tabs = await panel.loadOpenTabs();
  assert.equal(tabs.length, 2);
  assert.equal(
    panel.addSource({
      kind: 'reader_extract',
      title: 'Missing URL Note',
      content_text: 'Should be rejected without http(s) URL.',
    }),
    false
  );
  assert.ok(panel.addSource({
    kind: 'pdf_document',
    title: 'Whitepaper.pdf',
    url: 'https://alpha.example/wp.pdf',
    page_label: 'p.4',
    content_text: 'TLS 1.3 is required for all peers.',
  }));
  assert.ok(panel.addSource({
    kind: 'reader_extract',
    title: 'Notes',
    url: 'https://beta.example/notes',
    content_text: 'Cache TTL is 300s in Beta.',
  }));

  const previewReply = await panel.preview();
  assert.equal(previewReply.included_count, 2);
  assert.equal(D.one(container, 'rc-preview-box').hidden, false);

  const cmpReply = await panel.compare();
  assert.equal(cmpReply.rows.length, 2);
  assert.equal(calls.some((c) => c.action === 'compare'), true);
  assert.equal(D.one(container, 'rc-citations').children.length, 2);

  const sendBtn = D.one(container, 'rc-send-chat');
  await sendBtn.click();
  assert.equal(sentToChat.length, 1);
  assert.ok(sentToChat[0].includes('| TLS | verified |'));
});

test('createResearchComparePanel fails closed in OTR private mode and has zero /v1/ literals', async () => {
  const doc = makeRichDoc();
  const container = doc.createElement('div');
  const calls = [];
  const panel = RC.createResearchComparePanel({
    doc,
    win: D.fakeWin(),
    container,
    isPrivate: true,
    requestCompare: async (payload) => {
      calls.push(payload);
      return { ok: true };
    },
  });
  await panel.loadOpenTabs();
  await panel.compare();
  assert.equal(calls.length, 0);
  const src = fs.readFileSync(RC_PATH, 'utf8');
  assert.equal(/\/v1\//.test(src), false);
});

test('Track AB-2: parseCitationPageNumber, buildCitationJumpUrl, and interactive PDF [p.N] click-to-jump', async () => {
  assert.equal(RC.parseCitationPageNumber('[S1 p.14]'), 14);
  assert.equal(RC.parseCitationPageNumber('p.14'), 14);
  assert.equal(RC.parseCitationPageNumber('p14'), 14);
  assert.equal(RC.parseCitationPageNumber('14쪽'), 14);
  assert.equal(RC.parseCitationPageNumber('page 14'), 14);
  assert.equal(RC.parseCitationPageNumber('p.0'), null);
  assert.equal(RC.parseCitationPageNumber('p.100000'), null);
  assert.equal(RC.parseCitationPageNumber('[S1]'), null);

  assert.equal(
    RC.buildCitationJumpUrl('https://alpha.example/wp.pdf#old', 14),
    'https://alpha.example/wp.pdf#page=14'
  );
  assert.equal(RC.buildCitationJumpUrl('http://localhost:8080/doc.pdf', null), 'http://localhost:8080/doc.pdf');
  assert.equal(RC.buildCitationJumpUrl('javascript:alert(1)', 5), null);
  assert.equal(RC.buildCitationJumpUrl('file:///C:/paper.pdf', 5), null);
  assert.equal(RC.buildCitationJumpUrl('data:text/html,hi', 5), null);
  assert.equal(RC.buildCitationJumpUrl('pdf:local', 5), null);

  const doc = makeRichDoc();
  const container = doc.createElement('div');
  const opened = [];
  const panel = RC.createResearchComparePanel({
    doc,
    win: D.fakeWin(),
    container,
    isPrivate: false,
    onOpenCitation: (info) => opened.push(info),
    requestCompare: async (payload) => {
      if (payload.action === 'compare') {
        return {
          ok: true,
          report: {
            preview: {
              included_count: 1,
              excluded_count: 0,
              items: [
                {
                  source_id: 'S1',
                  kind: 'pdf_document',
                  title: 'Spec.pdf',
                  citation_url: 'https://alpha.example/wp.pdf',
                  page_label: 'p.14',
                  char_count: 30,
                  included: true,
                },
              ],
            },
            rows: [
              {
                topic: 'Throughput',
                status: 'verified',
                conflict: false,
                summary: '10k RPS',
                claims: [
                  {
                    source_id: 'S1',
                    citation_label: '[S1 p.14]',
                    citation_url: 'https://alpha.example/wp.pdf',
                    excerpt: 'Sustains 10k RPS',
                  },
                ],
              },
            ],
          },
        };
      }
      return { ok: true, tabs: [] };
    },
  });

  panel.addSource({
    kind: 'pdf_document',
    title: 'Spec.pdf',
    url: 'https://alpha.example/wp.pdf',
    page_label: 'p.14',
    content_text: 'Sustains 10k RPS under load.',
  });
  await panel.compare();

  const jumpBtns = D.byRole(container, 'rc-citation-jump');
  assert.ok(jumpBtns.length >= 2);
  await jumpBtns[0].click();
  assert.equal(opened.length, 1);
  assert.equal(opened[0].pageNumber, 14);
  assert.equal(opened[0].jumpUrl, 'https://alpha.example/wp.pdf#page=14');
  assert.equal(opened[0].sourceId, 'S1');
  assert.match(D.one(container, 'rc-status').textContent, /14쪽/);
});
