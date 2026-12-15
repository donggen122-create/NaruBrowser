'use strict';

// Selector chains, locator waits and retries (virtual clock), actions, key combinations and
// function-to-source conversion of cef-host/repl/prelude.js, with the fake host.
const test = require('node:test');
const assert = require('node:assert/strict');
const { createRepl, HostError, tab } = require('./fake-host.cjs');

const plain = value => JSON.parse(JSON.stringify(value));
const internals = host => host.global('__naruPrelude').internals;
const QUIET = { url: 'https://example.test/', title: 'Example', readyState: 'complete', quietMs: 5000, viewport: { width: 1440, height: 900 } };

test('selector chain: refs, CSS, >>, :nth(), text= and role=', () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const parse = text => plain(internals(host).parseSelector(text));
  assert.deepEqual(parse('e12'), { frame: '', chain: [{ k: 'ref', ref: 'e12', shown: 'e12' }] });
  assert.deepEqual(parse('[ref=e12]'), { frame: '', chain: [{ k: 'ref', ref: 'e12', shown: 'e12' }] });
  assert.deepEqual(parse(' f3e7 '), { frame: 'f3', chain: [{ k: 'ref', ref: 'e7', shown: 'f3e7' }] });
  assert.deepEqual(parse('[ref=f1e3]'), { frame: 'f1', chain: [{ k: 'ref', ref: 'e3', shown: 'f1e3' }] });
  assert.deepEqual(parse('div.card > a[href="/x>>y"]'), { frame: null, chain: [{ k: 'css', s: 'div.card > a[href="/x>>y"]' }] });
  assert.deepEqual(parse('ul.menu >> li:nth(2) >> a:nth(last)'), { frame: null, chain: [
    { k: 'css', s: 'ul.menu' }, { k: 'css', s: 'li' }, { k: 'nth', n: 2 }, { k: 'css', s: 'a' }, { k: 'nth', n: -1 }] });
  assert.deepEqual(parse('li:has-text("Buy >> now") >> button'), { frame: null, chain: [{ k: 'css', s: 'li:has-text("Buy >> now")' }, { k: 'css', s: 'button' }] });
  assert.deepEqual(parse('e4 >> span'), { frame: '', chain: [{ k: 'ref', ref: 'e4', shown: 'e4' }, { k: 'css', s: 'span' }] });
  assert.deepEqual(parse('text=Sign in'), { frame: null, chain: [{ k: 'text', text: 'Sign in' }] });
  assert.deepEqual(parse('text="Sign in"'), { frame: null, chain: [{ k: 'text', text: 'Sign in', exact: true }] });
  assert.deepEqual(parse('text=/sign\\s+in/i'), { frame: null, chain: [{ k: 'text', re: { source: 'sign\\s+in', flags: 'i' } }] });
  assert.deepEqual(parse('role=button[name="Save"] >> nth=0'), { frame: null, chain: [{ k: 'role', role: 'button', name: 'Save', exact: true }, { k: 'nth', n: 0 }] });
  assert.deepEqual(parse('css=li:nth-child(2)'), { frame: null, chain: [{ k: 'css', s: 'li:nth-child(2)' }] });
  for (const bad of ['', '   ', 'a >> ', ' >> b', ':nth(1)', null, undefined, 12]) {
    assert.throws(() => internals(host).parseSelector(bad), { message: 'Locator selector must be a non-empty string. Take a fresh snapshot and verify the ref exists.' }, String(bad));
  }
  assert.throws(() => internals(host).parseSelector('f1e2 >> f2e3'), /Snapshot refs already include frame identity/);
});

