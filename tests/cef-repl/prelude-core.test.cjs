'use strict';

// Channel, run hooks, output rules, timers, hidden globals, later-stage stubs and error text
// of cef-host/repl/prelude.js, with the fake host.   node --test tests/cef-repl/*.test.cjs
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { createRepl, HostError, tab, PRELUDE, HELPER, MANIFEST, REPL_DIR } = require('./fake-host.cjs');

test('fs.readdir sends a session folder to the file-read operation', async () => {
  const host = createRepl({ handlers: { 'fs.readdir': ({ path }) => path === 'attachments' ? ['a.txt', 'b.txt'] : [] } });
  const run = await host.exec("console.log((await fs.readdir('attachments')).join(','))");
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ['a.txt,b.txt']);
});

test('session file content validates encoding and preserves the selected byte range', async () => {
  let saved;
  const host = createRepl({ handlers: {
    'fs.writeFile': args => { saved = args.data; return null; },
    'fs.readFile': () => saved,
  } });
  const run = await host.exec(`
    const bytes = new Uint8Array([9, 0, 255, 7]);
    await fs.writeFile('tmp/test.bin', bytes.subarray(1, 3));
    console.log(await fs.readFile('tmp/test.bin', 'base64'));
    console.log(Array.from(await fs.readFile('tmp/test.bin')).join(','));
    try { await fs.writeFile('tmp/test.bin', 'x', { flag: 'a' }); } catch (e) { console.log(e.name); }
  `);
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ['AP8=', '0,255', 'TypeError']);
  assert.equal(host.opsOf('fs.writeFile').length, 1);
});

const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';

test('channel: a request carries {i, op, a} and the reply settles the promise', async () => {
  const host = createRepl({ tabs: [tab('T1')], handlers: { 'tabs.list': () => [{ targetId: 'X', url: 'https://a.test/', title: 'A', active: true, windowId: 1 }] } });
  const run = await host.exec('const list = await listBrowserTabs(); console.log(list.length, list[0].title);');
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ['1 A']);
  const request = host.opsOf('tabs.list')[0];
  assert.ok(request.i > 0);
  assert.deepEqual(request.a, {});
});

test('channel: a failed operation rejects with the host name and message, and the stack reaches the model line', async () => {
  const host = createRepl({ tabs: [tab('T1')], handlers: { 'tabs.list': () => { throw new HostError('Blocked by policy', 'PermissionDeniedError'); } } });
  const run = await host.exec('console.log("before");\nawait listBrowserTabs();');
  assert.equal(run.error.name, 'PermissionDeniedError');
  assert.equal(run.error.message, 'Blocked by policy');
  assert.deepEqual(run.out, ['before'], 'output before the error is kept');
  assert.match(run.formatted, /^Error: PermissionDeniedError: Blocked by policy\n {4}at .*repl\.js:2:\d+/);
  assert.doesNotMatch(run.formatted, /naru-prelude\.js/);
});

test('channel: replies for unknown ids and broken JSON are ignored', () => {
  const host = createRepl({ tabs: [tab('T1')] });
  host.begin();
  host.context.__naruReply('{"i":999,"ok":true,"v":1}');
  host.context.__naruReply('not json');
  host.end();
});

test('run hooks: tabs and page follow the tab table; page survives runs; the active tab is the fallback', async () => {
  const host = createRepl({ tabs: [tab('T1', 'https://one.test/', 'One'), tab('T2', 'https://two.test/', 'Two')], active: 'T2' });
  let state = host.begin();
  assert.deepEqual(state, { run: 1, page: 'T2', tabs: 2 });
  host.end();
  let run = await host.exec('console.log(tabs.length, page.url(), page === tabs[1]); page = tabs[0];');
  assert.deepEqual(run.out, ['2 https://two.test/ true']);
  assert.deepEqual(host.activated, ['T1'], 'assigning page tells the host');
  run = await host.exec('console.log(page.url());');
  assert.deepEqual(run.out, ['https://one.test/'], 'the previous page is kept');
  host.tabs = [tab('T2', 'https://two.test/changed', 'Two')];
  host.active = 'T2';
  run = await host.exec('console.log(tabs.length, page.url());');
  assert.deepEqual(run.out, ['1 https://two.test/changed'], 'a page that is gone falls back to the active tab');
  assert.equal(run.end.page, 'T2');
  assert.equal(run.end.url, 'https://two.test/changed');
  host.tabs = [];
  run = await host.exec('console.log(page, tabs.length);');
  assert.deepEqual(run.out, ['null 0']);
});

