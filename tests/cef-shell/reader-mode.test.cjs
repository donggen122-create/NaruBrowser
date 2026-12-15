'use strict';
// Unit tests for Pure-DOM Reader Mode overlay view (P7-3 Track B).
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const READER_JS = path.join(__dirname, '..', '..', 'cef-host', 'extension', 'reader.js');
const READER_HTML = path.join(__dirname, '..', '..', 'cef-host', 'extension', 'reader.html');
const { mountReaderView, toMarkdown, safeMarkdownFileName } = require(READER_JS);

test('reader.js & reader.html contain zero forbidden HTML sinks or inline scripts/styles', () => {
  const jsSrc = fs.readFileSync(READER_JS, 'utf8');
  assert.ok(
    !/\b(innerHTML|outerHTML|insertAdjacentHTML|document\s*\.\s*write|DOMParser|cssText)\b/.test(jsSrc),
    'reader.js must contain zero HTML/CSS injection sinks'
  );
  const htmlSrc = fs.readFileSync(READER_HTML, 'utf8');
  assert.ok(!/<script\b[^>]*>[^<]+<\/script>/.test(htmlSrc), 'no inline script in reader.html');
  assert.ok(!/<style\b/i.test(htmlSrc), 'no inline <style> block in reader.html');
  assert.ok(!/\sstyle\s*=/i.test(htmlSrc), 'no inline style attribute in reader.html');
  assert.ok(/<meta\s+http-equiv="Content-Security-Policy"/i.test(htmlSrc), 'reader.html must enforce CSP meta');
  assert.ok(/<link\b[^>]*href="reader\.css"/.test(htmlSrc), 'reader.html must link reader.css');
  assert.ok(/<script\b[^>]*src="naru-api\.js"/.test(htmlSrc), 'reader.html must load naru-api.js');
  assert.ok(/<script\b[^>]*src="reader\.js"/.test(htmlSrc), 'reader.html must load reader.js');
  const extDir = path.dirname(READER_HTML);
  for (const m of htmlSrc.matchAll(/\b(?:href|src)="([^"]+)"/g)) {
    assert.ok(fs.existsSync(path.join(extDir, m[1])), `reader.html missing referenced asset: ${m[1]}`);
  }
});

