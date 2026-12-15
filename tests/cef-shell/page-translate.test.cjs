'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const PAGE_TRANSLATE_PATH = path.join(
  __dirname,
  '..',
  '..',
  'cef-host',
  'extension',
  'page_translate.js'
);
const PageTranslate = require(PAGE_TRANSLATE_PATH);

class MiniNode {
  constructor(nodeType, tagName = null, nodeValue = null) {
    this.nodeType = nodeType;
    this.tagName = tagName ? tagName.toUpperCase() : null;
    this.nodeValue = nodeValue;
    this.childNodes = [];
    this.parentNode = null;
    this.parentElement = null;
    this.attributes = new Map();
    this.isConnected = true;
  }

  set innerHTML(_) {
    throw new Error('innerHTML sink forbidden');
  }
  get innerHTML() {
    throw new Error('innerHTML sink forbidden');
  }

  appendChild(child) {
    child.parentNode = this;
    child.parentElement = this.nodeType === 1 ? this : null;
    this.childNodes.push(child);
    return child;
  }

  removeChild(child) {
    const idx = this.childNodes.indexOf(child);
    if (idx !== -1) {
      this.childNodes.splice(idx, 1);
      child.parentNode = null;
      child.parentElement = null;
      child.isConnected = false;
    }
    return child;
  }

  setAttribute(name, value) {
    this.attributes.set(String(name).toLowerCase(), String(value));
  }

  getAttribute(name) {
    const key = String(name).toLowerCase();
    return this.attributes.has(key) ? this.attributes.get(key) : null;
  }

  hasAttribute(name) {
    return this.attributes.has(String(name).toLowerCase());
  }
}

function makeFakeDom({ href = 'https://news.example.com/article', vaultAttr = false } = {}) {
  const html = new MiniNode(1, 'html');
  const head = new MiniNode(1, 'head');
  const body = new MiniNode(1, 'body');
  html.appendChild(head);
  html.appendChild(body);
  if (vaultAttr) {
    body.setAttribute('data-naru-vault', '1');
  }

  function findAttr(node, attr) {
    if (node.nodeType === 1 && node.hasAttribute(attr)) return node;
    for (const child of node.childNodes) {
      const hit = findAttr(child, attr);
      if (hit) return hit;
    }
    return null;
  }

  const doc = {
    nodeType: 9,
    documentElement: html,
    head,
    body,
    location: { href },
    createElement(tag) {
      return new MiniNode(1, tag);
    },
    createTextNode(text) {
      return new MiniNode(3, null, String(text));
    },
    querySelector(selector) {
      if (selector === '[data-naru-vault]') {
        return findAttr(html, 'data-naru-vault');
      }
      return null;
    },
    createTreeWalker(rootNode, whatToShow) {
      const list = [];
      function walk(node) {
        if (whatToShow === 4 && node.nodeType === 3) {
          list.push(node);
        }
        for (const child of node.childNodes) {
          walk(child);
        }
      }
      walk(rootNode);
      let cursor = 0;
      return {
        nextNode() {
          if (cursor >= list.length) return null;
          return list[cursor++];
        },
      };
    },
  };

  const win = {
    location: { href },
    NodeFilter: { SHOW_TEXT: 4 },
    navigator: { userActivation: { isActive: true } },
  };

  return { doc, win };
}