test('run hooks: page only takes tracked tabs, tabs is read-only', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  let run = await host.exec('page = {};');
  assert.match(run.error.message, /`page` must be one of tabs\[i\]/);
  run = await host.exec('tabs = [];');
  assert.match(run.error.message, /`tabs` is read-only/);
  run = await host.exec('page = null; console.log(page);');
  assert.deepEqual(run.out, ['null']);
});

test('run hooks: ending a run clears timers, rejects waiting operations and stops later ones', async () => {
  let release;
  const host = createRepl({ tabs: [tab('T1')], handlers: { 'tabs.list': () => new Promise(resolve => { release = resolve; }) } });
  host.begin({ code: '' });
  vm.runInContext(`
    globalThis.fired = 0;
    setTimeout(() => { fired++; }, 50);
    setInterval(() => { fired++; }, 10);
    globalThis.waiting = listBrowserTabs().then(() => 'ok', error => error.name + ': ' + error.message);
    console.log('pending output');
  `, host.context);
  assert.equal(host.clock.timers.size, 2);
  const end = host.end('timeout');
  assert.equal(end.timers, 2);
  assert.equal(end.pending, 1);
  assert.equal(host.clock.timers.size, 0, 'no model timer survives the run');
  assert.deepEqual(host.out, ['pending output'], 'buffered output is flushed by endRun');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(await host.global('waiting'), 'AbortError: The REPL run ended before this operation finished (timeout).');
  assert.equal(host.global('fired'), 0);
  // After the run: operations are refused and output is dropped.
  const late = vm.runInContext('listBrowserTabs().catch(error => error.name)', host.context);
  vm.runInContext('console.log("late")', host.context);
  assert.equal(await late, 'AbortError');
  assert.deepEqual(host.out, ['pending output']);
  assert.equal(release, undefined, 'the operation was still waiting at the host');
});

test('timers: sleep and setTimeout work inside a run and clearTimeout cancels', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const started = host.clock.now;
  const run = await host.exec(`
    let hits = [];
    const id = setTimeout(() => hits.push('cancelled'), 10);
    clearTimeout(id);
    setTimeout((a, b) => hits.push(a + b), 20, 'x', 'y');
    await sleep(100);
    console.log(hits.join(','));
  `);
  assert.deepEqual(run.out, ['xy']);
  assert.equal(host.clock.now - started, 100);
  const bad = await host.exec('await sleep(-1);');
  assert.match(bad.error.message, /sleep\(ms\) expects a non-negative number/);
});

test('output: strings as they are, values joined by a space, one piece per console.log', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const run = await host.exec(`
    console.log('plain "text"\\nsecond line');
    console.log('a', 1, true, null, undefined, 10n, Symbol('s'));
    console.log({ a: 1, b: 'two', c: [1, 2, 3] });
    console.log();
  `);
  assert.deepEqual(run.out, ['plain "text"\nsecond line', 'a 1 true null undefined 10n Symbol(s)', "{ a: 1, b: 'two', c: [ 1, 2, 3 ] }", '']);
});

test('output: objects are expanded to depth 6 and no further', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const run = await host.exec(`
    const deep = { l1: { l2: { l3: { l4: { l5: { l6: { l7: { l8: 'bottom' } } } } } } } };
    console.log(deep);
    console.log({ list: [[[[[[[['x']]]]]]]] });
  `);
  assert.match(run.out[0], /l6: \{ l7: \[Object\] \}/);
  assert.doesNotMatch(run.out[0], /bottom/);
  assert.match(run.out[1], /\[ \[Array\] \]/);
  assert.doesNotMatch(run.out[1], /'x'/);
});