test('mountReaderView renders heading, paragraph, quote, code, and list cleanly and clears DOM on exit', async () => {
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  const store = new Map();
  const win = {
    localStorage: {
      getItem: (k) => store.get(k) ?? null,
      setItem: (k, v) => { store.set(k, String(v)); },
    },
    addEventListener() {},
  };
  const container = doc.createElement('div');
  const calls = [];
  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    isPrivate: false,
    api: async (payload) => {
      calls.push(payload);
      if (payload.action === 'current') {
        return {
          ok: true,
          active: true,
          isPrivate: false,
          document: {
            title: '<script>악성 제목</script>',
            byline: '홍길동',
            site_name: 'Naru News',
            source_url: 'https://news.example/post',
            reading_time_mins: 3,
            word_count: 550,
            truncated: true,
            blocks: [
              { kind: 'heading', level: 2, text: '소제목' },
              { kind: 'paragraph', text: '본문 문단 <img onerror=alert(1)>' },
              { kind: 'quote', text: '인용문 텍스트' },
              { kind: 'code', text: 'fn main() {}' },
              { kind: 'list', ordered: true, items: ['첫째', '둘째'] },
            ],
          },
        };
      }
      return { ok: true, active: false };
    },
  });

  await view.refresh();
  const initialThemes = D.byRole(container, 'reader-theme');
  assert.equal(initialThemes.find((n) => n.getAttribute('data-theme-id') === 'light').getAttribute('aria-pressed'), 'true');
  assert.equal(initialThemes.find((n) => n.getAttribute('data-theme-id') === 'sepia').getAttribute('aria-pressed'), 'false');
  assert.equal(initialThemes.find((n) => n.getAttribute('data-theme-id') === 'dark').getAttribute('aria-pressed'), 'false');
  const initialSizes = D.byRole(container, 'reader-size');
  assert.equal(initialSizes.find((n) => n.getAttribute('data-size-id') === 'md').getAttribute('aria-pressed'), 'true');
  assert.equal(initialSizes.find((n) => n.getAttribute('data-size-id') === 'sm').getAttribute('aria-pressed'), 'false');
  assert.equal(initialSizes.find((n) => n.getAttribute('data-size-id') === 'lg').getAttribute('aria-pressed'), 'false');
  const groups = [];
  (function walk(node) {
    if (!node) return;
    if (typeof node.getAttribute === 'function' && node.getAttribute('role') === 'group') groups.push(node);
    for (const kid of node.children || []) walk(kid);
  })(container);
  assert.deepEqual(groups.map((g) => g.getAttribute('aria-label')), ['읽기 테마', '글자 크기', '글꼴', '본문 너비']);

  const article = D.one(container, 'reader-article');
  const fullText = D.text(article);
  assert.match(fullText, /<script>악성 제목<\/script>/);
  assert.match(fullText, /Naru News/);
  assert.match(fullText, /홍길동/);
  assert.match(fullText, /약 3분 읽기/);
  assert.match(fullText, /일부 축약됨/);
  assert.match(fullText, /소제목/);
  assert.match(fullText, /본문 문단 <img onerror=alert\(1\)>/);
  assert.match(fullText, /인용문 텍스트/);
  assert.match(fullText, /fn main\(\) \{\}/);
  assert.match(fullText, /첫째/);
  assert.match(fullText, /둘째/);

  // Theme & font size changes persist in normal window
  const lightBtn = D.byRole(container, 'reader-theme').find((n) => n.getAttribute('data-theme-id') === 'light');
  const darkBtn = D.byRole(container, 'reader-theme').find((n) => n.getAttribute('data-theme-id') === 'sepia');
  await darkBtn.click();
  const mdBtn = D.byRole(container, 'reader-size').find((n) => n.getAttribute('data-size-id') === 'md');
  const lgBtn = D.byRole(container, 'reader-size').find((n) => n.getAttribute('data-size-id') === 'lg');
  await lgBtn.click();
  assert.equal(darkBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(lightBtn.getAttribute('aria-pressed'), 'false');
  assert.equal(lgBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(mdBtn.getAttribute('aria-pressed'), 'false');
  assert.equal(doc.documentElement.getAttribute('data-theme'), 'sepia');
  assert.equal(doc.documentElement.getAttribute('data-font-size'), 'lg');
  assert.equal(store.get('naru.reader.theme'), 'sepia');
  assert.equal(store.get('naru.reader.fontSize'), 'lg');

  // Exit clears article DOM and posts exit action
  const exitBtn = D.all(container, (n) => typeof n.getAttribute === 'function' && n.getAttribute('data-action') === 'reader-exit')[0];
  await exitBtn.click();
  assert.equal(calls.at(-1).action, 'exit');
  assert.equal(article.children.length, 0);
});

test('mountReaderView never reads or writes localStorage when isPrivate is true', async () => {
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  let storageTouched = 0;
  const win = {
    localStorage: {
      getItem: () => { storageTouched += 1; return 'sepia'; },
      setItem: () => { storageTouched += 1; },
    },
    addEventListener() {},
  };
  const container = doc.createElement('div');
  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    isPrivate: true,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: true,
      document: {
        title: '비공개 기사',
        source_url: 'https://priv.example/a',
        reading_time_mins: 1,
        word_count: 10,
        truncated: false,
        blocks: [{ kind: 'paragraph', text: '내용' }],
      },
    }),
  });

  await view.refresh();
  const sepiaBtn = D.byRole(container, 'reader-theme').find((n) => n.getAttribute('data-theme-id') === 'sepia');
  await sepiaBtn.click();
  const lgBtn = D.byRole(container, 'reader-size').find((n) => n.getAttribute('data-size-id') === 'lg');
  await lgBtn.click();
  assert.equal(storageTouched, 0, 'OTR reader must never read or write persistent localStorage');
});

