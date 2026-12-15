'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const D = require('./fake-dom.cjs');

const ROOT_DIR = path.join(__dirname, '..', '..');
const PAGE_TRANSLATE_JS_PATH = path.join(ROOT_DIR, 'cef-host', 'extension', 'page_translate.js');
const PAGE_TRANSLATE_CDP_RS_PATH = path.join(ROOT_DIR, 'cef-host', 'src', 'page_translate_cdp.rs');
const PageTranslate = require(PAGE_TRANSLATE_JS_PATH);

function makeDomWithWalkers({ href = 'https://news.example.com/article', vaultAttr = false } = {}) {
  const doc = D.makeDoc();
  const baseCreate = doc.createElement;
  doc.createElement = (tag) => {
    const node = baseCreate(tag);
    node.nodeType = 1;
    node.isConnected = true;
    node.hasAttribute = function (name) {
      return Object.prototype.hasOwnProperty.call(this.attributes, String(name));
    };
    node.append = function (...children) {
      for (const child of children) this.appendChild(child);
    };
    node.replaceChildren = function (...children) {
      for (const existing of [...this.children]) this.removeChild(existing);
      for (const child of children) this.appendChild(child);
    };
    Object.defineProperty(node, 'parentElement', {
      get() {
        return this.parent && this.parent.nodeType === 1 ? this.parent : null;
      },
    });
    return node;
  };
  doc.createTextNode = (text) => {
    const t = {
      nodeType: 3,
      tagName: null,
      nodeValue: String(text),
      textContent: String(text),
      children: [],
      parent: null,
      isConnected: true,
      get parentNode() {
        return this.parent;
      },
      get parentElement() {
        return this.parent && this.parent.nodeType === 1 ? this.parent : null;
      },
    };
    return t;
  };

  const html = doc.createElement('html');
  const body = doc.createElement('body');
  body.appendChild = function (node) {
    if (node.parent) node.parent.removeChild(node);
    this.children.push(node);
    node.parent = this;
    return node;
  };
  body.removeChild = function (node) {
    const i = this.children.indexOf(node);
    assert.notEqual(i, -1);
    this.children.splice(i, 1);
    node.parent = null;
    node.isConnected = false;
    return node;
  };
  html.appendChild(body);
  if (vaultAttr) {
    body.setAttribute('data-naru-vault', '1');
  }

  doc.nodeType = 9;
  doc.documentElement = html;
  doc.body = body;
  doc.location = { href };

  function findVaultAttr(node) {
    if (node.nodeType === 1 && node.hasAttribute('data-naru-vault')) return node;
    for (const child of node.children || []) {
      const hit = findVaultAttr(child);
      if (hit) return hit;
    }
    return null;
  }

  doc.querySelector = (selector) => {
    if (selector === '[data-naru-vault]') {
      return findVaultAttr(html);
    }
    return null;
  };

  doc.createTreeWalker = (rootNode, whatToShow) => {
    const list = [];
    function walk(node) {
      if (whatToShow === 4 && node.nodeType === 3) {
        list.push(node);
      }
      for (const child of node.children || []) {
        walk(child);
      }
    }
    walk(rootNode);
    let idx = 0;
    return {
      nextNode() {
        return idx < list.length ? list[idx++] : null;
      },
    };
  };

  const win = {
    location: { href },
    NodeFilter: { SHOW_TEXT: 4 },
    navigator: { userActivation: { isActive: true } },
  };
  return { doc, win };
}

function extractCdpHelpersJs(rsSrc) {
  const match = rsSrc.match(
    /pub const ISOLATED_WORLD_HELPERS_JS: &str = r#"([\s\S]*?)"#;/
  );
  assert.ok(match, 'ISOLATED_WORLD_HELPERS_JS raw string must exist in page_translate_cdp.rs');
  return match[1];
}

function extractRustSkipAncestorTags(rsSrc) {
  const match = rsSrc.match(
    /pub const SKIP_ANCESTOR_TAGS: \[&str; 23\] = \[([\s\S]*?)\];/
  );
  assert.ok(match, 'Rust SKIP_ANCESTOR_TAGS[23] array must exist in page_translate_cdp.rs');
  return Array.from(match[1].matchAll(/"([A-Z0-9]+)"/g), (m) => m[1]);
}