test('output: maps, sets, classes, errors, functions, circular and long structures', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const run = await host.exec(`
    class Point { constructor() { this.x = 1; this.y = 2; } }
    const ring = { name: 'ring' }; ring.self = ring;
    console.log(new Map([['k', { v: 1 }]]), new Set([1, 'two']));
    console.log(new Point(), function named() {}, () => {}, class Thing {});
    console.log(ring);
    console.log(new Error('boom').message, [1, , 3], new Uint8Array([1, 2]), new Date(0), /re/g, Promise.resolve(1));
    console.log(Array.from({ length: 150 }, (_, i) => i));
    console.log({ ['needs quoting']: 1, valid_id: 2, get lazy() { throw new Error('never read'); } });
    console.log(Object.create(null));
  `);
  assert.equal(run.error, null);
  assert.equal(run.out[0], "Map(1) { 'k' => { v: 1 } } Set(2) { 1, 'two' }");
  assert.equal(run.out[1], 'Point { x: 1, y: 2 } [Function: named] [Function (anonymous)] [class Thing]');
  assert.equal(run.out[2], "{ name: 'ring', self: [Circular *1] }");
  assert.equal(run.out[3], 'boom [ 1, <1 empty item>, 3 ] Uint8Array(2) [ 1, 2 ] 1970-01-01T00:00:00.000Z /re/g Promise { <pending> }');
  assert.match(run.out[4], /^\[\n {2}0,\n {2}1,/);
  assert.match(run.out[4], /\.\.\. 50 more items\n\]$/);
  assert.equal(run.out[5], "{ 'needs quoting': 1, valid_id: 2, lazy: [Getter] }");
  assert.equal(run.out[6], '[Object: null prototype] {}');
});

test('output: a snapshot object prints its diff only', async () => {
  const tree = '- title: "Example" [url=https://example.test/]\n- button "Go" [ref=e1]';
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { snapshot: () => ({ tree, refs: { e1: { role: 'button', name: 'Go' } }, frames: [], url: 'https://example.test/', title: 'Example' }) },
    handlers: { 'snap.swap': () => null },
  });
  const run = await host.exec('const snap = await snapshot(page); console.log(snap); console.log(Object.keys(snap).join()); console.log(snap.refs);');
  assert.equal(run.out[0], tree);
  assert.equal(run.out[1], 'tree,diff,refs');
  assert.equal(run.out[2], "{ e1: { role: 'button', name: 'Go' } }");
});

test('output: large output is flushed in pieces and nothing is lost', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const run = await host.exec("for (let i = 0; i < 200; i++) console.log('x'.repeat(1000));");
  assert.equal(run.out.length, 200);
  assert.ok(host.opsOf('out').length > 1, 'flushed before the end of the run');
});

test('host events: lines are inserted in order while running, queued events arrive with beginRun', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  host.begin({ events: [{ type: 'line', text: '[system] The REPL context was restarted; variables from earlier calls are gone.' }] });
  vm.runInContext('console.log("one")', host.context);
  host.event({ type: 'line', text: '[warning] inserted' });
  vm.runInContext('console.log("two")', host.context);
  host.end();
  assert.deepEqual(host.out, ['[system] The REPL context was restarted; variables from earlier calls are gone.', 'one', '[warning] inserted', 'two']);
});