test('mountReaderView fail-closed production boot (omitted options.isPrivate & ?private=1 & pre-refresh clicks) never touches localStorage', async () => {
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  let storageTouched = 0;
  const win = {
    location: { search: '?win=2&private=1' },
    localStorage: {
      getItem: () => { storageTouched += 1; return 'sepia'; },
      setItem: () => { storageTouched += 1; },
    },
    addEventListener() {},
  };
  const container = doc.createElement('div');
  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: false, // Even if response tried false, URL ?private=1 keeps OTR locked
      document: {
        title: 'OTR 부트 격리',
        source_url: 'https://priv.example/boot',
        reading_time_mins: 1,
        word_count: 5,
        truncated: false,
        blocks: [{ kind: 'paragraph', text: '내용' }],
      },
    }),
  });

  const sepiaBtn = D.byRole(container, 'reader-theme').find((n) => n.getAttribute('data-theme-id') === 'sepia');
  await sepiaBtn.click();
  assert.equal(storageTouched, 0, 'pre-refresh click must fail-closed');
  await view.refresh();
  const lgBtn = D.byRole(container, 'reader-size').find((n) => n.getAttribute('data-size-id') === 'lg');
  await lgBtn.click();
  const serifBtn = D.byRole(container, 'reader-font').find((n) => n.getAttribute('data-font-id') === 'serif');
  await serifBtn.click();
  const wideBtn = D.byRole(container, 'reader-width').find((n) => n.getAttribute('data-width-id') === 'wide');
  await wideBtn.click();
  assert.equal(storageTouched, 0, 'URL ?private=1 must keep localStorage strictly isolated');
});

test('reader font/width controls, markdown export, print, and disabled state without document', async () => {
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  doc.body = doc.createElement('body');
  const store = new Map();
  let printCount = 0;
  let capturedBlobParts = null;
  let revokedUrl = null;
  const win = {
    localStorage: {
      getItem: (k) => store.get(k) ?? null,
      setItem: (k, v) => { store.set(k, String(v)); },
    },
    Blob: class FakeBlob {
      constructor(parts, opts) {
        this.parts = parts;
        this.opts = opts;
        capturedBlobParts = parts;
      }
    },
    URL: {
      createObjectURL: () => 'blob:naru-reader-1',
      revokeObjectURL: (u) => { revokedUrl = u; },
    },
    setTimeout: (fn) => {
      fn();
      return 1;
    },
    print: () => {
      printCount += 1;
    },
    addEventListener() {},
  };
  const container = doc.createElement('div');
  let retDoc = null;
  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    isPrivate: false,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: false,
      document: retDoc,
    }),
  });

  // No document loaded: export & print disabled
  assert.equal(D.one(container, 'reader-export-md').disabled, true);
  assert.equal(D.one(container, 'reader-print').disabled, true);

  retDoc = {
    title: 'CON: <기사/제목>',
    site_name: 'Naru Press',
    byline: '홍길동',
    source_url: 'https://news.example/p1',
    reading_time_mins: 2,
    word_count: 200,
    truncated: false,
    blocks: [
      { kind: 'heading', level: 2, text: '개요' },
      { kind: 'paragraph', text: '첫 문단' },
      { kind: 'quote', text: '인용 1줄\n인용 2줄' },
      { kind: 'code', text: '```js\nconst x = 1;\n```' },
      { kind: 'list', ordered: true, items: ['하나', '둘'] },
    ],
  };
  await view.refresh();
  assert.equal(D.one(container, 'reader-export-md').disabled, false);
  assert.equal(D.one(container, 'reader-print').disabled, false);

  const serifBtn = D.byRole(container, 'reader-font').find((n) => n.getAttribute('data-font-id') === 'serif');
  await serifBtn.click();
  assert.equal(serifBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(doc.documentElement.getAttribute('data-font-family'), 'serif');
  assert.equal(store.get('naru.reader.font'), 'serif');

  const narrowBtn = D.byRole(container, 'reader-width').find((n) => n.getAttribute('data-width-id') === 'narrow');
  await narrowBtn.click();
  assert.equal(narrowBtn.getAttribute('aria-pressed'), 'true');
  assert.equal(doc.documentElement.getAttribute('data-width'), 'narrow');
  assert.equal(store.get('naru.reader.width'), 'narrow');

  const md = toMarkdown(retDoc);
  assert.match(md, /^# CON: \\<기사\/제목\\>/);
  assert.match(md, /> 인용 1줄\n> 인용 2줄/);
  assert.match(md, /````\n```js\nconst x = 1;\n```\n````/);
  assert.match(md, /1\. 하나\n2\. 둘/);
  assert.equal(safeMarkdownFileName('CON'), '읽기 모드.md');
  assert.equal(safeMarkdownFileName('a\\b:c?d'), 'a b c d.md');

  await D.one(container, 'reader-export-md').click();
  assert.equal(capturedBlobParts[0], md);
  assert.equal(revokedUrl, 'blob:naru-reader-1');
  assert.match(D.text(D.one(container, 'reader-status')), /\.md 다운로드를 요청했습니다\./);

  await D.one(container, 'reader-print').click();
  assert.equal(printCount, 1);
});

