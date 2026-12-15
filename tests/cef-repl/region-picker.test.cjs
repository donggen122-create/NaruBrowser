'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { runInContext, createContext } = require('node:vm');

const picker = readFileSync(join(__dirname, '../../src/agent_rt/browser/region-picker.js'), 'utf8');

function target() {
  const listeners = new Map();
  return {
    addEventListener(type, handler, { signal }) {
      listeners.set(type, handler);
      signal.add(() => listeners.delete(type));
    },
    fire(type, extra = {}) {
      const event = {
        target: this, type, isTrusted: true, isPrimary: true, pointerId: 1, button: 0, buttons: 1,
        preventDefault() { this.prevented = true; },
        stopImmediatePropagation() { this.stopped = true; },
        ...extra,
      };
      listeners.get(type)?.(event);
      return event;
    },
  };
}

function element(localName, attributes = {}, text, extra = {}) {
  const rect = { left: 10, top: 10, right: 40, bottom: 40, width: 30, height: 30 };
  return {
    ...target(),
    localName,
    id: attributes.id,
    namespaceURI: 'http://www.w3.org/1999/xhtml',
    childNodes: text ? [{ nodeType: 3, nodeValue: text, rect }] : [],
    style: { setProperty() {} },
    attachShadow() { return element('shadow'); },
    setAttribute(name, value) { attributes[name] = value; },
    getAttribute(name) { return attributes[name] ?? null; },
    getBoundingClientRect() { return rect; },
    closest(selector) {
      if (selector.startsWith('input') && localName === 'input') return this;
      return null;
    },
    append(...nodes) { for (const node of nodes) node.isConnected = true; this.childNodes.push(...nodes); },
    remove() { this.isConnected = false; },
    ...extra,
  };
}

function world() {
  const window = target();
  const timers = new Map();
  const html = element('html');
  const heading = element('h2', { id: 'pick' }, 'Picked heading');
  const image = element('img', { src: '/art.jpg', alt: 'Illustration' });
  const input = element('input', { type: 'password' }, 'Never include this', { value: 'Secret value' });
  const occluded = element('span', {}, 'Invisible text', { hiddenFixture: true });
  const document = {
    ...target(),
    documentElement: html,
    visibilityState: 'visible',
    baseURI: 'https://example.test/',
    createElement: element,
    createElementNS: (_, tag) => element(tag),
    createRange: () => ({
      selectNodeContents(node) { this.node = node; },
      getClientRects() { return [this.node.rect]; },
    }),
    elementFromPoint(x, y) {
      if (x < 20) return heading;
      if (x < 27) return image;
      if (x < 33) return input;
      return y < 20 ? occluded : null;
    },
  };
  const context = createContext({
    window, document, innerWidth: 100, innerHeight: 100, URL,
    CSS: { escape: (value) => value },
    MutationObserver: class { observe() {} disconnect() {} },
    AbortController: class {
      callbacks = [];
      signal = { add: (fn) => this.callbacks.push(fn) };
      abort() { for (const callback of this.callbacks) callback(); }
    },
    getComputedStyle: (node) => ({ display: 'block', opacity: node.hiddenFixture ? '0' : '1', visibility: 'visible' }),
    setTimeout(fn, ms) { const id = Symbol(); timers.set(id, { fn, ms }); return id; },
    clearTimeout(id) { timers.delete(id); },
  });
  return {
    window, context, timers,
    start: () => runInContext(picker, context),
    releaseTimers(ms) { for (const [, timer] of [...timers]) if (timer.ms === ms) timer.fn(); },
    open: () => html.childNodes.some((node) => node.isConnected),
  };
}

test('trusted lasso saves only visible, eligible data and clears its overlay', async () => {
  const page = world();
  const result = page.start();
  assert.equal(page.open(), true);
  assert.equal(page.window.fire('pointerdown', { isTrusted: false, clientX: 10, clientY: 10 }).prevented, undefined);
  const down = page.window.fire('pointerdown', { clientX: 10, clientY: 10 });
  assert.equal(down.prevented, true);
  assert.equal(down.stopped, true);
  for (const [clientX, clientY] of [[40, 10], [40, 40], [10, 40]]) {
    page.window.fire('pointermove', { clientX, clientY });
  }
  page.window.fire('pointerup', { clientX: 10, clientY: 10 });
  page.releaseTimers(0);
  const selected = JSON.parse(JSON.stringify(await result));
  assert.deepEqual(selected.elements.map((element) => element.tag_name), ['h2', 'img']);
  assert.match(selected.text, /Picked heading/);
  assert.doesNotMatch(selected.text, /Secret|Never include|Invisible/);
  assert.equal(selected.preview_image, 'https://example.test/art.jpg');
  assert.equal(selected.truncated, false);
  assert.equal(page.open(), false);
  assert.equal(page.context.__naruCancelRegionPicker, undefined);
  assert.equal(page.timers.size, 0);
});

test('reentry, Escape, and timeout each cancel and fully detach the picker', async () => {
  const page = world();
  const previous = page.start();
  const current = page.start();
  assert.equal(await previous, null);
  assert.equal(page.timers.size, 1);
  assert.equal(page.window.fire('keydown', { key: 'Escape' }).prevented, true);
  assert.equal(await current, null);
  assert.equal(page.open(), false);
  const expired = page.start();
  page.releaseTimers(60_000);
  assert.equal(await expired, null);
  assert.equal(page.open(), false);
  assert.equal(page.timers.size, 0);
});