test('display: accepts base64, a data URL and bytes; refuses anything else at the call', async () => {
  const host = createRepl({ tabs: [tab('T1')], handlers: { display: a => ({ path: 'C:/session/tmp/repl-display-1.' + a.format, format: a.format }) } });
  const run = await host.exec(`
    await display(${JSON.stringify(PNG)});
    await display('data:image/png;base64,' + ${JSON.stringify(PNG)});
    await display(Uint8Array.from(atob(${JSON.stringify(PNG)}), c => c.charCodeAt(0)));
    await display(new Uint8Array([0xFF, 0xD8, 0xFF, 0xE0, 0, 0]).buffer);
  `);
  assert.equal(run.error, null);
  const sent = host.opsOf('display');
  assert.deepEqual(sent.map(request => request.a.format), ['png', 'png', 'png', 'jpeg']);
  assert.equal(sent[0].a.data, PNG);
  assert.equal(sent[2].a.data, PNG);
  for (const bad of ["'hello world'", '{ base64Image: "x" }', '42', 'undefined', "'" + Buffer.from('plain text, not an image').toString('base64') + "'"]) {
    const failed = await host.exec('display(' + bad + ');');
    assert.equal(failed.error && failed.error.message, 'invalid image input: display() expects raw base64, a data URL, or image bytes (jpeg, png, gif or webp).', bad);
  }
});

test('globals: the R3a set is there and console has only log', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const run = await host.exec(`
    const names = ['page', 'tabs', 'openTab', 'closeTab', 'listBrowserTabs', 'attachBrowserTab', 'attachActiveBrowserTab', 'getTabByTargetId',
      'snapshot', 'annotatedScreenshot', 'display', 'sleep', 'setTimeout', 'setInterval', 'clearTimeout', 'clearInterval'];
    console.log(names.filter(name => !(name in globalThis)).join() || 'all present');
    console.log(Object.keys(console).join(), typeof console.error, typeof console.warn);
    console.log(getTabByTargetId('T1') === page, getTabByTargetId('nope'));
  `);
  assert.deepEqual(run.out, ['all present', 'log undefined undefined', 'true null']);
});

test('globals: outside channels of the hidden document are removed', () => {
  const blocked = [];
  class FakeNavigator { sendBeacon() { blocked.push('beacon'); return true; } get serviceWorker() { return {}; } }
  class FakeDocument { write() { blocked.push('write'); } open() { blocked.push('open'); } get cookie() { return 'secret=1'; } set cookie(value) { blocked.push('cookie'); } }
  const listeners = [];
  const host = createRepl({ globals: {
    XMLHttpRequest: class {}, WebSocket: class {}, EventSource: class {}, Worker: class {}, SharedWorker: class {}, BroadcastChannel: class {},
    RTCPeerConnection: class {}, indexedDB: {}, localStorage: {}, sessionStorage: {}, caches: {}, open: () => 'window', close: () => {}, print: () => {},
    fetch: () => 'network', Navigator: FakeNavigator, navigator: new FakeNavigator(), Document: FakeDocument, document: new FakeDocument(),
    navigation: { addEventListener: (type, fn) => listeners.push([type, fn]) },
  } });
  const probe = vm.runInContext(`({
    gone: ['XMLHttpRequest', 'WebSocket', 'EventSource', 'Worker', 'SharedWorker', 'BroadcastChannel', 'RTCPeerConnection', 'indexedDB',
      'localStorage', 'sessionStorage', 'caches', 'open', 'close', 'print'].filter(name => globalThis[name] !== undefined),
    beacon: navigator.sendBeacon('https://x.test/', 'data'),
    worker: navigator.serviceWorker,
    cookie: (document.cookie = 'a=b', document.cookie),
    write: (() => { try { document.write('<p>'); return 'written'; } catch (error) { return error.message; } })(),
    open: (() => { try { document.open(); return 'opened'; } catch (error) { return error.message; } })(),
    fetch: (() => { try { fetch('https://x.test/'); return 'fetched'; } catch (error) { return error.message; } })(),
    reassign: (() => { try { globalThis.WebSocket = class {}; } catch {} return typeof WebSocket; })(),
  })`, host.context);
  assert.deepEqual([...probe.gone], []);
  assert.equal(probe.beacon, false);
  assert.equal(probe.worker, undefined);
  assert.equal(probe.cookie, '');
  assert.equal(probe.write, 'document.write is not available in the REPL.');
  assert.equal(probe.open, 'document.open is not available in the REPL.');
  assert.equal(probe.fetch, 'fetch needs an active REPL tab.');
  assert.equal(probe.reassign, 'undefined', 'a hidden global cannot be put back by assignment');
  assert.deepEqual(blocked, []);
  // The Navigation API guard: only hash changes may pass.
  assert.equal(listeners.length, 1);
  assert.equal(listeners[0][0], 'navigate');
  const attempt = (hashChange, cancelable) => { let prevented = false; listeners[0][1]({ hashChange, cancelable, preventDefault: () => { prevented = true; } }); return prevented; };
  assert.equal(attempt(false, true), true);
  assert.equal(attempt(true, true), false);
  assert.equal(attempt(false, false), false);
});