function buildIsolatedWorldSandbox(helpersJs, doc, win) {
  const sandbox = {
    document: doc,
    window: win,
    URL,
    Symbol,
    WeakMap,
    WeakRef,
    Map,
    Set,
    String,
    Object,
    Boolean,
    Array,
    globalThis: null,
  };
  sandbox.globalThis = sandbox;
  vm.createContext(sandbox);

  function evalScript(body) {
    return vm.runInContext(
      `(() => {\n${helpersJs}\n${body}\n})()`,
      sandbox
    );
  }

  function extract() {
    return evalScript(`
      const pageCheck = checkTranslatablePage(document, window);
      if (!pageCheck.ok) return { ok: false, reason: pageCheck.reason || "policy_denied" };
      const rootNode = document.body || document.documentElement;
      if (!rootNode) return { ok: false, reason: "missing_document" };
      const state = getTranslateState();
      state.pendingNodes.clear();
      const showText = window.NodeFilter?.SHOW_TEXT ?? SHOW_TEXT_FILTER;
      const walker = document.createTreeWalker(rootNode, showText);
      const items = [];
      let limitReached = false;
      let node;
      while ((node = walker.nextNode())) {
        if (typeof node.nodeValue !== "string" || node.nodeValue.trim().length === 0) continue;
        if (shouldSkipTextNode(node)) continue;
        if (items.length >= MAX_PAGE_NODES) { limitReached = true; break; }
        const id = items.length;
        const expectedText = String(node.nodeValue ?? "");
        const sourceText = state.originals.has(node)
          ? String(state.originals.get(node) ?? "")
          : expectedText;
        state.pendingNodes.set(id, { ref: new WeakRef(node), expectedText });
        items.push({ id, text: sourceText });
      }
      return { ok: true, origin: pageCheck.origin, limitReached, items };
    `);
  }

  function apply(entries, targetLang, clearAfter) {
    return vm.runInContext(
      `((entries, targetLang, clearAfter) => {\n${helpersJs}\n
        const state = getTranslateState();
        const pageCheck = checkTranslatablePage(document, window);
        if (!pageCheck.ok) {
          state.pendingNodes.clear();
          return { ok: false, reason: pageCheck.reason || "vault_document_forbidden", appliedCount: 0, skippedCount: 0 };
        }
        let appliedCount = 0;
        let skippedCount = 0;
        for (const entry of entries) {
          const pending = state.pendingNodes.get(entry.id);
          state.pendingNodes.delete(entry.id);
          const node = pending && pending.ref ? pending.ref.deref() : null;
          if (!node || node.isConnected !== true || shouldSkipTextNode(node) || node.nodeValue !== pending.expectedText) {
            skippedCount += 1;
            continue;
          }
          if (!state.originals.has(node)) {
            state.originals.set(node, String(node.nodeValue ?? ""));
          }
          node.nodeValue = sanitizeDisplayText(entry.text);
          appliedCount += 1;
        }
        if (clearAfter) state.pendingNodes.clear();
        if (appliedCount > 0) {
          state.isTranslated = true;
          state.targetLang = targetLang;
        }
        return { ok: true, appliedCount, skippedCount };
      })(${JSON.stringify(entries)}, ${JSON.stringify(targetLang)}, ${Boolean(clearAfter)})`,
      sandbox
    );
  }

  function restore() {
    return evalScript(`
      const state = getTranslateState();
      state.pendingNodes.clear();
      const rootNode = document.body || document.documentElement;
      if (!rootNode) return { ok: false, reason: "missing_document", restoredCount: 0 };
      const showText = window.NodeFilter?.SHOW_TEXT ?? SHOW_TEXT_FILTER;
      const walker = document.createTreeWalker(rootNode, showText);
      let restoredCount = 0;
      let node;
      while ((node = walker.nextNode())) {
        if (state.originals.has(node)) {
          node.nodeValue = String(state.originals.get(node) ?? "");
          state.originals.delete(node);
          restoredCount += 1;
        }
      }
      state.isTranslated = false;
      state.targetLang = null;
      return { ok: true, restoredCount };
    `);
  }

  function inspectWorldState() {
    return evalScript(`
      const state = getTranslateState();
      return {
        pendingSize: state.pendingNodes.size,
        isTranslated: state.isTranslated,
        targetLang: state.targetLang,
      };
    `);
  }

  return { sandbox, evalScript, extract, apply, restore, inspectWorldState };
}

