'use strict';

// Document-scoped element handles of cef-host/repl/page-helper.js, run against a minimal DOM in
// vm contexts (no browser): handleFor / releaseHandle / {k:'handle'} steps / holdElement.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const HELPER = fs.readFileSync(path.join(__dirname, '..', '..', 'cef-host', 'repl', 'page-helper.js'), 'utf8');

// One document = one world. Elements know their parent; the only selector is '#id'.
function world() {
  const doc = { nodeType: 9, title: 't' };
  const make = (id, tag = 'div') => ({
    nodeType: 1, localName: tag, id, ownerDocument: doc, parentNode: null, childNodes: [], shadowRoot: null, assignedSlot: null,
    get isConnected() { let n = this; while (n.parentNode) n = n.parentNode; return n === doc; },
  });
  const all = () => { const out = []; const walk = n => { for (const c of n.childNodes) { out.push(c); walk(c); } }; if (doc.documentElement) { out.push(doc.documentElement); walk(doc.documentElement); } return out; };
  const append = (parent, child) => { child.parentNode = parent; parent.childNodes.push(child); return child; };
  const remove = el => { el.parentNode.childNodes.splice(el.parentNode.childNodes.indexOf(el), 1); el.parentNode = null; };
  doc.documentElement = make('', 'html');
  doc.documentElement.parentNode = doc;
  doc.body = append(doc.documentElement, make('', 'body'));
  doc.querySelectorAll = sel => all().filter(el => sel === '#' + el.id);
  const context = vm.createContext({
    document: doc, location: { href: 'https://x.test/' }, getComputedStyle: () => ({ display: 'block', visibility: 'visible' }),
    performance, TextEncoder, TextDecoder, console, crypto: globalThis.crypto,
  });
  context.globalThis = context;
  assert.equal(vm.runInContext(HELPER, context, { filename: 'page-helper.js' }), 'installed');
  const helper = context.__naruHelper;
  const call = (name, ...args) => JSON.parse(helper.call(name, args));
  return { doc, make, append, remove, helper, call };
}
const byId = id => [{ k: 'css', s: '#' + id }];
const handle = id => [{ k: 'handle', id }];

test('handleFor returns an opaque token, null when absent, an error when several match', () => {
  const w = world();
  const a = w.append(w.doc.body, w.make('a'));
  w.append(w.doc.body, w.make('dup'));
  w.append(w.doc.body, w.make('dup'));
  const token = w.call('handleFor', byId('a'));
  assert.equal(token.ok, true);
  assert.equal(typeof token.v, 'string');
  assert.deepEqual(w.call('handleFor', byId('missing')), { ok: true, v: null });
  assert.notEqual(w.call('handleFor', byId('a')).v, token.v, 'each acquisition has its own lifetime');
  const strict = w.call('handleFor', byId('dup'));
  assert.equal(strict.ok, false);
  assert.match(strict.e.message, /strict mode violation/);
  assert.equal(w.call('count', handle(token.v)).v, 1);
  const other = w.helper.holdElement(a);
  assert.notEqual(other, token.v);
  w.call('releaseHandle', token.v);
  assert.equal(w.helper.elementFor(handle(other)), a);
});

test('a handle step resolves to exactly that element, and scopes still apply', () => {
  const w = world();
  const outer = w.append(w.doc.body, w.make('outer'));
  const inner = w.append(outer, w.make('inner'));
  const other = w.append(w.doc.body, w.make('other'));
  const token = w.helper.holdElement(inner);
  assert.equal(w.helper.elementFor(handle(token)), inner);
  assert.equal(w.helper.elementFor([...byId('outer'), ...handle(token)]), inner);
  assert.equal(w.call('count', [...byId('other'), ...handle(token)]).v, 0, 'outside the scope: no match');
  assert.equal(w.call('count', handle(w.helper.holdElement(other))).v, 1);
});

test('a removed or replaced node makes the handle stale and is never retargeted', () => {
  const w = world();
  const old = w.append(w.doc.body, w.make('same'));
  const token = w.helper.holdElement(old);
  w.remove(old);
  const gone = w.call('count', handle(token));
  assert.equal(gone.ok, false);
  assert.equal(gone.e.name, 'HandleStaleError');
  const replacement = w.append(w.doc.body, w.make('same'));   // same selector, new node
  assert.equal(w.call('count', handle(token)).e.name, 'HandleStaleError');
  assert.notEqual(w.helper.holdElement(replacement), token);
  w.append(w.doc.body, old);                                 // re-attached: the exact node is back
  assert.equal(w.call('count', handle(token)).v, 1);
  assert.throws(() => w.helper.holdElement(w.make('detached')), /not connected/);
});

test('release is idempotent and disposes the handle; other worlds and garbage tokens are refused', () => {
  const a = world(), b = world();
  const token = a.helper.holdElement(a.append(a.doc.body, a.make('x')));
  b.append(b.doc.body, b.make('x'));
  assert.equal(b.call('count', handle(token)).e.name, 'HandleStaleError', 'token from another world');
  assert.match(b.call('count', handle(token)).e.message, /another page or world/);
  assert.equal(a.call('releaseHandle', token).v, true);
  assert.equal(a.call('releaseHandle', token).v, false);
  assert.equal(a.call('releaseHandle', 'nonsense').v, false);
  assert.equal(a.call('count', handle(token)).e.name, 'HandleStaleError');
  assert.equal(a.call('count', handle(undefined)).e.name, 'HandleStaleError');
  const fresh = a.call('handleFor', byId('x')).v;
  assert.notEqual(fresh, token, 'a released token is not reused');
  assert.ok(a.helper.names.includes('handleFor') && a.helper.names.includes('releaseHandle'));
});

test('the number of held handles is bounded; releasing frees room', () => {
  const w = world();
  const tokens = [];
  for (let i = 0; i < 256; i++) tokens.push(w.helper.holdElement(w.append(w.doc.body, w.make('n' + i))));
  assert.equal(new Set(tokens).size, 256);
  const extra = w.append(w.doc.body, w.make('extra'));
  assert.throws(() => w.helper.holdElement(extra), error => error.name === 'HandleLimitError');
  assert.equal(w.call('handleFor', byId('extra')).e.name, 'HandleLimitError');
  assert.equal(w.call('handleFor', byId('n0')).e.name, 'HandleLimitError');
  w.call('releaseHandle', tokens[0]);
  assert.equal(typeof w.helper.holdElement(extra), 'string');
});