test('a rejection nobody awaited is reported in the output of the run', async () => {
  const listeners = {};
  const host = createRepl({ tabs: [tab('T1')], globals: { addEventListener: (type, fn) => { listeners[type] = fn; } } });
  assert.equal(typeof listeners.unhandledrejection, 'function');
  let prevented = 0;
  const fire = reason => listeners.unhandledrejection({ reason, preventDefault: () => { prevented++; } });
  fire(new Error('outside a run'));
  host.begin();
  fire(Object.assign(new Error('Element is obscured by another element'), { name: 'Error' }));
  fire(Object.assign(new Error('run ended'), { name: 'AbortError' }));
  fire('just a string');
  host.end();
  assert.equal(prevented, 4);
  assert.deepEqual(host.out, [
    '[warning] unhandled promise rejection (missing await?): Error: Element is obscured by another element',
    "[warning] unhandled promise rejection (missing await?): 'just a string'",
  ]);
});

test('page events deliver only to the emitting tab, once/off remove listeners, and popup gives the tracked Page', async () => {
  const host = createRepl({ tabs: [tab('T1'), tab('T2')], active: 'T1', globals: {
    sendEvent: event => host.event(event),
  } });
  const run = await host.exec(`
    let n = 0;
    const bump = () => n++;
    page.on('dialog', bump).off('dialog', bump).once('dialog', bump);
    const accepted = page.waitForEvent('dialog', d => d.message() === 'Ready');
    for (const [targetId, message] of [['T2', 'Ready'], ['T1', 'Wait'], ['T1', 'Ready']]) {
      sendEvent({ type: 'dialog', targetId, kind: 'alert', message });
    }
    console.log('dialog', n, (await accepted).type());
    const opened = page.waitForEvent('popup');
    sendEvent({ type: 'popup', opener: 'T1', tab: { targetId: 'T3', url: 'about:blank' } });
    console.log('popup', (await opened) === tabs[2], page === tabs[0]);
    const closing = tabs[1];
    const gone = closing.waitForEvent('close', async p => p === closing);
    sendEvent({ type: 'tab.closed', targetId: 'T2' });
    console.log('closed', (await gone) === closing && !tabs.includes(closing));
  `);
  assert.equal(run.error, null);
  assert.ok(run.out.includes('dialog 1 alert') && run.out.includes('popup true true') && run.out.includes('closed true'));
});

test('page event waits handle timeout, tab closure, and completion of a REPL run', async () => {
  const host = createRepl({ tabs: [tab('T1'), tab('T2')], active: 'T1', globals: { sendEvent: event => host.event(event) } });
  let run = await host.exec("await page.waitForEvent('popup', {timeout: 5});");
  assert.equal(run.error.name, 'TimeoutError');
  run = await host.exec(`
    const pending = tabs[1].waitForEvent('dialog');
    sendEvent({type: 'tab.closed', targetId: 'T2'});
    await pending;
  `);
  assert.equal(run.error.name, 'TabClosedError');
  run = await host.exec("globalThis.abandoned = page.waitForEvent('popup', {timeout: 0}); page.on('dialog', () => console.log('old listener'));");
  assert.equal(run.error, null);
  run = await host.exec("sendEvent({type: 'dialog', kind: 'alert', targetId: 'T1', message: 'next'}); await abandoned;");
  assert.equal(run.error.name, 'AbortError');
  assert.ok(!run.out.includes('old listener'));
});