test('locator composition sends the whole chain, in the frame of its ref', async () => {
  const seen = [];
  const host = createRepl({ tabs: [tab('T1')], helper: { count: (args, a) => { seen.push({ f: a.f, chain: args[0] }); return 2; } } });
  const run = await host.exec(`
    await page.locator('ul >> li', { hasText: 'Milk' }).first().count();
    await page.locator('f2e9').locator('span').nth(3).count();
    await page.getByRole('button', { name: 'Save', exact: true, disabled: false }).last().count();
    await page.getByRole('heading', { name: /intro/i, level: 2 }).count();
    await page.getByText('Total', { exact: true }).filter({ hasText: /\\d+/ }).count();
    await page.getByLabel('Email').locator('input').getByText('x').count();
    console.log(String(page.locator('e5').locator('a:nth(1)').filter({ hasText: 'Go' })));
    console.log(page.getByRole('link', { name: 'Docs' }));
    console.log((await page.locator('li').all()).map(String).join(' | '));
  `);
  assert.equal(run.error, null);
  assert.deepEqual(seen.slice(0, 6), [
    { f: '', chain: [{ k: 'css', s: 'ul' }, { k: 'css', s: 'li' }, { k: 'hasText', text: 'Milk' }, { k: 'nth', n: 0 }] },
    { f: 'f2', chain: [{ k: 'ref', ref: 'e9', shown: 'f2e9' }, { k: 'css', s: 'span' }, { k: 'nth', n: 3 }] },
    { f: '', chain: [{ k: 'role', role: 'button', name: 'Save', exact: true, disabled: false }, { k: 'nth', n: -1 }] },
    { f: '', chain: [{ k: 'role', role: 'heading', re: { source: 'intro', flags: 'i' }, level: 2 }] },
    { f: '', chain: [{ k: 'text', text: 'Total', exact: true }, { k: 'hasText', re: { source: '\\d+', flags: '' } }] },
    { f: '', chain: [{ k: 'label', text: 'Email' }, { k: 'css', s: 'input' }, { k: 'text', text: 'x' }] },
  ]);
  assert.equal(run.out[0], 'Locator@e5 >> a >> nth=1 >> hasText="Go"');
  assert.equal(run.out[1], 'Locator@role=link[name="Docs"]');
  assert.equal(run.out[2], 'Locator@li >> nth=0 | Locator@li >> nth=1');
  const wrongFrame = await host.exec("page.locator('e1').locator('f1e2');");
  assert.equal(wrongFrame.error.message, 'Snapshot refs already include frame identity; use page.locator(ref) instead.');
  const empty = await host.exec("page.locator('');");
  assert.equal(empty.error.message, 'Locator selector must be a non-empty string. Take a fresh snapshot and verify the ref exists.');
});

test('locator.waitFor polls at 0, 20, 50, 100, 100, 500 ms and fails with the fixed text', async () => {
  const times = [];
  const host = createRepl({ tabs: [tab('T1')], helper: { waitState: (args, a, h) => { times.push(h.clock.now); return { ok: false, n: 0 }; } } });
  const start = host.clock.now;
  const run = await host.exec("await page.locator('#missing').waitFor();");
  assert.deepEqual(times.map(at => at - start), [0, 20, 70, 170, 270, 770, 1270, 1770, 2270, 2770, 3000]);
  assert.equal(run.error.name, 'TimeoutError');
  assert.equal(run.error.message, 'locator.waitFor: timed out after 3000ms waiting for Locator@#missing to be visible');
  const args = host.helperCalls('waitState')[0].a.args;
  assert.deepEqual(args, [[{ k: 'css', s: '#missing' }], 'visible']);
});

test('frame locators resolve nested owners again after replacement and never fall back to the main page', async () => {
  let attached = false;
  let inner = 'f2';
  const frames = [];
  const inputs = [];
  const host = createRepl({ tabs: [tab('T1')], handlers: {
    'frame.child': ({ f, chain }) => {
      if (chain[0].s === '#outer') return attached ? { f: 'f1' } : null;
      assert.equal(f, 'f1');
      assert.deepEqual(chain.map(step => step.s), ['section', 'iframe']);
      return { f: inner };
    },
    'frame.offset': ({ f }) => { assert.equal(f, 'f2'); return { x: 30, y: 40 }; },
    'input.text': args => inputs.push(args),
  }, helper: {
    read: ([chain, what], { f }) => {
      assert.equal(chain[0].k, 'label');
      frames.push(f);
      return { n: 1, v: what === 'boundingBox' ? { x: 1, y: 2, width: 10, height: 9 } : f };
    },
    fillPrepare: () => ({ n: 1, state: 'insert' }),
  } });
  let run = await host.exec(`
    globalThis.field = page.frameLocator('#outer').locator('section').frameLocator('iframe').getByLabel('Name');
    console.log(await field.count(), await field.isHidden());
    await field.waitFor({ state: 'detached', timeout: 0 });
  `);
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ['0 true']);
  assert.deepEqual(frames, []);
  attached = true;
  run = await host.exec("console.log(await field.boundingBox()); await field.fill('Naru');");
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ['{ x: 31, y: 42, width: 10, height: 9 }']);
  assert.equal(inputs[0].f, 'f2');
  inner = 'f3';
  run = await host.exec('console.log(await field.inputValue());');
  assert.deepEqual(run.out, ['f3']);
  assert.deepEqual(frames, ['f2', 'f3']);
});