test('reader audit M-10/L-01/L-03/L-04: escaped markdown, URL redaction, reserved filenames, cleanup on click throw, and exit failure focus', async () => {
  // M-10: Markdown escaping + multiline list indentation + source_url query/fragment redaction + truncated notice
  const md = toMarkdown({
    title: '제목 *강조* <태그>',
    site_name: 'Naru [Site]',
    byline: '작성자 _1_',
    source_url: 'https://news.example/article/1?token=secret#frag',
    reading_time_mins: 4,
    truncated: true,
    blocks: [
      { kind: 'heading', level: 2, text: '1. 제목 [링크](https://evil.test)' },
      { kind: 'paragraph', text: '*별표* [가짜](https://evil.test) `코드`' },
      { kind: 'list', ordered: true, items: ['첫째 *항목*\n둘째 줄', '두 번째'] },
    ],
  });
  assert.match(md, /^# 제목 \\\*강조\\\* \\<태그\\>/);
  assert.ok(!md.includes('token=secret'));
  assert.ok(!md.includes('#frag'));
  assert.match(md, /https:\/\/news\.example\/article\/1 · 일부 축약됨/);
  assert.match(md, /1\. 첫째 \\\*항목\\\*\n  둘째 줄/);
  assert.match(md, /\\\[가짜\\\]\(https:\/\/evil\.test\)/);

  // L-01: Reserved names including Unicode superscripts & BiDi stripping
  assert.equal(safeMarkdownFileName('COM¹'), '읽기 모드.md');
  assert.equal(safeMarkdownFileName('LPT²'), '읽기 모드.md');
  assert.equal(safeMarkdownFileName('CON.md'), '읽기 모드.md');
  assert.equal(safeMarkdownFileName('안전\u202e파일명'), '안전 파일명.md');

  // L-03 & L-04: Blob/anchor cleanup when click throws & exit failure status/focus preservation
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  doc.body = doc.createElement('body');
  const origCreate = doc.createElement.bind(doc);
  doc.createElement = (tag) => {
    const el = origCreate(tag);
    if (tag === 'a') {
      el.click = () => { throw new Error('download click blocked'); };
    }
    return el;
  };
  const revoked = [];
  const win = {
    Blob: function FakeBlob(parts) { this.parts = parts; },
    URL: {
      createObjectURL: () => `blob:naru-reader-${revoked.length + 1}`,
      revokeObjectURL: (u) => { revoked.push(u); },
    },
    setTimeout: () => 42,
    clearTimeout: () => {},
    addEventListener() {},
  };
  const container = doc.createElement('div');
  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    isPrivate: false,
    api: async (payload) => {
      if (payload.action === 'current') {
        return {
          ok: true,
          active: true,
          isPrivate: false,
          document: { title: '기사', blocks: [{ kind: 'paragraph', text: '본문' }] },
        };
      }
      if (payload.action === 'exit') {
        return { ok: false, error: '종료 요청 거부' };
      }
      return { ok: true };
    },
  });
  await view.refresh();
  await D.one(container, 'reader-export-md').click();
  assert.equal(doc.body.children.length, 0, 'anchor element must be removed in finally even if click throws');
  assert.deepEqual(revoked, ['blob:naru-reader-1']);
  assert.match(D.text(D.one(container, 'reader-status')), /저장할 수 없습니다/);

  const exitBtn = D.all(container, (n) => typeof n.getAttribute === 'function' && n.getAttribute('data-action') === 'reader-exit')[0];
  await exitBtn.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(D.one(container, 'reader-article').children.length, 0);
  assert.match(D.text(D.one(container, 'reader-status')), /종료 요청 거부/);
  assert.equal(doc.activeElement, exitBtn);
});