test('notification permission reflects the site decision and propagates a refusal', async () => {
  for (const permission of ['granted', 'denied', 'default']) {
    const host = createRepl({ tabs: [tab('T1')], handlers: { 'page.requestNotifications': () => permission } });
    const run = await host.exec('console.log(await page.grantNotificationPermission());');
    if (permission === 'granted') assert.deepEqual(run.out, ['granted']);
    else assert.equal(run.error?.name, 'PermissionDeniedError');
  }
});

test('skill reader binds its tab and token, and rejects unsupported options before calling the host', async () => {
  let called = 0;
  const host = createRepl({ tabs: [tab('T1')], handlers: {
    'skill.installPageScript': a => { assert.equal(a.skill, 'visualize'); return 'token'; },
    'skill.readPageScript': a => {
      called++;
      assert.equal(a.t, 'T1'); assert.equal(a.token, 'token'); assert.equal(a.index, 1);
      return { rows: [['7']] };
    },
  } });
  const run = await host.exec("const reader = await installPageScript('visualize','table-data'); console.log((await reader({index:1})).rows[0][0]);");
  assert.equal(run.error, null);
  assert.deepEqual(run.out, ['7']);
  const invalid = await host.exec("const invalidReader = await installPageScript('visualize','table-data'); await invalidReader({index:-1});");
  assert.equal(invalid.error?.name, 'RangeError');
  assert.equal(called, 1);
});

test('error text: name, message, model frames only, causes, and the redeclaration hint', () => {
  const host = createRepl({ tabs: [tab('T1')] });
  const format = host.global('__naruFormatError');
  const thrown = vm.runInContext(`(() => {
    function inner() { throw new RangeError('too far', { cause: new TypeError('root cause') }); }
    try { inner(); } catch (error) { return error; }
  })()`, host.context, { filename: 'repl.js' });
  const text = format(thrown);
  const lines = text.split('\n');
  assert.equal(lines[0], 'Error: RangeError: too far');
  assert.match(lines[1], /^ {4}at inner \(repl\.js:2:\d+\)$/);
  assert.ok(lines.every(line => !/node:|fake-host/.test(line)), text);
  assert.ok(lines.includes('Caused by: TypeError: root cause'));
  assert.equal(format('plain string'), 'Error: plain string');
  assert.equal(format({ code: 7 }), 'Error: { code: 7 }');
  const redeclared = new (host.global('SyntaxError'))("Identifier 'x' has already been declared");
  assert.equal(format(redeclared), "Error: SyntaxError: Identifier 'x' has already been declared\n[hint] This REPL keeps one persistent top-level scope. Use a fresh variable name across calls.");
});

test('approval waits do not count against the waits of the prelude', async () => {
  // The host reports the paused time with the reply ("p"); a locator wait that sat behind a 60 s approval still has its 3 s.
  let calls = 0;
  const host = createRepl({ tabs: [tab('T1')], helper: { waitState: () => ({ ok: ++calls >= 3, n: 1 }) } });
  const original = host.deliver;
  host.deliver = async () => {
    if (!host.queue.length) return false;
    for (const message of host.queue.splice(0)) {
      host.clock.now += 60_000;                               // the user took a minute to approve
      host.context.__naruReply(JSON.stringify({ i: message.i, ok: true, v: { ok: true, v: { ok: ++calls >= 3, n: 1 } }, p: 60_000 }));
    }
    return true;
  };
  const run = await host.exec("await page.locator('#late').waitFor();");
  host.deliver = original;
  assert.equal(run.error, null);
});