test('locator.waitFor: states, custom timeout and success as soon as the state holds', async () => {
  let calls = 0;
  const host = createRepl({ tabs: [tab('T1')], helper: { waitState: args => ({ ok: args[1] === 'hidden' ? ++calls >= 3 : false, n: 1 }) } });
  const start = host.clock.now;
  let run = await host.exec("await page.locator('#x').waitFor({ state: 'hidden' }); console.log('hidden now');");
  assert.deepEqual(run.out, ['hidden now']);
  assert.equal(host.clock.now - start, 70);
  run = await host.exec("await page.locator('#x').waitFor({ state: 'detached', timeout: 150 });");
  assert.equal(run.error.message, 'locator.waitFor: timed out after 150ms waiting for Locator@#x to be detached');
  run = await host.exec("await page.locator('#x').waitFor({ state: 'gone' });");
  assert.match(run.error.message, /state must be attached, detached, visible or hidden/);
  run = await host.exec("await page.waitForSelector('#x', { state: 'attached', timeout: 40 });");
  assert.equal(run.error.message, 'locator.waitFor: timed out after 40ms waiting for Locator@#x to be attached');
});

test('reads wait for one element, refuse several, and stale refs fail at once', async () => {
  let n = 0;
  const host = createRepl({ tabs: [tab('T1')], helper: {
    read: args => {
      const what = args[1];
      if (args[0][0].k === 'ref') throw new HostError('Ref "e9" is stale \u2014 the element was removed or the page changed. Take a new snapshot and retry.', 'RefStaleError');
      if (args[0][0].s === '.many') return { n: 4 };
      if (args[0][0].s === '.none') return { n: 0 };
      if (what === 'textContent') return ++n < 3 ? { n: 0 } : { n: 1, v: 'Hello' };
      if (what === 'getAttribute') return { n: 1, v: args[2] === 'href' ? '/docs' : null };
      if (what === 'boundingBox') return { n: 1, v: { x: 1, y: 2, width: 3, height: 4 } };
      return { n: 1, v: true };
    },
  } });
  let run = await host.exec(`
    console.log(await page.locator('.late').textContent());
    console.log(await page.locator('a').getAttribute('href'), await page.locator('a').getAttribute('rel'));
    console.log(await page.locator('.none').isVisible(), await page.locator('.none').isHidden(), await page.locator('a').isEnabled());
    console.log(await page.locator('a').boundingBox());
  `);
  assert.deepEqual(run.out, ['Hello', '/docs null', 'false true true', '{ x: 1, y: 2, width: 3, height: 4 }']);
  run = await host.exec("await page.locator('.many').innerText();");
  assert.equal(run.error.message, 'locator.innerText: strict mode violation: Locator@.many resolved to 4 elements. Use .first(), .nth(n) or a ref from a fresh snapshot.');
  const start = host.clock.now;
  run = await host.exec("await page.locator('.none').inputValue();");
  assert.equal(run.error.message, 'locator.inputValue: timed out after 3000ms waiting for Locator@.none to be attached');
  assert.equal(host.clock.now - start, 3000);
  const before = host.clock.now;
  run = await host.exec("await page.locator('e9').textContent();");
  assert.equal(run.error.name, 'RefStaleError');
  assert.equal(run.error.message, 'Ref "e9" is stale \u2014 the element was removed or the page changed. Take a new snapshot and retry.');
  assert.equal(host.clock.now, before, 'no waiting on a stale ref');
});

test('click: waits until ready, sends one trusted click at the point the helper computed, then lets the page settle', async () => {
  const states = [{ state: 'missing', n: 0 }, { state: 'hidden' }, { state: 'moving' }, { state: 'ok', x: 120.5, y: 48, box: {}, retargeted: '' }];
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { actionable: () => states.shift(), pageState: () => QUIET },
    handlers: { 'input.mouse': () => ({}) },
  });
  const start = host.clock.now;
  const run = await host.exec("await page.locator('e7').click();");
  assert.equal(run.error, null);
  assert.equal(host.clock.now - start, 170 + 250, 'ready on the fourth poll (0, 20, 50, 100), then the quiet window after the click');
  const sent = host.opsOf('input.mouse');
  assert.equal(sent.length, 1);
  assert.deepEqual(sent[0].a, { t: 'T1', f: '', type: 'click', x: 120.5, y: 48, button: 'left', clickCount: 1, modifiers: 0, delay: 0 });
  assert.equal(host.helperCalls('pageState').length, 1, 'the settle check ran once, after the quiet window');
  assert.deepEqual(host.helperCalls('actionable')[0].a.args, [[{ k: 'ref', ref: 'e7', shown: 'e7' }], { force: false }]);
});

