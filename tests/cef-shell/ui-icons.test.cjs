'use strict';
// The icon set (cef-host/extension/ui-icons.js): every name builds, has a viewBox, uses only
// currentColor, and no two icons share their geometry.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const I = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'ui-icons.js'));

test('the common icon set retains the original icons and covers the settings catalog', () => {
  const wanted = ['plus', 'close', 'arrow-up', 'stop', 'chevron-down', 'chevron-right', 'dots', 'pencil', 'search', 'sidebar', 'new-chat', 'side-panel',
    'open-tab', 'copy', 'file', 'folder', 'image', 'pdf', 'globe', 'terminal', 'eye', 'shield', 'check', 'clock', 'list', 'gear', 'warning', 'trash', 'archive'];
  for (const name of wanted) assert.ok(I.names.includes(name), 'missing ' + name);
  const { GROUPS, EXTENSIONS_LINK } = require('../../cef-host/extension/settings-catalog.js');
  for (const { pages } of GROUPS) for (const page of pages) {
    for (const item of [page, ...(page.children || []), ...(page.tabs || [])]) assert.ok(I.names.includes(item.icon), item.id);
  }
  assert.ok(I.names.includes(EXTENSIONS_LINK.icon));
  assert.equal(new Set(I.names).size, I.names.length, 'names are unique');
});

test('every icon builds an svg with a 16 px viewBox, stroke 1.5 and currentColor', () => {
  const doc = D.makeDoc();
  for (const name of I.names) {
    const svg = I.icon(doc, name);
    assert.equal(svg.tagName, 'svg', name);
    assert.equal(svg.attributes.viewBox, '0 0 16 16', name);
    assert.equal(svg.attributes.stroke, 'currentColor', name);
    assert.equal(svg.attributes['stroke-width'], '1.5', name);
    assert.equal(svg.attributes['stroke-linecap'], 'round', name);
    assert.equal(svg.attributes.fill, 'none', name);
    assert.equal(svg.attributes['aria-hidden'], 'true', name);
    assert.ok(svg.children.length >= 1, name);
    assert.equal(svg.attributes.width, '16');
  }
});

test('no element fills or strokes with anything but none or currentColor', () => {
  const doc = D.makeDoc();
  for (const name of I.names) {
    D.all(I.icon(doc, name), () => true).forEach((el) => {
      for (const key of ['fill', 'stroke']) {
        if (key in el.attributes) assert.ok(['none', 'currentColor'].includes(el.attributes[key]), name + ' ' + key + '=' + el.attributes[key]);
      }
      for (const key of Object.keys(el.attributes)) assert.ok(!/^on|style|href/i.test(key), name + ' has ' + key);
    });
  }
});

test('geometry is not shared between icons', () => {
  const doc = D.makeDoc();
  const seen = new Map();
  for (const name of I.names) {
    const key = JSON.stringify(D.all(I.icon(doc, name), (el) => el.tagName !== 'svg').map((el) => [el.tagName, el.attributes]));
    assert.ok(!seen.has(key), name + ' duplicates ' + seen.get(key));
    seen.set(key, name);
  }
});

test('size and title options; unknown names throw; paths are plain numbers and commands', () => {
  const doc = D.makeDoc();
  const big = I.icon(doc, 'plus', { size: 20, title: '더하기' });
  assert.equal(big.attributes.width, '20');
  assert.equal(big.attributes.role, 'img');
  assert.equal(big.attributes['aria-label'], '더하기');
  assert.equal(big.attributes['aria-hidden'], undefined);
  assert.throws(() => I.icon(doc, 'nope'), /Unknown icon/);
  for (const name of I.names) {
    for (const [tag, attrs] of I.spec(name)) if (tag === 'path') assert.match(attrs.d, /^[MmLlHhVvCcSsQqTtAaZz0-9eE.,\s-]+$/, name);
  }
});
