'use strict';
// The unit tests of the pages run on a fake DOM (fake-dom.cjs) whose `children` is an array and whose
// `attributes` is a plain object. A real element has an HTMLCollection (no array methods) and a
// NamedNodeMap (its entries are Attr nodes, not strings), so code that leans on the fake shapes passes
// here and throws in the application. That happened twice (the form of an MCP server, the fallback of
// an image that fails to load). This test reads the sources and refuses those shapes.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const sources = fs.readdirSync(ext).filter((name) => name.endsWith('.js'));

// An array method called on `.children` (`forEach` and the like exist on no HTMLCollection either).
const COLLECTION_CALL = /\.children\.(indexOf|includes|filter|map|forEach|find|findIndex|findLast|some|every|slice|reduce|join|concat|flatMap|at|entries|keys|values)\s*\(/;
// The same on `.childNodes`, except `forEach`, `entries`, `keys` and `values`, which a NodeList has.
const NODELIST_CALL = /\.childNodes\.(indexOf|includes|filter|map|find|findIndex|findLast|some|every|slice|reduce|join|concat|flatMap|at)\s*\(/;
// An attribute read as a property of `.attributes`.
const ATTRIBUTE_INDEX = /\.attributes\s*(\[|\.(?!length\b|getNamedItem\b|item\b))/;

function offences(pattern) {
  const found = [];
  for (const name of sources) {
    fs.readFileSync(path.join(ext, name), 'utf8').split(/\r?\n/).forEach((line, index) => {
      const code = line.replace(/\/\/.*$/, '');
      if (pattern.test(code)) found.push(`${name}:${index + 1}: ${line.trim().slice(0, 120)}`);
    });
  }
  return found;
}

test('no array method is called on element.children (a real HTMLCollection has none)', () => {
  assert.deepEqual(offences(COLLECTION_CALL), [], 'use Array.from(el.children) or Array.prototype.<method>.call(el.children, …)');
});

test('no array-only method is called on element.childNodes', () => {
  assert.deepEqual(offences(NODELIST_CALL), [], 'use Array.from(el.childNodes)');
});

test('attributes are read with getAttribute, not as properties of element.attributes', () => {
  assert.deepEqual(offences(ATTRIBUTE_INDEX), [], 'use el.getAttribute(name)');
});

test('the patterns catch what they are for', () => {
  assert.ok(COLLECTION_CALL.test('if (link.children.indexOf(el) !== -1) x();'));
  assert.ok(COLLECTION_CALL.test('parent.children.find((child) => child)'));
  assert.ok(!COLLECTION_CALL.test('Array.prototype.find.call(parent.children, f)'));
  assert.ok(!COLLECTION_CALL.test('while (el.children.length) el.removeChild(el.children[0]);'));
  assert.ok(NODELIST_CALL.test('el.childNodes.map(f)'));
  assert.ok(!NODELIST_CALL.test('el.childNodes.forEach(f)'));
  assert.ok(ATTRIBUTE_INDEX.test('child.attributes["data-role"] === role'));
  assert.ok(ATTRIBUTE_INDEX.test('el.attributes.title'));
  assert.ok(!ATTRIBUTE_INDEX.test('el.attributes.length'));
});