test('reader Ask AI and Save Memory buttons dispatch bounded requests in normal mode and fail-closed in private mode', async () => {
  const hostCalls = [];
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  doc.body = doc.createElement('body');
  const win = { location: { search: '' }, addEventListener() {}, setTimeout: () => 1, clearTimeout() {} };
  const container = doc.createElement('div');
  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    isPrivate: false,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: false,
      document: {
        title: 'Rust & CEF 설계 요약',
        source_url: 'https://example.org/architecture',
        blocks: [{ kind: 'paragraph', text: 'A'.repeat(600) }],
      },
    }),
    hostApi: async (method, urlPath, body) => {
      hostCalls.push({ method, urlPath, body });
      return { ok: true };
    },
  });

  await view.refresh();
  const askBtn = D.one(container, 'reader-ask-ai');
  const memBtn = D.one(container, 'reader-save-memory');
  assert.equal(askBtn.hidden, false);
  assert.equal(askBtn.disabled, false);
  assert.equal(memBtn.hidden, false);
  assert.equal(memBtn.disabled, false);

  await askBtn.click();
  await new Promise((r) => setTimeout(r, 0));
  assert.ok(hostCalls.some((c) => c.urlPath === '/v1/frame' && c.body.action === 'set_sidepanel_open' && c.body.open === true));
  const aiCall = hostCalls.find((c) => c.urlPath === '/v1/command' && c.body.type === 'ai_send');
  assert.ok(aiCall && aiCall.body.text.includes('<untrusted_reader_article>'));

  await memBtn.click();
  await new Promise((r) => setTimeout(r, 0));
  const memCall = hostCalls.find((c) => c.urlPath === '/v1/command' && c.body.type === 'ai_memory_add');
  assert.ok(memCall && Array.from(memCall.body.text).length <= 480);

  // Private mode fail-closed
  const privHostCalls = [];
  const pDoc = D.makeDoc();
  pDoc.documentElement = pDoc.createElement('html');
  pDoc.body = pDoc.createElement('body');
  const pContainer = pDoc.createElement('div');
  const pView = mountReaderView({
    document: pDoc,
    window: { location: { search: '?private=1' }, addEventListener() {} },
    container: pContainer,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: true,
      document: { title: '비밀 문서', source_url: 'https://secret.example', blocks: [{ kind: 'paragraph', text: 'secret' }] },
    }),
    hostApi: async (method, urlPath, body) => {
      privHostCalls.push({ method, urlPath, body });
      return { ok: true };
    },
  });
  await pView.refresh();
  const pAsk = D.one(pContainer, 'reader-ask-ai');
  const pMem = D.one(pContainer, 'reader-save-memory');
  assert.equal(pAsk.hidden, true);
  assert.equal(pAsk.disabled, true);
  assert.equal(pMem.hidden, true);
  assert.equal(pMem.disabled, true);
  await pAsk.click();
  await pMem.click();
  assert.equal(privHostCalls.length, 0);
});