test('click options: button, clickCount, modifiers, position, force, trial; dblclick; iframe refs keep their frame', async () => {
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { actionable: () => ({ state: 'ok', x: 10, y: 20 }), pageState: () => QUIET },
    handlers: { 'input.mouse': () => ({}) },
  });
  const run = await host.exec(`
    await page.locator('f1e2').click({ button: 'right', clickCount: 3, modifiers: ['Shift', 'ControlOrMeta'], position: { x: 4, y: 5 }, force: true, delay: 30 });
    await page.locator('a').dblclick();
    await page.locator('a').click({ trial: true });
    await page.click('#go');
  `);
  assert.equal(run.error, null);
  const sent = host.opsOf('input.mouse').map(request => request.a);
  assert.deepEqual(sent[0], { t: 'T1', f: 'f1', type: 'click', x: 10, y: 20, button: 'right', clickCount: 3, modifiers: 10, delay: 30 });
  assert.deepEqual(sent[1], { t: 'T1', f: '', type: 'click', x: 10, y: 20, button: 'left', clickCount: 2, modifiers: 0, delay: 0 });
  assert.equal(sent.length, 3, 'a trial click sends nothing');
  assert.deepEqual(host.helperCalls('actionable')[0].a.args[1], { force: true, position: { x: 4, y: 5 } });
});

test('click: an obscured element is retried at 0, 100 and 200 ms, then the reason is thrown', async () => {
  for (const message of ['Element is obscured by another element', 'Element is obscured at click point', 'Element is not receiving pointer events']) {
    const times = [];
    const host = createRepl({ tabs: [tab('T1')], helper: { actionable: (args, a, h) => { times.push(h.clock.now); return { state: 'obscured', message }; } } });
    const start = host.clock.now;
    const run = await host.exec("await page.locator('#covered').click();");
    assert.equal(run.error.message, message);
    assert.deepEqual(times.map(at => at - start), [0, 100, 300]);
    assert.equal(host.opsOf('input.mouse').length, 0);
  }
});

test('click: an overlay that goes away within the retries lets the click through', async () => {
  let calls = 0;
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { actionable: () => (++calls < 3 ? { state: 'obscured', message: 'Element is obscured by another element' } : { state: 'ok', x: 1, y: 2 }), pageState: () => QUIET },
    handlers: { 'input.mouse': () => ({}) },
  });
  const run = await host.exec("await page.locator('#covered').click();");
  assert.equal(run.error, null);
  assert.equal(host.opsOf('input.mouse').length, 1);
});

test('click: never ready within 5 s -> "Element did not become clickable in time"; never found -> the locator wait text', async () => {
  let host = createRepl({ tabs: [tab('T1')], helper: { actionable: () => ({ state: 'disabled' }) } });
  let start = host.clock.now;
  let run = await host.exec("await page.locator('button').click();");
  assert.equal(run.error.message, 'Element did not become clickable in time');
  assert.equal(host.clock.now - start, 5000);
  host = createRepl({ tabs: [tab('T1')], helper: { actionable: () => ({ state: 'moving' }) } });
  run = await host.exec("await page.locator('button').click({ timeout: 300 });");
  assert.equal(run.error.message, 'Element did not become clickable in time');
  host = createRepl({ tabs: [tab('T1')], helper: { actionable: () => ({ state: 'missing', n: 0 }) } });
  start = host.clock.now;
  run = await host.exec("await page.locator('#nope').click();");
  assert.equal(run.error.message, 'locator.click: timed out after 5000ms waiting for Locator@#nope to be attached');
  host = createRepl({ tabs: [tab('T1')], helper: { actionable: () => ({ state: 'strict', n: 3 }) } });
  run = await host.exec("await page.locator('li').click();");
  assert.match(run.error.message, /^locator\.click: strict mode violation: Locator@li resolved to 3 elements\./);
});

test('click: the settle wait watches for a navigation and gives up quietly', async () => {
  const answers = [
    { ...QUIET, navigating: true },
    null,                                           // the document is changing: the helper call fails
    { ...QUIET, readyState: 'loading', quietMs: 10 },
    { ...QUIET, quietMs: 100 },
    { ...QUIET, quietMs: 260, url: 'https://example.test/next', title: 'Next' },
  ];
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { actionable: () => ({ state: 'ok', x: 1, y: 2 }), pageState: () => { const next = answers.shift(); if (!next) throw new HostError('Cannot find context with specified id'); return next; } },
    handlers: { 'input.mouse': () => ({}) },
  });
  let run = await host.exec("await page.locator('a').click(); console.log(page.url());");
  assert.deepEqual(run.out, ['https://example.test/next']);
  assert.equal(answers.length, 0);
  // A page that never goes quiet costs at most 3 s per action and does not fail it.
  const busy = createRepl({
    tabs: [tab('T1')],
    helper: { actionable: () => ({ state: 'ok', x: 1, y: 2 }), pageState: () => ({ ...QUIET, quietMs: 3 }) },
    handlers: { 'input.mouse': () => ({}) },
  });
  const start = busy.clock.now;
  run = await busy.exec("await page.locator('a').click();");
  assert.equal(run.error, null);
  assert.equal(busy.clock.now - start, 3000);
});