test('page_translate.js passes static hygiene checks and exports both CommonJS and globalThis', () => {
  const src = fs.readFileSync(PAGE_TRANSLATE_PATH, 'utf8');
  const FORBIDDEN_SINKS =
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/;
  const FORBIDDEN_CHILDREN_METHODS =
    /\.children\s*\.\s*(map|forEach|filter|find|some)\s*\(/;
  const FORBIDDEN_API_PATH = /\/v1\//;

  assert.equal(FORBIDDEN_SINKS.test(src), false);
  assert.equal(FORBIDDEN_CHILDREN_METHODS.test(src), false);
  assert.equal(FORBIDDEN_API_PATH.test(src), false);
  assert.equal(globalThis.NaruPageTranslate, PageTranslate);
});

test('translates eligible text nodes, skips sensitive/non-prose ancestors, preserves WeakMap originals across re-translation, and restores losslessly via TreeWalker', async () => {
  const { doc, win } = makeFakeDom({ href: 'https://docs.example.com/page' });

  const heading = doc.createElement('h1');
  const hText = doc.createTextNode('Welcome to Naru');
  heading.appendChild(hText);

  const para = doc.createElement('p');
  const pText = doc.createTextNode('Fast and private browser');
  para.appendChild(pText);

  // Skipped tags (Amendment #13 full skip list)
  const skippedTags = [
    'script', 'style', 'noscript', 'template', 'head', 'title',
    'object', 'embed', 'canvas', 'audio', 'video', 'slot',
    'code', 'pre', 'kbd', 'samp', 'svg', 'math',
    'input', 'textarea', 'select', 'option', 'iframe',
  ];
  const skippedTextNodes = [];
  for (const tag of skippedTags) {
    const node = doc.createElement(tag);
    const txt = doc.createTextNode(`SKIP_${tag}`);
    node.appendChild(txt);
    doc.body.appendChild(node);
    skippedTextNodes.push({ tag, txt, expected: `SKIP_${tag}` });
  }

  // Contenteditable true vs contenteditable="false"
  const editable = doc.createElement('div');
  editable.isContentEditable = true;
  const editableText = doc.createTextNode('User draft');
  editable.appendChild(editableText);

  const nonEditableChild = doc.createElement('span');
  nonEditableChild.isContentEditable = false;
  const nonEditableText = doc.createTextNode('Static badge');
  nonEditableChild.appendChild(nonEditableText);
  editable.appendChild(nonEditableChild);

  // data-naru-no-translate & sensitive autocomplete
  const optOut = doc.createElement('span');
  optOut.setAttribute('data-naru-no-translate', '');
  const optOutText = doc.createTextNode('Do not translate');
  optOut.appendChild(optOutText);

  const pwWrap = doc.createElement('div');
  pwWrap.setAttribute('autocomplete', 'current-password');
  const pwText = doc.createTextNode('Password hint');
  pwWrap.appendChild(pwText);

  const ccWrap = doc.createElement('div');
  ccWrap.setAttribute('autocomplete', 'cc-number');
  const ccText = doc.createTextNode('Card label');
  ccWrap.appendChild(ccText);

  const otpWrap = doc.createElement('div');
  otpWrap.setAttribute('autocomplete', 'one-time-code');
  const otpText = doc.createTextNode('OTP label');
  otpWrap.appendChild(otpText);

  doc.body.appendChild(heading);
  doc.body.appendChild(para);
  doc.body.appendChild(editable);
  doc.body.appendChild(optOut);
  doc.body.appendChild(pwWrap);
  doc.body.appendChild(ccWrap);
  doc.body.appendChild(otpWrap);

  const batchesSeen = [];
  const translator = PageTranslate.createPageTranslator({
    document: doc,
    window: win,
    translateBatch: async (texts, meta) => {
      batchesSeen.push({ texts, meta });
      return texts.map((t) => `[${meta.targetLang}]\u202E${t}\u0007`);
    },
  });

  // First translation -> Korean
  const resKo = await translator.translatePage({ isTrusted: true }, 'ko');
  assert.equal(resKo.ok, true);
  assert.equal(resKo.translatedCount, 3); // hText, pText, nonEditableText
  assert.equal(hText.nodeValue, '[ko]Welcome to Naru');
  assert.equal(pText.nodeValue, '[ko]Fast and private browser');
  assert.equal(nonEditableText.nodeValue, '[ko]Static badge');
  // BiDi / control characters stripped from translated output
  assert.equal(hText.nodeValue.includes('\u202E'), false);
  assert.equal(hText.nodeValue.includes('\u0007'), false);

  // All skipped nodes remain completely untouched
  for (const { tag, txt, expected } of skippedTextNodes) {
    assert.equal(txt.nodeValue, expected, `expected <${tag}> text untouched`);
  }
  assert.equal(editableText.nodeValue, 'User draft');
  assert.equal(optOutText.nodeValue, 'Do not translate');
  assert.equal(pwText.nodeValue, 'Password hint');
  assert.equal(ccText.nodeValue, 'Card label');
  assert.equal(otpText.nodeValue, 'OTP label');

  // Re-translate to Japanese -> MUST send original English source text (not '[ko]...') and preserve WeakMap originals
  const resJa = await translator.translatePage({ isTrusted: true }, 'ja');
  assert.equal(resJa.ok, true);
  assert.deepEqual(batchesSeen[1].texts, ['Static badge', 'Welcome to Naru', 'Fast and private browser'].sort().length === 3 ? batchesSeen[0].texts : []);
  assert.equal(hText.nodeValue, '[ja]Welcome to Naru');

  // Restore original via TreeWalker + WeakMap lookup
  const restored = translator.restoreOriginal({ isTrusted: true });
  assert.equal(restored.ok, true);
  assert.equal(restored.restoredCount, 3);
  assert.equal(hText.nodeValue, 'Welcome to Naru');
  assert.equal(pText.nodeValue, 'Fast and private browser');
  assert.equal(nonEditableText.nodeValue, 'Static badge');
  assert.equal(translator.getState().isTranslated, false);
});

test('blocks privileged origins, non-HTTP(S) schemes, and [data-naru-vault] documents unconditionally', async () => {
  const disallowedUrls = [
    'chrome-extension://abcdefghijklmnop/vault.html',
    'naru://settings',
    'file:///C:/secret.html',
    'about:blank',
    'https://naru-api.localhost/v1/vault',
    'https://sub.naru-api.localhost/panel',
  ];

  for (const href of disallowedUrls) {
    const { doc, win } = makeFakeDom({ href });
    const p = doc.createElement('p');
    p.appendChild(doc.createTextNode('Secret'));
    doc.body.appendChild(p);
    let called = false;
    const tr = PageTranslate.createPageTranslator({
      document: doc,
      window: win,
      translateBatch: async (texts) => {
        called = true;
        return texts;
      },
    });
    const out = await tr.translatePage({ isTrusted: true }, 'ko');
    assert.equal(out.ok, false, `expected rejection for ${href}`);
    assert.equal(called, false);
  }

  // Vault document attribute guard even on https://
  const { doc, win } = makeFakeDom({ href: 'https://example.com', vaultAttr: true });
  const p = doc.createElement('p');
  p.appendChild(doc.createTextNode('Vault item'));
  doc.body.appendChild(p);
  let called = false;
  const tr = PageTranslate.createPageTranslator({
    document: doc,
    window: win,
    translateBatch: async (texts) => {
      called = true;
      return texts;
    },
  });
  const out = await tr.translatePage({ isTrusted: true }, 'ko');
  assert.equal(out.ok, false);
  assert.equal(out.reason, 'vault_document_forbidden');
  assert.equal(called, false);
});

test('blocks untrusted activation synchronously before await and validates batch response shape', async () => {
  const { doc, win } = makeFakeDom();
  const p = doc.createElement('p');
  const txt = doc.createTextNode('Hello world');
  p.appendChild(txt);
  doc.body.appendChild(p);

  let batchCalls = 0;
  let nextResponse = ['안녕 세계'];
  const tr = PageTranslate.createPageTranslator({
    document: doc,
    window: win,
    translateBatch: async () => {
      batchCalls += 1;
      return nextResponse;
    },
  });

  // Untrusted event
  const r1 = await tr.translatePage({ isTrusted: false }, 'ko');
  assert.equal(r1.ok, false);
  assert.equal(r1.reason, 'untrusted_activation');
  assert.equal(batchCalls, 0);

  // Inactive userActivation
  win.navigator.userActivation.isActive = false;
  const r2 = await tr.translatePage({ isTrusted: true }, 'ko');
  assert.equal(r2.ok, false);
  assert.equal(r2.reason, 'untrusted_activation');
  assert.equal(batchCalls, 0);

  // Restore also requires trusted activation
  assert.equal(tr.restoreOriginal({ isTrusted: true }).ok, false);
  win.navigator.userActivation.isActive = true;
  assert.equal(tr.restoreOriginal({ isTrusted: false }).ok, false);

  // Malformed batch response (wrong length) must not mutate DOM
  nextResponse = ['one', 'two'];
  const r3 = await tr.translatePage({ isTrusted: true }, 'ko');
  assert.equal(r3.ok, false);
  assert.equal(r3.reason, 'invalid_batch_response');
  assert.equal(txt.nodeValue, 'Hello world');

  // Non-string item in batch response must not mutate DOM
  nextResponse = [12345];
  const r4 = await tr.translatePage({ isTrusted: true }, 'ko');
  assert.equal(r4.ok, false);
  assert.equal(r4.reason, 'invalid_batch_response');
  assert.equal(txt.nodeValue, 'Hello world');
});

test('preserves partial state on batch failure, aborts post-await vault injection, and clears WeakMap on restore', async () => {
  const { doc, win } = makeFakeDom();
  const blocks = [];
  for (let i = 0; i < 45; i += 1) {
    const p = doc.createElement('p');
    const txt = doc.createTextNode(`Line ${i}`);
    p.appendChild(txt);
    doc.body.appendChild(p);
    blocks.push(txt);
  }

  let batchIdx = 0;
  const partialTr = PageTranslate.createPageTranslator({
    document: doc,
    window: win,
    translateBatch: async (texts) => {
      batchIdx += 1;
      if (batchIdx === 2) {
        throw new Error('batch 2 timeout');
      }
      return texts.map((t) => `[KO] ${t}`);
    },
  });

  const partialRes = await partialTr.translatePage({ isTrusted: true }, 'ko');
  assert.equal(partialRes.ok, false);
  assert.equal(partialRes.translatedCount > 0, true);
  assert.equal(partialTr.getState().isTranslated, true);
  assert.equal(partialTr.getState().activeLang, 'ko');

  const restoredPartial = partialTr.restoreOriginal({ isTrusted: true });
  assert.equal(restoredPartial.ok, true);
  assert.equal(blocks[0].nodeValue, 'Line 0');
  assert.equal(partialTr.getState().isTranslated, false);

  // Post-await DOM edit after restore uses fresh text rather than stale WeakMap entry.
  blocks[0].nodeValue = 'Updated first line';
  let seenFirst = null;
  const freshTr = PageTranslate.createPageTranslator({
    document: doc,
    window: win,
    translateBatch: async (texts) => {
      if (seenFirst === null) {
        seenFirst = texts[0];
      }
      return texts.map((t) => `[JA] ${t}`);
    },
  });
  assert.equal((await freshTr.translatePage({ isTrusted: true }, 'ja')).ok, true);
  assert.equal(seenFirst, 'Updated first line');
  assert.equal(freshTr.restoreOriginal({ isTrusted: true }).ok, true);
  seenFirst = null;
  blocks[0].nodeValue = 'Brand new text after restore';
  assert.equal((await freshTr.translatePage({ isTrusted: true }, 'ja')).ok, true);
  assert.equal(seenFirst, 'Brand new text after restore');

  // Post-await [data-naru-vault] injection aborts before applying batch mutation.
  const { doc: docVault, win: winVault } = makeFakeDom();
  const pv = docVault.createElement('p');
  const tv = docVault.createTextNode('Safe text');
  pv.appendChild(tv);
  docVault.body.appendChild(pv);
  const vaultTr = PageTranslate.createPageTranslator({
    document: docVault,
    window: winVault,
    translateBatch: async (texts) => {
      docVault.documentElement.setAttribute('data-naru-vault', '1');
      return texts.map((t) => `[KO] ${t}`);
    },
  });
  const blockedPost = await vaultTr.translatePage({ isTrusted: true }, 'ko');
  assert.equal(blockedPost.ok, false);
  assert.equal(blockedPost.reason, 'vault_document_forbidden');
  assert.equal(tv.nodeValue, 'Safe text');
});