test('page_translate.js preserves v1.3.0 exports, loads safely without document/fetch, and passes static hygiene', () => {
  const src = fs.readFileSync(PAGE_TRANSLATE_JS_PATH, 'utf8');
  assert.equal(/\/v1\//.test(src), false, 'must not contain /v1/ anywhere');
  assert.equal(
    /\binnerHTML\b|\bouterHTML\b|\binsertAdjacentHTML\b|\bdocument\s*\.\s*write\s*\(|\beval\s*\(|\bnew\s+Function\s*\(/.test(src),
    false
  );
  assert.equal(/\.children\s*\.\s*(map|forEach|filter|find|some)\s*\(/.test(src), false);

  for (const sym of [
    'MAX_BATCH_NODES',
    'MAX_BATCH_CHARS',
    'MAX_PAGE_NODES',
    'SKIP_ANCESTOR_TAGS',
    'ALLOWED_TARGET_LANGS',
    'isTrustedActivation',
    'sanitizeDisplayText',
    'checkTranslatablePage',
    'shouldSkipTextNode',
    'createPageTranslator',
    'validateTargetLang',
    'createHostPageTranslateController',
  ]) {
    assert.ok(Object.hasOwn(PageTranslate, sym), `missing export ${sym}`);
  }
  assert.equal(PageTranslate.ALLOWED_TARGET_LANGS.length, 12);

  // Evaluate in a clean Node-like vm context where document and fetch are undefined
  const nodeOnlyContext = {
    module: { exports: {} },
    exports: {},
    URL,
    Set,
    WeakMap,
    Object,
    Array,
    String,
    Boolean,
    Number,
    Error,
    JSON,
    globalThis: null,
  };
  nodeOnlyContext.globalThis = nodeOnlyContext;
  vm.createContext(nodeOnlyContext);
  vm.runInContext(src, nodeOnlyContext);
  assert.equal(typeof nodeOnlyContext.module.exports.createPageTranslator, 'function');
  assert.equal(typeof nodeOnlyContext.module.exports.createHostPageTranslateController, 'function');
});

test('createHostPageTranslateController enforces trusted activation, validates languages, preserves partial state, and strips BiDi', async () => {
  const { doc, win } = makeDomWithWalkers({ href: 'https://sidepanel.local/sidepanel.html' });
  const container = doc.createElement('div');
  const calls = [];
  let nextReply = {
    ok: true,
    state: 'translated',
    targetLang: 'ja',
    translatedCount: 12,
  };

  const ctrl = PageTranslate.createHostPageTranslateController({
    win,
    doc,
    container,
    defaultTargetLang: 'ko',
    requestPageTranslate: async (payload) => {
      calls.push(payload);
      return nextReply;
    },
  });

  // Panel built with createElement/textContent only (zero innerHTML), 12 language options
  const selectEl = D.one(container, 'page-translate-lang');
  assert.equal(selectEl.children.length, 12);
  const translateBtn = D.all(container, (el) => el.attributes['data-action'] === 'page-translate-start')[0];
  const restoreBtn = D.all(container, (el) => el.attributes['data-action'] === 'page-translate-restore')[0];
  const statusEl = D.one(container, 'page-translate-status');
  assert.equal(restoreBtn.disabled, true);

  // Untrusted click on button or inactive userActivation must block BEFORE calling transport
  await translateBtn.fire('click', { isTrusted: false });
  assert.equal(calls.length, 0);

  win.navigator.userActivation.isActive = false;
  const inactiveRes = await ctrl.translate({ isTrusted: true }, 'ko');
  assert.equal(inactiveRes.ok, false);
  assert.equal(inactiveRes.reason, 'untrusted_activation');
  assert.equal(calls.length, 0);

  // Invalid language code rejected before transport
  win.navigator.userActivation.isActive = true;
  for (const badLang of ['xx', 'ko;rm', 'ko\u202E', ' ko ']) {
    const badRes = await ctrl.translate({ isTrusted: true }, badLang);
    assert.equal(badRes.ok, false);
    assert.equal(badRes.reason, 'invalid_target_lang');
  }
  assert.equal(calls.length, 0);

  // Trusted translation succeeds
  const okRes = await ctrl.translate({ isTrusted: true }, 'ja');
  assert.equal(okRes.ok, true);
  assert.equal(okRes.state, 'translated');
  assert.equal(okRes.targetLang, 'ja');
  assert.equal(okRes.translatedCount, 12);
  assert.deepEqual(calls[0], { action: 'translate', target_lang: 'ja' });
  assert.equal(restoreBtn.disabled, false);

  // Partial failure with BiDi/control chars in reason preserves translated state & sanitizes status DOM text
  nextReply = {
    ok: false,
    state: 'translated',
    targetLang: 'ko',
    translatedCount: 40,
    reason: 'toctou_\u202Epage\u0007_changed',
  };
  const partialRes = await ctrl.translate({ isTrusted: true }, 'ko');
  assert.equal(partialRes.ok, false);
  assert.equal(partialRes.state, 'translated');
  assert.equal(partialRes.translatedCount, 40);
  assert.equal(partialRes.reason, 'toctou_page_changed');
  assert.equal(restoreBtn.disabled, false);
  assert.equal(statusEl.textContent.includes('\u202E'), false);
  assert.equal(statusEl.textContent.includes('\u0007'), false);

  // Untrusted restore blocked; trusted restore succeeds
  await restoreBtn.fire('click', { isTrusted: false });
  assert.equal(calls.length, 2);

  nextReply = {
    ok: true,
    state: 'idle',
    targetLang: null,
    translatedCount: 0,
  };
  await restoreBtn.fire('click', { isTrusted: true });
  assert.equal(calls.length, 3);
  assert.deepEqual(calls[2], { action: 'restore' });
  assert.equal(ctrl.getState().state, 'idle');
  assert.equal(restoreBtn.disabled, true);
});

test('createHostPageTranslateController operates under browser document + fetch guard', async () => {
  const fetchCalls = [];
  const src = fs.readFileSync(PAGE_TRANSLATE_JS_PATH, 'utf8');
  const { doc, win } = makeDomWithWalkers();
  const browserSandbox = {
    document: doc,
    window: win,
    URL,
    Set,
    WeakMap,
    Object,
    Array,
    String,
    Boolean,
    Number,
    Error,
    JSON,
    fetch: async (url, init) => {
      fetchCalls.push({ url, init });
      return {
        json: async () => ({
          ok: true,
          state: 'translated',
          targetLang: 'ko',
          translatedCount: 5,
        }),
      };
    },
    globalThis: null,
  };
  browserSandbox.globalThis = browserSandbox;
  vm.createContext(browserSandbox);
  vm.runInContext(src, browserSandbox);

  const endpoint = ['https://naru-api.localhost', 'v1', 'page-translate'].join('/');
  const ctrl = browserSandbox.NaruPageTranslate.createHostPageTranslateController({
    win,
    endpointUrl: endpoint,
  });
  const res = await ctrl.translate({ isTrusted: true }, 'ko');
  assert.equal(res.ok, true);
  assert.equal(res.translatedCount, 5);
  assert.equal(fetchCalls.length, 1);
  assert.equal(fetchCalls[0].url, endpoint);
  assert.equal(JSON.parse(fetchCalls[0].init.body).target_lang, 'ko');
});

test('cross-validates SKIP_ANCESTOR_TAGS (23), sensitive autocomplete, SPA TOCTOU, BiDi strip, and restore between page_translate.js and page_translate_cdp.rs', () => {
  const rsSrc = fs.readFileSync(PAGE_TRANSLATE_CDP_RS_PATH, 'utf8');

  // 1. Verify CDP security flags & 5s timeout exist in Rust source
  assert.ok(rsSrc.includes('"grantUniveralAccess": false'));
  assert.ok(rsSrc.includes('"disableBreaks": true'));
  assert.ok(rsSrc.includes('"silent": true'));
  assert.ok(rsSrc.includes('"returnByValue": true'));
  assert.ok(rsSrc.includes('"awaitPromise": false'));
  assert.ok(rsSrc.includes('"userGesture": false'));
  assert.ok(rsSrc.includes('Duration::from_secs(5)'));
  assert.ok(rsSrc.includes('cannot find context with specified id'));

  // 2. Verify exact 23-tag equivalence between page_translate.js and page_translate_cdp.rs (Rust + JS)
  const rustTags = extractRustSkipAncestorTags(rsSrc);
  assert.equal(rustTags.length, 23);
  const jsTags = Array.from(PageTranslate.SKIP_ANCESTOR_TAGS);
  assert.equal(jsTags.length, 23);
  assert.deepEqual([...rustTags].sort(), [...jsTags].sort());

  const helpersJs = extractCdpHelpersJs(rsSrc);
  const { doc, win } = makeDomWithWalkers({ href: 'https://docs.example.com/guide' });
  const cdpWorld = buildIsolatedWorldSandbox(helpersJs, doc, win);
  const cdpSkipSet = cdpWorld.evalScript('return Array.from(SKIP_ANCESTOR_TAGS);');
  assert.deepEqual([...cdpSkipSet].sort(), [...jsTags].sort());

  // 3. Build rich DOM mixing prose, all 23 skipped tags, contenteditable, [data-naru-no-translate],
  //    and sensitive autocomplete elements; assert identical skip decisions!
  const proseA = doc.createElement('p');
  const txtA = doc.createTextNode('Welcome');
  proseA.appendChild(txtA);
  doc.body.appendChild(proseA);

  const proseB = doc.createElement('p');
  const txtB = doc.createTextNode('Dynamic line');
  proseB.appendChild(txtB);
  doc.body.appendChild(proseB);

  const skippedTextNodes = [];
  for (const tag of rustTags) {
    const el = doc.createElement(tag.toLowerCase());
    const t = doc.createTextNode(`SKIP_${tag}`);
    el.appendChild(t);
    doc.body.appendChild(el);
    skippedTextNodes.push(t);
  }

  const editable = doc.createElement('div');
  editable.isContentEditable = true;
  const editTxt = doc.createTextNode('Editable text');
  editable.appendChild(editTxt);
  const island = doc.createElement('span');
  island.isContentEditable = false;
  const islandTxt = doc.createTextNode('Static badge');
  island.appendChild(islandTxt);
  editable.appendChild(island);
  doc.body.appendChild(editable);

  const optOut = doc.createElement('span');
  optOut.setAttribute('data-naru-no-translate', '');
  const optOutTxt = doc.createTextNode('Opt out');
  optOut.appendChild(optOutTxt);
  doc.body.appendChild(optOut);

  for (const ac of ['current-password', 'cc-number', 'shipping one-time-code']) {
    const wrap = doc.createElement('div');
    wrap.setAttribute('autocomplete', ac);
    const t = doc.createTextNode(`AC_${ac}`);
    wrap.appendChild(t);
    doc.body.appendChild(wrap);
    skippedTextNodes.push(t);
  }

  // Verify per-node skip parity between page_translate.js and page_translate_cdp.rs helpers
  const allNodes = [txtA, txtB, islandTxt, editTxt, optOutTxt, ...skippedTextNodes];
  for (const node of allNodes) {
    const expectedSkip = PageTranslate.shouldSkipTextNode(node);
    cdpWorld.sandbox.__testNode = node;
    const cdpSkip = cdpWorld.evalScript('return shouldSkipTextNode(globalThis.__testNode);');
    assert.equal(cdpSkip, expectedSkip, `skip parity mismatch on "${node.nodeValue}"`);
  }

  // 4. Verify Isolated World extract -> SPA mutation TOCTOU -> BiDi strip -> re-translate -> restore
  const ext1 = cdpWorld.extract();
  assert.equal(ext1.ok, true);
  assert.deepEqual(
    Array.from(ext1.items, (x) => x.text),
    ['Welcome', 'Dynamic line', 'Static badge']
  );

  // Mutate txtB in-place (simulating SPA update before apply)
  txtB.nodeValue = 'Live SPA update';
  const app1 = cdpWorld.apply(
    [
      { id: 0, text: '환영합니다\u202E\u0007\u0085' },
      { id: 1, text: '동적 라인' },
      { id: 2, text: '정적 배지\n줄2\t탭' },
    ],
    'ko',
    true
  );
  assert.equal(app1.ok, true);
  assert.equal(app1.appliedCount, 2);
  assert.equal(app1.skippedCount, 1);
  assert.equal(txtA.nodeValue, '환영합니다');
  assert.equal(txtB.nodeValue, 'Live SPA update');
  assert.equal(islandTxt.nodeValue, '정적 배지\n줄2\t탭');
  assert.equal(cdpWorld.inspectWorldState().pendingSize, 0);

  // Re-translate to Japanese -> txtA extracts original "Welcome", NOT "환영합니다"
  const ext2 = cdpWorld.extract();
  assert.equal(ext2.ok, true);
  assert.equal(ext2.items[0].text, 'Welcome');
  const app2 = cdpWorld.apply([{ id: 0, text: 'ようこそ' }], 'ja', true);
  assert.equal(app2.ok, true);
  assert.equal(txtA.nodeValue, 'ようこそ');

  // Restore -> returns original English "Welcome" & "Static badge" and cleans WeakMap
  const res = cdpWorld.restore();
  assert.equal(res.ok, true);
  assert.equal(res.restoredCount, 2);
  assert.equal(txtA.nodeValue, 'Welcome');
  assert.equal(txtB.nodeValue, 'Live SPA update');
  assert.equal(islandTxt.nodeValue, 'Static badge');
  assert.equal(cdpWorld.inspectWorldState().isTranslated, false);
});