test('fill: prepares the element, then the host inserts the text; clear and set-style inputs need no insert', async () => {
  const states = [{ n: 0 }, { n: 1, state: 'hidden' }, { n: 1, state: 'insert' }];
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { fillPrepare: args => (args[1] === '' || args[1] === '2026-11-13' ? { n: 1, state: 'done' } : states.shift() || { n: 1, state: 'insert' }) },
    handlers: { 'input.text': () => ({}) },
  });
  const start = host.clock.now;
  const run = await host.exec(`
    await page.locator('e3').fill('hello world');
    await page.locator('e3').clear();
    await page.locator('input[type=date]').fill('2026-11-13');
    await page.fill('#name', 'second');
  `);
  assert.equal(run.error, null);
  assert.equal(host.clock.now - start, 70, 'the first fill waited for the element to show up');
  const sent = host.opsOf('input.text').map(request => request.a);
  assert.deepEqual(sent, [{ t: 'T1', f: '', text: 'hello world' }, { t: 'T1', f: '', text: 'second' }]);
  assert.deepEqual(host.helperCalls('fillPrepare').slice(0, 3).map(request => request.a.args[1]), ['hello world', 'hello world', 'hello world']);
});

test('fill: not editable in time names what was missing; other element kinds fail at once', async () => {
  let host = createRepl({ tabs: [tab('T1')], helper: { fillPrepare: () => ({ n: 1, state: 'readonly' }) } });
  let run = await host.exec("await page.locator('#ro').fill('x');");
  assert.equal(run.error.message, 'locator.fill: timed out after 5000ms waiting for Locator@#ro to be editable');
  host = createRepl({ tabs: [tab('T1')], helper: { fillPrepare: () => ({ n: 1, state: 'disabled' }) } });
  run = await host.exec("await page.locator('#off').fill('x', { timeout: 100 });");
  assert.equal(run.error.message, 'locator.fill: timed out after 100ms waiting for Locator@#off to be enabled');
  host = createRepl({ tabs: [tab('T1')], helper: { fillPrepare: () => { throw new HostError('Element is not an <input>, <textarea> or [contenteditable] element'); } } });
  const start = host.clock.now;
  run = await host.exec("await page.locator('div').fill('x');");
  assert.equal(run.error.message, 'Element is not an <input>, <textarea> or [contenteditable] element');
  assert.equal(host.clock.now, start);
  run = await host.exec("await page.locator('div').fill();");
  assert.match(run.error.message, /value must be a string/);
});

test('key combinations become Input.dispatchKeyEvent sequences', () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const keys = combo => plain(internals(host).keySequence(combo));
  assert.deepEqual(keys('a'), [
    { type: 'keyDown', key: 'a', code: 'KeyA', vk: 65, modifiers: 0, text: 'a' },
    { type: 'keyUp', key: 'a', code: 'KeyA', vk: 65, modifiers: 0 }]);
  assert.deepEqual(keys('Enter'), [
    { type: 'keyDown', key: 'Enter', code: 'Enter', vk: 13, modifiers: 0, text: '\r' },
    { type: 'keyUp', key: 'Enter', code: 'Enter', vk: 13, modifiers: 0 }]);
  assert.deepEqual(keys('Control+a'), [
    { type: 'rawKeyDown', key: 'Control', code: 'ControlLeft', vk: 17, modifiers: 2, location: 1 },
    { type: 'rawKeyDown', key: 'a', code: 'KeyA', vk: 65, modifiers: 2 },
    { type: 'keyUp', key: 'a', code: 'KeyA', vk: 65, modifiers: 2 },
    { type: 'keyUp', key: 'Control', code: 'ControlLeft', vk: 17, modifiers: 0, location: 1 }]);
  assert.deepEqual(keys('ControlOrMeta+c'), keys('Control+c'));
  assert.deepEqual(keys('Shift+Tab').map(event => [event.type, event.key, event.modifiers]), [
    ['rawKeyDown', 'Shift', 8], ['rawKeyDown', 'Tab', 8], ['keyUp', 'Tab', 8], ['keyUp', 'Shift', 0]]);
  assert.deepEqual(keys('Shift+a')[1], { type: 'keyDown', key: 'A', code: 'KeyA', vk: 65, modifiers: 8, text: 'A' });
  assert.deepEqual(keys('Control+Shift+ArrowLeft').map(event => event.modifiers), [2, 10, 10, 10, 2, 0]);
  assert.deepEqual(keys('Alt+F4')[1], { type: 'rawKeyDown', key: 'F4', code: 'F4', vk: 115, modifiers: 1 });
  assert.deepEqual(keys('Control++')[1], { type: 'rawKeyDown', key: '+', code: 'Equal', vk: 187, modifiers: 2 });
  assert.deepEqual(keys('+')[0], { type: 'keyDown', key: '+', code: 'Equal', vk: 187, modifiers: 0, text: '+' });
  assert.deepEqual(keys(' ')[0], { type: 'keyDown', key: ' ', code: 'Space', vk: 32, modifiers: 0, text: ' ' });
  assert.deepEqual(keys('Space')[0], keys(' ')[0]);
  assert.deepEqual(keys('\ud55c')[0], { type: 'keyDown', key: '\ud55c', code: '', vk: 0, modifiers: 0, text: '\ud55c' });
  assert.deepEqual(keys('Delete')[0], { type: 'rawKeyDown', key: 'Delete', code: 'Delete', vk: 46, modifiers: 0 });
  assert.throws(() => internals(host).keySequence('Hyper+a'), { message: 'Unknown key: "Hyper"' });
  assert.throws(() => internals(host).keySequence('a+b'), { message: 'Unknown modifier: "a"' });
  assert.throws(() => internals(host).keySequence('NoSuchKey'), { message: 'Unknown key: "NoSuchKey"' });
});