test('manifest: every operation the prelude sends and every page-helper function is listed in ops.json', () => {
  const used = new Set();
  for (const match of PRELUDE.matchAll(/\b(?:call|notify|attach|fileStat)\('([a-zA-Z.]+)'/g)) used.add(match[1]);
  for (const match of PRELUDE.matchAll(/#history\('[a-zA-Z.]+', '([a-zA-Z.]+)'/g)) used.add(match[1]);
  assert.deepEqual([...used].sort(), Object.keys(MANIFEST.ops).sort());
  const helperCalls = new Set();
  for (const match of PRELUDE.matchAll(/helper\([a-zA-Z.]+, [^,]+, '([a-zA-Z]+)'/g)) helperCalls.add(match[1]);
  for (const match of PRELUDE.matchAll(/#(?:op|one)\((?:'locator\.[a-zA-Z]+' ?, ?|method, )?'([a-zA-Z]+)'/g)) helperCalls.add(match[1]);
  for (const name of helperCalls) assert.ok(name in MANIFEST.helper, 'helper function not in ops.json: ' + name);
  // The helper's own table, read by loading it with a bare document.
  const context = vm.createContext({ TextEncoder, TextDecoder, performance, document: {} });
  assert.equal(vm.runInContext(HELPER, context, { filename: 'page-helper.js' }), 'installed');
  assert.deepEqual([...context.__naruHelper.names].sort(), Object.keys(MANIFEST.helper).sort());
  for (const name of MANIFEST.helperHostOnly) assert.equal(typeof context.__naruHelper[name], 'function', name);
  for (const name of MANIFEST.preludeFunctions) assert.match(PRELUDE, new RegExp("fixed\\('" + name + "'"));
  for (const kind of Object.values(MANIFEST.helper)) assert.match(kind, /^(none|read|modify)$/);
  // The files are LF only and ASCII only (non-ASCII text is written as escapes).
  for (const name of ['prelude.js', 'page-helper.js', 'ops.json']) {
    const text = fs.readFileSync(path.join(REPL_DIR, name), 'utf8');
    assert.ok(!text.includes('\r'), name + ' has CR');
    assert.ok(!/[^\x00-\x7f]/.test(text), name + ' has non-ASCII characters');
  }
});

test('download waits finish only on an owned tab and return the completed session-relative file', async () => {
  const host = createRepl({ tabs: [tab('A'), tab('B', 'https://example.test/', 'User', { ownership: 'borrowed' })],
    active: 'A', globals: { sendEvent: event => host.event(event) } });
  let run = await host.exec(`
    const ready = page.waitForEvent('download');
    sendEvent({type: 'download', targetId: 'B', name: 'other.txt', path: 'artifacts/other.txt'});
    sendEvent({type: 'download', targetId: 'A', name: 'same.txt', path: 'artifacts/download-example-same.txt'});
    const result = await ready; console.log(result.suggestedFilename(), await result.path());
  `);
  assert.equal(run.error, null);
  assert.ok(run.out.includes('same.txt artifacts/download-example-same.txt'));
  run = await host.exec("await tabs[1].waitForEvent('download')");
  assert.match(run.error.message, /tab opened by this session/);
  run = await host.exec(`
    const ready = page.waitForEvent('download');
    sendEvent({type: 'downloadFailed', targetId: 'A', error: 'Permission denied.'}); await ready;
  `);
  assert.equal(run.error.name, 'DownloadError');
  assert.equal(run.error.message, 'Permission denied.');
});

test('download wait excludes only time spent on an approval in its own tab', async () => {
  const host = createRepl({ tabs: [tab('A')], active: 'A', globals: { sendEvent: e => host.event(e) } });
  const run = await host.exec(`
    const ready = page.waitForEvent('download', {timeout: 100});
    await sleep(40);
    sendEvent({type: 'downloadApproval', targetId: 'A', id: 2, waiting: true});
    await sleep(60000);
    sendEvent({type: 'downloadApproval', targetId: 'A', id: 2, waiting: false});
    await sleep(45);
    sendEvent({type: 'download', targetId: 'A', name: 'slow.txt', path: 'artifacts/slow.txt'});
    console.log((await ready).suggestedFilename());
  `);
  assert.equal(run.error, null);
  assert.ok(run.out.includes('slow.txt'));
});