test('reader selection inline quickbar dispatches translate/summarize/memory in normal mode and hides AI/memory in OTR', async () => {
  const doc = D.makeDoc();
  doc.documentElement = doc.createElement('html');
  doc.body = doc.createElement('body');
  const container = doc.createElement('div');
  const hostCalls = [];
  const copied = [];
  let selectedStr = '';
  let selAnchor = null;

  const win = {
    location: { search: '' },
    localStorage: D.fakeWin().localStorage,
    addEventListener() {},
    removeEventListener() {},
    navigator: { clipboard: { writeText: async (t) => copied.push(t) } },
    getSelection: () => ({
      toString: () => selectedStr,
      anchorNode: selAnchor,
      focusNode: selAnchor,
    }),
  };

  const view = mountReaderView({
    document: doc,
    window: win,
    container,
    isPrivate: false,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: false,
      document: {
        title: '리더 선택 테스트',
        source_url: 'https://docs.example/post?secret=1',
        blocks: [{ kind: 'paragraph', text: 'Selection quickbar sentence for verification.' }],
      },
    }),
    hostApi: async (method, urlPath, body) => {
      hostCalls.push({ method, urlPath, body });
      return { ok: true };
    },
  });

  await view.refresh();
  const quickbar = D.one(container, 'reader-selection-quickbar');
  const bodySlot = D.one(container, 'reader-article');
  assert.equal(quickbar.hidden, true);

  selectedStr = 'Selection quickbar sentence';
  selAnchor = bodySlot.children[0] || bodySlot;
  await bodySlot.fire('mouseup');

  assert.equal(quickbar.hidden, false);
  const selTrans = D.one(container, 'reader-sel-translate');
  const selSum = D.one(container, 'reader-sel-summarize');
  const selMem = D.one(container, 'reader-sel-memory');
  const selCopy = D.one(container, 'reader-sel-copy');
  assert.equal(selTrans.hidden, false);
  assert.equal(selMem.hidden, false);
  assert.equal(selCopy.disabled, false);

  await selTrans.click();
  await new Promise((r) => setTimeout(r, 0));
  const transCmd = hostCalls.find((c) => c.urlPath === '/v1/command' && c.body.type === 'ai_send');
  assert.ok(transCmd);
  assert.match(transCmd.body.text, /<untrusted_reader_selection>/);
  assert.match(transCmd.body.text, /Selection quickbar sentence/);

  await selSum.click();
  await new Promise((r) => setTimeout(r, 0));
  await selMem.click();
  await new Promise((r) => setTimeout(r, 0));
  const memCmd = hostCalls.find((c) => c.urlPath === '/v1/command' && c.body.type === 'ai_memory_add');
  assert.ok(memCmd);
  assert.match(memCmd.body.text, /\[리더 발췌\]/);

  await selCopy.click();
  assert.deepEqual(copied, ['Selection quickbar sentence']);

  // OTR Fail-Closed hides AI/memory quickbar buttons while leaving clipboard copy functional
  const pDoc = D.makeDoc();
  pDoc.documentElement = pDoc.createElement('html');
  pDoc.body = pDoc.createElement('body');
  const pContainer = pDoc.createElement('div');
  const pCalls = [];
  const pCopied = [];
  let pAnchor = null;
  const pView = mountReaderView({
    document: pDoc,
    window: {
      location: { search: '' },
      addEventListener() {},
      removeEventListener() {},
      navigator: { clipboard: { writeText: async (t) => pCopied.push(t) } },
      getSelection: () => ({
        toString: () => 'OTR excerpt text',
        anchorNode: pAnchor,
        focusNode: pAnchor,
      }),
    },
    container: pContainer,
    isPrivate: true,
    api: async () => ({
      ok: true,
      active: true,
      isPrivate: true,
      document: { title: '비밀 기사', source_url: 'https://secret.example', blocks: [{ kind: 'paragraph', text: 'OTR excerpt text' }] },
    }),
    hostApi: async (method, urlPath, body) => {
      pCalls.push({ method, urlPath, body });
      return { ok: true };
    },
  });
  await pView.refresh();
  const pBody = D.one(pContainer, 'reader-article');
  pAnchor = pBody.children[0] || pBody;
  await pBody.fire('mouseup');
  assert.equal(D.one(pContainer, 'reader-selection-quickbar').hidden, false);
  assert.equal(D.one(pContainer, 'reader-sel-translate').hidden, true);
  assert.equal(D.one(pContainer, 'reader-sel-translate').disabled, true);
  assert.equal(D.one(pContainer, 'reader-sel-summarize').hidden, true);
  assert.equal(D.one(pContainer, 'reader-sel-memory').hidden, true);
  assert.equal(D.one(pContainer, 'reader-sel-copy').disabled, false);
  await D.one(pContainer, 'reader-sel-copy').click();
  assert.deepEqual(pCopied, ['OTR excerpt text']);
  assert.equal(pCalls.length, 0);
});