test('press, type and the keyboard object: focus first, held modifiers carry over', async () => {
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { focus: () => ({ n: 1 }), pageState: () => QUIET },
    handlers: { 'input.keys': () => ({}), 'input.text': () => ({}) },
  });
  const run = await host.exec(`
    await page.locator('e2').press('Control+Enter');
    await page.locator('e2').pressSequentially('Hi\\uD55C', { delay: 10 });
    await page.keyboard.down('Shift');
    await page.keyboard.press('ArrowRight');
    await page.keyboard.up('Shift');
    await page.keyboard.insertText('pasted');
  `);
  assert.equal(run.error, null);
  assert.equal(host.helperCalls('focus').length, 2);
  const keys = host.opsOf('input.keys').map(request => request.a.seq.map(event => event.type[0] + ':' + event.key + ':' + event.modifiers).join(' '));
  assert.deepEqual(keys, [
    'r:Control:2 r:Enter:2 k:Enter:2 k:Control:0',
    'k:H:0 k:H:0',
    'k:i:0 k:i:0',
    'r:Shift:8',
    'r:ArrowRight:8 k:ArrowRight:8',
    'k:Shift:0',
  ]);
  assert.deepEqual(host.opsOf('input.text').map(request => request.a.text), ['\ud55c', 'pasted']);
});

test('mouse object: coordinates are page coordinates and steps are interpolated', async () => {
  const host = createRepl({ tabs: [tab('T1')], handlers: { 'input.mouse': () => ({}) } });
  const run = await host.exec(`
    await page.mouse.move(100, 50, { steps: 2 });
    await page.mouse.down();
    await page.mouse.up();
    await page.mouse.click(10, 20, { button: 'middle' });
    await page.mouse.dblclick(30, 40);
    await page.mouse.wheel(0, 240);
  `);
  assert.equal(run.error, null);
  const sent = host.opsOf('input.mouse').map(request => [request.a.type, request.a.x, request.a.y, request.a.button, request.a.clickCount, request.a.deltaY, request.a.f]);
  assert.deepEqual(sent, [
    ['move', 50, 25, 'left', 1, undefined, undefined], ['move', 100, 50, 'left', 1, undefined, undefined],
    ['down', 100, 50, 'left', 1, undefined, undefined], ['up', 100, 50, 'left', 1, undefined, undefined],
    ['click', 10, 20, 'middle', 1, undefined, undefined], ['click', 30, 40, 'left', 2, undefined, undefined],
    ['wheel', 30, 40, 'left', 1, 240, undefined]]);
});

test('selectOption, check and uncheck', async () => {
  const boxes = { '#a': false, '#b': true };
  const host = createRepl({
    tabs: [tab('T1')],
    helper: {
      selectOption: args => ({ n: 1, state: 'done', values: [].concat(args[1]).map(String) }),
      checkedState: args => ({ n: 1, checked: boxes[args[0][0].s], radio: args[0][0].s === '#radio-on' }),
      actionable: () => ({ state: 'ok', x: 5, y: 5 }),
      pageState: () => QUIET,
    },
    handlers: { 'input.mouse': (a, h) => { const last = h.helperCalls('actionable').at(-1).a.args[0][0].s; if (last !== '#stuck') boxes[last] = !boxes[last]; return {}; } },
  });
  let run = await host.exec(`
    console.log(await page.locator('select').selectOption(['kr', 'jp']));
    await page.locator('#a').check();
    await page.locator('#a').check();
    await page.locator('#b').uncheck();
    await page.locator('#b').setChecked(false);
  `);
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ["[ 'kr', 'jp' ]"]);
  assert.equal(host.opsOf('input.mouse').length, 2, 'already in the wanted state: no click');
  assert.deepEqual(boxes, { '#a': true, '#b': false });
  boxes['#stuck'] = false;
  run = await host.exec("await page.locator('#stuck').check();");
  assert.equal(run.error.message, 'Clicking the checkbox did not change its state');
  boxes['#radio-on'] = true;
  run = await host.exec("await page.locator('#radio-on').uncheck();");
  assert.match(run.error.message, /a radio button cannot be unchecked/);
});

test('hover, focus, blur, scrollIntoViewIfNeeded, dispatchEvent, tap and dragTo', async () => {
  const host = createRepl({
    tabs: [tab('T1')],
    helper: {
      actionable: args => (args[0][0].s === '#to' ? { state: 'ok', x: 300, y: 200 } : { state: 'ok', x: 100, y: 100 }),
      focus: () => ({ n: 1 }), blur: () => ({ n: 1 }), scrollIntoView: () => ({ n: 1 }), dispatchEvent: () => ({ n: 1 }), pageState: () => QUIET,
    },
    handlers: { 'input.mouse': () => ({}), 'input.tap': () => ({}) },
  });
  const run = await host.exec(`
    await page.locator('#from').hover();
    await page.locator('#from').focus();
    await page.locator('#from').blur();
    await page.locator('#from').scrollIntoViewIfNeeded();
    await page.locator('#from').dispatchEvent('click', { detail: 2 });
    await page.locator('#from').tap();
    await page.locator('#from').dragTo(page.locator('#to'));
  `);
  assert.equal(run.error, null);
  assert.deepEqual(host.helperCalls('actionable')[0].a.args[1], { force: false, enabled: false });
  assert.deepEqual(host.helperCalls('dispatchEvent')[0].a.args.slice(1), ['click', { detail: 2 }]);
  assert.deepEqual(host.opsOf('input.tap')[0].a, { t: 'T1', f: '', x: 100, y: 100, modifiers: 0 });
  const mouse = host.opsOf('input.mouse').map(request => [request.a.type, request.a.x, request.a.y]);
  assert.deepEqual(mouse, [['move', 100, 100], ['move', 100, 100], ['down', 100, 100], ['move', 200, 150], ['move', 300, 200], ['up', 300, 200]]);
});

test('evaluate: functions travel as source text and cannot capture; strings are expressions unless they are functions', async () => {
  const host = createRepl({ tabs: [tab('T1')], handlers: { 'page.evaluate': a => (a.chain ? { ok: true, v: { n: a.all ? 2 : 1, v: 'el' } } : { v: 42 }) } });
  const run = await host.exec(`
    const outside = 'captured?';
    console.log(await page.evaluate(() => document.title));
    await page.evaluate(async (arg) => arg.a + 1, { a: 1 });
    await page.evaluate(function named(x) { return outside + x; }, 'y');
    await page.evaluate('document.querySelectorAll("a").length');
    await page.evaluate('(a, b) => a', [1, 2]);
    await page.evaluate('async function f() { return 1 }');
    await page.evaluate(x => x, undefined, { world: 'isolated', userGesture: true });
    const api = { read(el) { return el.id; }, async load() { return 1; } };
    await page.evaluate(api.read);
    await page.evaluate(api.load);
    console.log(await page.locator('e4').evaluate((el, suffix) => el.id + suffix, '!'));
    console.log(await page.locator('li').evaluateAll(els => els.length));
    console.log(await page.$$eval('li', els => els.length));
  `);
  assert.equal(run.error, null);
  const sent = host.opsOf('page.evaluate').map(request => request.a);
  assert.deepEqual(sent[0], { fn: '() => document.title', t: 'T1', f: '', world: 'main', userGesture: false });
  assert.deepEqual(sent[1], { fn: 'async (arg) => arg.a + 1', arg: { a: 1 }, t: 'T1', f: '', world: 'main', userGesture: false });
  assert.equal(sent[2].fn, 'function named(x) { return outside + x; }');
  assert.equal(sent[2].arg, 'y');
  assert.deepEqual([sent[3].expr, sent[3].fn], ['document.querySelectorAll("a").length', undefined]);
  assert.deepEqual([sent[4].fn, sent[4].arg], ['(a, b) => a', [1, 2]]);
  assert.equal(sent[5].fn, 'async function f() { return 1 }');
  assert.deepEqual([sent[6].world, sent[6].userGesture, 'arg' in sent[6]], ['isolated', true, false]);
  assert.equal(sent[7].fn, 'function read(el) { return el.id; }');
  assert.equal(sent[8].fn, 'async function load() { return 1; }');
  assert.deepEqual(sent[9], { fn: '(el, suffix) => el.id + suffix', arg: '!', t: 'T1', f: '', chain: [{ k: 'ref', ref: 'e4', shown: 'e4' }] });
  assert.equal(sent[10].all, true);
  assert.deepEqual(run.out, ['42', 'el', 'el', '[warning] page.$$eval() is deprecated here; use page.locator(selector).evaluateAll(fn, arg).', 'el']);
  for (const [code, pattern] of [
    ['await page.evaluate(Math.max);', /native or bound functions cannot run in the page/],
    ['await page.evaluate((() => 1).bind(null));', /native or bound functions cannot run in the page/],
    ['await page.evaluate(42);', /expected a function or a string of JavaScript/],
    ['await page.evaluate(x => x, () => 1);', /the argument must be JSON-serializable/],
    ['const ring = {}; ring.self = ring; await page.evaluate(x => x, ring);', /the argument must be JSON-serializable/],
    ["await page.locator('a').evaluate('document.title');", /expected a function of the element/],
  ]) {
    const failed = await host.exec(code);
    assert.match(failed.error.message, pattern, code);
  }
});

test('page.$ and page.$$ warn and hand back locators', async () => {
  const host = createRepl({ tabs: [tab('T1')], helper: { count: args => (args[0][0].s === '.none' ? 0 : 2) } });
  const run = await host.exec(`
    console.log(String(await page.$('.item')), await page.$('.none'));
    console.log((await page.$$('.item')).length);
  `);
  assert.equal(run.error, null);
  assert.match(run.out[0], /^\[warning\] page\.\$\(\) is deprecated here; use page\.locator\(selector\)/);
  assert.equal(run.out.at(-3), 'Locator@.item >> nth=0 null');
  assert.match(run.out.at(-2), /^\[warning\] page\.\$\$\(\) is deprecated here/);
  assert.equal(run.out.at(-1), '2');
});

test('locator.screenshot clips to the element box and adds the frame offset', async () => {
  const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { rect: args => ({ n: 1, visible: true, x: 10, y: 20, width: 100, height: 40, margin: args[1] }) },
    handlers: { 'frame.offset': () => ({ x: 300, y: 500 }), 'page.screenshot': () => ({ data: PNG, mime: 'image/png' }) },
  });
  const run = await host.exec("const shot = await page.locator('f1e5').screenshot(); console.log(shot, shot.length > 10, shot.toString('base64').slice(0, 8));");
  assert.equal(run.error, null);
  assert.match(run.out[0], /^<image png, \d+ bytes> true iVBORw0K$/);
  assert.deepEqual(host.opsOf('page.screenshot')[0].a, { t: 'T1', type: 'webp', fullPage: false, clip: { x: 310, y: 520, width: 100, height: 40 } });
  assert.equal(host.helperCalls('rect')[0].a.args[1], 8, 'default margin');
  assert.equal(host.helperCalls('rect')[0].a.f, 'f1');
});

test('file input selects paths and clears through the dedicated host op in the locator frame', async () => {
  let resolve = 1;
  const host = createRepl({
    tabs: [tab('T1')],
    handlers: { 'page.setInputFiles': () => null },
    helper: { waitState: () => ({ n: resolve, ok: resolve !== 0 }) },
  });
  const run = await host.exec(`
    await page.setInputFiles('input[type=file]', 'attachments/source.txt');
    await page.locator('f2e4').setInputFiles(['artifacts/report.pdf', 'tmp/notes.txt']);
    await page.locator('#input').setInputFiles(null);
  `);
  assert.equal(run.error, null);
  assert.deepEqual(host.opsOf('page.setInputFiles').map(({ a }) => a), [
    { t: 'T1', f: '', chain: [{ k: 'css', s: 'input[type=file]' }], paths: ['attachments/source.txt'] },
    { t: 'T1', f: 'f2', chain: [{ k: 'ref', ref: 'e4', shown: 'f2e4' }], paths: ['artifacts/report.pdf', 'tmp/notes.txt'] },
    { t: 'T1', f: '', chain: [{ k: 'css', s: '#input' }], paths: [] },
  ]);
  for (const invalid of [undefined, 3, {}, ['tmp/item.txt', {}], Array(33).fill('tmp/item.txt')]) {
    const bad = await host.exec(`await page.setInputFiles('#input', ${JSON.stringify(invalid)});`);
    assert.equal(bad.error.name, 'TypeError');
  }
  resolve = 2;
  const ambiguous = await host.exec("await page.setInputFiles('input', 'tmp/item.txt');");
  assert.match(ambiguous.error.message, /strict mode violation/);
  assert.equal(host.opsOf('page.setInputFiles').length, 3, 'only the successful calls reach the host setter');
});
