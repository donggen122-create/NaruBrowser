'use strict';

// Navigation and waits, snapshots (frame merging, 16 KiB limit, diff rules), tabs and their
// fixed texts, screenshots and host events of cef-host/repl/prelude.js, with the fake host.
const test = require('node:test');
const assert = require('node:assert/strict');
const { createRepl, HostError, tab } = require('./fake-host.cjs');

const internals = host => host.global('__naruPrelude').internals;
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';
const state = (extra = {}) => ({ url: 'https://example.test/', title: 'Example', readyState: 'complete', quietMs: 5000, viewport: { width: 1280, height: 720 }, ...extra });
const TRUNCATED = ' ... [snapshot truncated at 16 KiB; narrow it with { interactive: true }, selector or ref]';

test('goto: adds a scheme, navigates, then waits for "interactive" by asking the page', async () => {
  const answers = [null, state({ readyState: 'loading', url: 'https://shop.test/' }), state({ readyState: 'interactive', url: 'https://shop.test/', title: 'Shop' })];
  const host = createRepl({
    tabs: [tab('T1')],
    handlers: { 'page.navigate': a => ({ url: a.url }) },
    helper: { pageState: () => { const next = answers.shift(); if (!next) throw new HostError('Execution context was destroyed.'); return next; } },
  });
  const start = host.clock.now;
  const run = await host.exec("const response = await page.goto('shop.test'); console.log(response, page.url(), await page.title(), page.viewportSize());");
  assert.equal(run.error && run.error.message, 'Execution context was destroyed.', 'the title() call met the document change');
  assert.deepEqual(host.opsOf('page.navigate')[0].a, { t: 'T1', url: 'https://shop.test', timeout: 30000 });
  assert.equal(host.clock.now - start, 200, 'two more polls, 100 ms apart');
  const again = createRepl({ tabs: [tab('T1')], handlers: { 'page.navigate': a => ({ url: a.url }) }, helper: { pageState: () => state({ url: 'https://shop.test/', title: 'Shop' }) } });
  const ok = await again.exec("const response = await page.goto('https://shop.test/'); console.log(response, page.url(), await page.title(), page.viewportSize());");
  assert.deepEqual(ok.out, ["null https://shop.test/ Shop { width: 1280, height: 720 }"]);
});

test('goto: waitUntil values, the 30 s limit and navigation errors', async () => {
  let host = createRepl({ tabs: [tab('T1')], handlers: { 'page.navigate': a => ({ url: a.url }) }, helper: { pageState: () => state({ readyState: 'loading' }) } });
  let start = host.clock.now;
  let run = await host.exec("await page.goto('https://slow.test/');");
  assert.equal(run.error.name, 'TimeoutError');
  assert.equal(run.error.message, 'page.goto: Timeout 30000ms exceeded waiting for "interactive" at https://slow.test/');
  assert.equal(host.clock.now - start, 30000);
  start = host.clock.now;
  run = await host.exec("await page.goto('https://slow.test/', { waitUntil: 'commit' });");
  assert.equal(run.error, null);
  assert.equal(host.clock.now, start, '"commit" does not wait');
  run = await host.exec("await page.goto('https://slow.test/', { waitUntil: 'load', timeout: 500 });");
  assert.equal(run.error.message, 'page.goto: Timeout 500ms exceeded waiting for "load" at https://slow.test/');
  run = await host.exec("await page.goto('https://slow.test/', { waitUntil: 'whenever' });");
  assert.match(run.error.message, /waitUntil must be one of interactive, stable, commit, networkidle, load, domcontentloaded/);
  run = await host.exec("await page.goto('');");
  assert.match(run.error.message, /url must be a non-empty string/);
  host = createRepl({ tabs: [tab('T1')], handlers: { 'page.navigate': () => ({ errorText: 'net::ERR_NAME_NOT_RESOLVED' }) } });
  run = await host.exec("await page.goto('https://nowhere.invalid/');");
  assert.equal(run.error.message, 'page.goto: net::ERR_NAME_NOT_RESOLVED at https://nowhere.invalid/');
  host = createRepl({ tabs: [tab('T1')], handlers: { 'page.navigate': () => { throw new HostError('Navigation to this address is not allowed.', 'PermissionDeniedError'); } } });
  run = await host.exec("await page.goto('chrome://settings/');");
  assert.equal(run.error.name, 'PermissionDeniedError');
  // "stable" needs a quiet DOM for 500 ms.
  const quiet = [state({ quietMs: 100 }), state({ quietMs: 300 }), state({ quietMs: 520 })];
  host = createRepl({ tabs: [tab('T1')], handlers: { 'page.navigate': a => ({ url: a.url }) }, helper: { pageState: () => quiet.shift() } });
  run = await host.exec("await page.goto('https://a.test/', { waitUntil: 'stable' });");
  assert.equal(run.error, null);
  assert.equal(quiet.length, 0);
});

test('normalizeUrl: schemes are kept, bare hosts get https://', () => {
  const host = createRepl({ tabs: [] });
  const normalize = text => internals(host).normalizeUrl(text, 'openTab');
  assert.equal(normalize('example.com'), 'https://example.com');
  assert.equal(normalize(' example.com/a?b=1 '), 'https://example.com/a?b=1');
  assert.equal(normalize('localhost:3000/x'), 'https://localhost:3000/x');
  assert.equal(normalize('//cdn.test/a'), 'https://cdn.test/a');
  assert.equal(normalize('http://127.0.0.1:8080/'), 'http://127.0.0.1:8080/');
  assert.equal(normalize('about:blank'), 'about:blank');
  assert.equal(normalize('file:///C:/a.html'), 'file:///C:/a.html');
});

test('goBack, goForward and reload wait for the document and report no history as null', async () => {
  const host = createRepl({
    tabs: [tab('T1')],
    handlers: { 'page.history': a => (a.delta < 0 ? { url: 'https://example.test/prev' } : { none: true }), 'page.reload': () => ({ url: 'https://example.test/' }) },
    helper: { pageState: () => state() },
  });
  const run = await host.exec('console.log(await page.goBack(), await page.goForward(), await page.reload());');
  assert.deepEqual(run.out, ['null null null']);
  assert.deepEqual(host.opsOf('page.history').map(request => request.a), [{ t: 'T1', delta: -1 }, { t: 'T1', delta: 1 }]);
  assert.equal(host.helperCalls('pageState').length, 2, 'no wait when there was nowhere to go');
});

test('waitForLoadState: default "interactive", and "networkidle"/"load" become a 5 s "stable" wait with a notice', async () => {
  const host = createRepl({ tabs: [tab('T1')], helper: { pageState: () => state({ quietMs: 5 }) } });
  let start = host.clock.now;
  let run = await host.exec("await page.waitForLoadState(); await page.waitForLoadState('domcontentloaded'); console.log('ready');");
  assert.deepEqual(run.out, ['ready']);
  assert.equal(host.clock.now, start);
  start = host.clock.now;
  run = await host.exec("await page.waitForLoadState('networkidle'); console.log('after');");
  assert.equal(run.error, null);
  assert.equal(host.clock.now - start, 5000, 'never quiet: gives up after 5 s without failing');
  assert.equal(run.out[0], '[system] this is redundant wait: actions and openTab already wait for the page to be interactive and stable. "networkidle" is replaced by "stable" with a 5s limit.');
  assert.equal(run.out[1], 'after');
  run = await host.exec("await page.waitForLoadState('load');");
  assert.match(run.out[0], /^\[system\] this is redundant wait: .*"load" is replaced by "stable"/);
  run = await host.exec("await page.waitForLoadState('stable', 700);");
  assert.equal(run.error.message, 'page.waitForLoadState: Timeout 700ms exceeded waiting for "stable".');
  run = await host.exec("await page.waitForLoadState('idle');");
  assert.match(run.error.message, /state must be one of/);
});

test('waitForURL polls every 100 ms for strings, globs, regular expressions and predicates', async () => {
  let at = 0;
  const urls = ['https://a.test/login', 'https://a.test/login', 'https://a.test/home?x=1'];
  const host = createRepl({ tabs: [tab('T1')], helper: { pageState: () => state({ url: urls[Math.min(at++, urls.length - 1)] }) } });
  const start = host.clock.now;
  let run = await host.exec("await page.waitForURL(/\\/home/); console.log(page.url());");
  assert.deepEqual(run.out, ['https://a.test/home?x=1']);
  assert.equal(host.clock.now - start, 200);
  run = await host.exec("await page.waitForURL('**/home?x=1'); await page.waitForURL('https://a.test/home?x=1'); await page.waitForURL(url => url.searchParams.get('x') === '1'); console.log('all');");
  assert.deepEqual(run.out, ['all']);
  run = await host.exec("await page.waitForURL('https://a.test/never', { timeout: 250 });");
  assert.equal(run.error.message, 'page.waitForURL: Timeout 250ms exceeded waiting for https://a.test/never (now at https://a.test/home?x=1)');
});

test('snapshot: child frames are merged at their placeholder with frame-prefixed refs', async () => {
  const frames = {
    '': { tree: '- title: "Top" [url=https://example.test/]\n- heading "Top" [level=1]\n- iframe "Pay" [ref=e2] [size=300x150]\n  \u0001F0\n- iframe [ref=e3] [size=10x10]\n  \u0001F1\n- button "After" [ref=e4]',
      refs: { e2: { role: 'iframe', name: 'Pay' }, e3: { role: 'iframe', name: '' }, e4: { role: 'button', name: 'After' } }, frames: [{ slot: 0, ref: 'e2' }, { slot: 1, ref: 'e3' }] },
    f1: { tree: '- textbox "Card" [ref=f1e1]\n- iframe [ref=f1e2] [size=5x5]\n  \u0001F0', refs: { f1e1: { role: 'textbox', name: 'Card' }, f1e2: { role: 'iframe', name: '' } }, frames: [{ slot: 0, ref: 'e2' }] },
    f2: { tree: '- button "Deep" [ref=f2e1]', refs: { f2e1: { role: 'button', name: 'Deep' } }, frames: [] },
  };
  const host = createRepl({
    tabs: [tab('T1')],
    helper: { snapshot: (args, a) => ({ ...frames[a.f], url: 'https://example.test/', title: 'Top', options: args[0] }) },
    handlers: {
      'frame.child': a => (a.f === '' && a.ref === 'e2' ? { f: 'f1' } : a.f === 'f1' ? { f: 'f2' } : null),   // e3 has no frame behind it
      'snap.swap': () => null,
    },
  });
  const run = await host.exec("const snap = await snapshot(page, { interactive: true }); console.log(snap.tree); console.log(Object.keys(snap.refs).join());");
  assert.equal(run.error, null);
  assert.equal(run.out[0], [
    '- title: "Top" [url=https://example.test/]',
    '- heading "Top" [level=1]',
    '- iframe "Pay" [ref=e2] [size=300x150]:',
    '  - textbox "Card" [ref=f1e1]',
    '  - iframe [ref=f1e2] [size=5x5]:',
    '    - button "Deep" [ref=f2e1]',
    '- iframe [ref=e3] [size=10x10]',
    '- button "After" [ref=e4]',
  ].join('\n'));
  assert.equal(run.out[1], 'e2,e3,e4,f1e1,f1e2,f2e1');
  const calls = host.helperCalls('snapshot').map(request => [request.a.f, request.a.args[0]]);
  assert.deepEqual(calls[0], ['', { interactive: true, showHidden: false, maxDepth: 50, cap: false, header: true, prefix: '' }]);
  assert.deepEqual(calls[1], ['f1', { interactive: true, showHidden: false, maxDepth: 50, prefix: 'f1', header: false, cap: false }]);
  assert.deepEqual(calls[2][0], 'f2');
});

test('snapshot: ref and selector narrow the root, also inside a frame; errors come from the page', async () => {
  const host = createRepl({
    tabs: [tab('T1')],
    helper: {
      snapshot: (args, a) => {
        if (args[0].selector && args[0].selectorText === '.nothing') throw new HostError('Selector ".nothing" matched no elements on page.');
        if (args[0].ref === 'e99') throw new HostError("Element with ref 'e99' not found. It may have been removed from the page. Take a snapshot without 'ref' to get fresh refs.");
        return { tree: (args[0].header ? '- title: "T" [url=https://example.test/]\n' : '') + '- list [ref=' + args[0].prefix + 'e5]', refs: {}, frames: [], url: 'https://example.test/', title: 'T' };
      },
      snapshotHeader: () => '# note: hidden elements are shown.\n- title: "T" [url=https://example.test/]',
      pageState: () => state(),
    },
    handlers: { 'snap.swap': () => null },
  });
  let run = await host.exec(`
    console.log((await snapshot(page, { ref: 'e5' })).tree);
    console.log((await page.snapshot({ ref: '[ref=f1e5]', showHidden: true })).tree);
    console.log((await snapshot(page, { selector: 'main >> ul:nth(1)', maxDepth: 3 })).tree);
  `);
  assert.equal(run.error, null);
  assert.equal(run.out[0], '- title: "T" [url=https://example.test/]\n- list [ref=e5]');
  assert.equal(run.out[1], '# note: hidden elements are shown.\n- title: "T" [url=https://example.test/]\n- list [ref=f1e5]');
  const calls = host.helperCalls('snapshot').map(request => [request.a.f, request.a.args[0]]);
  assert.deepEqual(calls[0], ['', { interactive: false, showHidden: false, maxDepth: 50, cap: false, header: true, prefix: '', ref: 'e5', shownRef: 'e5' }]);
  assert.deepEqual(calls[1], ['f1', { interactive: false, showHidden: true, maxDepth: 50, cap: false, header: false, prefix: 'f1', ref: 'e5', shownRef: 'f1e5' }]);
  assert.deepEqual(calls[2][1].selector, [{ k: 'css', s: 'main' }, { k: 'css', s: 'ul' }, { k: 'nth', n: 1 }]);
  assert.equal(calls[2][1].maxDepth, 3);
  run = await host.exec("await snapshot(page, { selector: '.nothing' });");
  assert.equal(run.error.message, 'Selector ".nothing" matched no elements on page.');
  run = await host.exec("await snapshot(page, { ref: 'e99' });");
  assert.equal(run.error.message, "Element with ref 'e99' not found. It may have been removed from the page. Take a snapshot without 'ref' to get fresh refs.");
  run = await host.exec("await snapshot(page, { ref: 'button.primary' });");
  assert.match(run.error.message, /^Element with ref 'button\.primary' not found\./);
  run = await host.exec("await snapshot(page, { ref: 'e1', selector: 'a' });");
  assert.match(run.error.message, /either ref or selector/);
  run = await host.exec('await snapshot();');
  assert.match(run.error.message, /the first argument must be a tab/);
  run = await host.exec("await snapshot(page, { maxDepth: -1 });");
  assert.match(run.error.message, /maxDepth must be a non-negative integer/);
});

test('snapshot: the merged tree is cut at 16 KiB with the fixed text, on a character boundary', () => {
  const host = createRepl({ tabs: [] });
  const cap = internals(host).capTree;
  const small = '- title: "x"\n- text: "y"';
  assert.equal(cap(small), small);
  const big = ('- text: "' + '\uD55C'.repeat(40) + '"\n').repeat(200);
  const cut = cap(big);
  assert.ok(cut.endsWith(TRUNCATED));
  const body = cut.slice(0, -TRUNCATED.length);
  assert.ok(Buffer.byteLength(body) <= 16384 && Buffer.byteLength(body) > 16380);
  assert.ok(big.startsWith(body), 'no half character at the cut');
  assert.equal(cap(cut), cut, 'cutting twice changes nothing');
  assert.equal(cap('- a\n'.repeat(10) + TRUNCATED), '- a\n'.repeat(10) + TRUNCATED);
});

test('snapshot diff: same options and address -> changes only; anything else -> the whole tree', async () => {
  let version = 0;
  const trees = [
    '- title: "Cart" [url=https://shop.test/cart]\n- list:\n  - listitem "Milk" [ref=e1]\n  - listitem "Bread" [ref=e2]\n- button "Checkout" [ref=e3]\n' + '- text: "padding"\n'.repeat(30).trimEnd(),
    '- title: "Cart" [url=https://shop.test/cart]\n- list:\n  - listitem "Milk" [ref=e1]\n  - listitem "Eggs" [ref=e4]\n- button "Checkout" [ref=e3] [disabled]\n' + '- text: "padding"\n'.repeat(30).trimEnd(),
  ];
  let url = 'https://shop.test/cart';
  let stored = null;
  const host = createRepl({
    tabs: [tab('T1', url, 'Cart')],
    helper: { snapshot: () => ({ tree: trees[Math.min(version, 1)], refs: {}, frames: [], url, title: 'Cart' }) },
    handlers: { 'snap.swap': a => { const previous = stored; stored = { key: a.key, url: a.url, tree: a.tree }; return previous; } },
  });
  let run = await host.exec('const first = await snapshot(page); console.log(first.diff === first.tree);');
  assert.deepEqual(run.out, ['true'], 'the first snapshot has no earlier one');
  run = await host.exec('const same = await snapshot(page); console.log(same);');
  assert.deepEqual(run.out, ['[no changes since the previous snapshot]']);
  version = 1;
  run = await host.exec('const changed = await snapshot(page); console.log(changed); console.log(changed.tree.length > changed.diff.length);');
  assert.equal(run.out[0], [
    '# snapshot diff: 2 line(s) added (+), 2 removed (-); unmarked lines are unchanged parents. Read .tree for the full snapshot.',
    '  - list:',
    '-   - listitem "Bread" [ref=e2]',
    '+   - listitem "Eggs" [ref=e4]',
    '- - button "Checkout" [ref=e3]',
    '+ - button "Checkout" [ref=e3] [disabled]',
  ].join('\n'));
  assert.equal(run.out[1], 'true');
  run = await host.exec('const narrowed = await snapshot(page, { interactive: true }); console.log(narrowed.diff === narrowed.tree);');
  assert.deepEqual(run.out, ['true'], 'different options: the whole tree');
  run = await host.exec('const back = await snapshot(page, { interactive: true }); console.log(back.diff);');
  assert.deepEqual(run.out, ['[no changes since the previous snapshot]']);
  url = 'https://shop.test/checkout';
  run = await host.exec('const moved = await snapshot(page, { interactive: true }); console.log(moved.diff === moved.tree, page.url());');
  assert.deepEqual(run.out, ['true https://shop.test/checkout'], 'a new address clears the earlier snapshot');
  const keys = host.opsOf('snap.swap').map(request => request.a.key);
  assert.equal(keys[0], '[false,false,"","",50]');
  assert.equal(keys.at(-1), '[true,false,"","",50]');
});

test('snapshot diff: when the changes are longer than the tree, the tree is given', () => {
  const host = createRepl({ tabs: [] });
  const diff = internals(host).diffTrees;
  const before = '- a\n- b\n- c';
  const after = '- x\n- y\n- z';
  const text = diff(before, after);
  assert.ok(text.length > after.length);
  assert.match(text, /^# snapshot diff: 3 line\(s\) added \(\+\), 3 removed \(-\)/);
  assert.equal(diff('- same', '- same'), '[no changes since the previous snapshot]');
  const deep = diff('- main:\n  - list:\n    - listitem "a"\n    - listitem "b"\n- footer', '- main:\n  - list:\n    - listitem "a"\n    - listitem "c"\n- footer');
  assert.deepEqual(deep.split('\n').slice(1), ['  - main:', '    - list:', '-     - listitem "b"', '+     - listitem "c"']);
});

test('snapshot: code that cuts tree with slice, substring or split gets a warning before it runs', async () => {
  const host = createRepl({ tabs: [tab('T1')] });
  let run = await host.exec("const t = { tree: 'abc' }; console.log(t.tree.slice(0, 2)); t.tree.substring(1); t . tree . split('\\n');");
  assert.equal(run.out.length, 4);
  assert.match(run.out[0], /^\[system\]\[warning\] DO NOT USE tree\.slice\(\) /);
  assert.match(run.out[1], /^\[system\]\[warning\] DO NOT USE tree\.substring\(\) /);
  assert.match(run.out[2], /^\[system\]\[warning\] DO NOT USE tree\.split\(\) /);
  assert.equal(run.out[3], 'ab');
  run = await host.exec("const street = 'a,b'; console.log(street.split(',').length);");
  assert.deepEqual(run.out, ['2'], 'only "tree" triggers it');
});

test('openTab: fixed text, https by default, becomes page, waits for "stable" at most 5 s, warns from the fifth tab', async () => {
  let created = 0;
  const host = createRepl({
    tabs: [tab('T1', 'https://one.test/', 'One')],
    handlers: { 'tabs.open': a => ({ tab: tab('N' + (++created), a.url + '/', 'New ' + created) }), 'tabs.close': () => ({}) },
    helper: { pageState: (args, a) => state({ url: 'https://docs.test/', title: 'Docs ' + a.t, quietMs: 600 }) },
  });
  let run = await host.exec("const opened = await openTab('docs.test'); console.log(opened === page, tabs.length, tabs.indexOf(opened));");
  assert.deepEqual(run.out, ['\u2714\uFE0E Opened a new tab and set it active: tabs[1], page \u2192 Docs N1 (https://docs.test/)', 'true 2 1']);
  assert.deepEqual(host.opsOf('tabs.open')[0].a, { url: 'https://docs.test', anchor: 'T1' });
  assert.deepEqual(host.activated, ['N1']);
  run = await host.exec("await openTab('https://a.test/'); await openTab('https://b.test/'); await openTab('https://c.test/');");
  assert.deepEqual(run.out, [
    '\u2714\uFE0E Opened a new tab and set it active: tabs[2], page \u2192 Docs N2 (https://docs.test/)',
    '\u2714\uFE0E Opened a new tab and set it active: tabs[3], page \u2192 Docs N3 (https://docs.test/)',
    '\u2714\uFE0E Opened a new tab and set it active: tabs[4], page \u2192 Docs N4 (https://docs.test/)',
    '[warning] 5 tabs are open. Close tabs you do not need.',
  ]);
  // A page that never settles: openTab still succeeds after 5 s.
  const slow = createRepl({ tabs: [], handlers: { 'tabs.open': a => ({ tab: tab('S1', a.url, '') }) }, helper: { pageState: () => state({ readyState: 'loading', title: '', url: 'https://slow.test/' }) } });
  const start = slow.clock.now;
  run = await slow.exec("await openTab('https://slow.test/');");
  assert.equal(run.error, null);
  assert.equal(slow.clock.now - start, 5000);
  assert.match(run.out[0], /tabs\[0\], page \u2192 \(untitled\) \(https:\/\/slow\.test\/\)$/);
  // The host refused: nothing is tracked.
  const denied = createRepl({ tabs: [], handlers: { 'tabs.open': () => { throw new HostError('Permission denied for https://x.test', 'PermissionDeniedError'); } } });
  run = await denied.exec("await openTab('x.test');");
  assert.equal(run.error.name, 'PermissionDeniedError');
  assert.equal(denied.global('tabs').length, 0);
});

test('closeTab: untracked tabs fail; page moves to the last tab or becomes null, with the fixed lines', async () => {
  const host = createRepl({
    tabs: [tab('T1', 'https://one.test/', 'One'), tab('T2', 'https://two.test/', 'Two', { ownership: 'borrowed', source: 'attachment' }), tab('T3', 'https://three.test/', 'Three')],
    active: 'T3',
    handlers: { 'tabs.close': a => ({ detached: a.t === 'T2' }) },
  });
  let run = await host.exec('const gone = tabs[0]; await closeTab(tabs[0]); console.log(tabs.length, page.url()); await closeTab(gone);');
  assert.equal(run.out[0], '2 https://three.test/', 'closing another tab leaves page alone');
  assert.equal(run.error.message, 'Tab T1 is not tracked in this session.');
  run = await host.exec("await closeTab('nope');");
  assert.equal(run.error.message, 'Tab nope is not tracked in this session.');
  run = await host.exec('await page.close(); console.log(page.url());');
  assert.deepEqual(run.out, ['[system] tab closed. `page` is changed to the last tab: Two (https://two.test/)', 'https://two.test/']);
  assert.equal(host.activated.at(-1), 'T2');
  run = await host.exec('await closeTab(page); console.log(page);');
  assert.deepEqual(run.out, ['[system] last tab closed. `page` is now null. call openTab(url) to open a new one.', 'null']);
  assert.equal(host.activated.at(-1), null);
  assert.deepEqual(host.opsOf('tabs.close').map(request => request.a.t), ['T1', 'T3', 'T2']);
  run = await host.exec('await page.goto("https://x.test/");');
  assert.match(run.error.message, /null/);
});

test('listBrowserTabs, attachBrowserTab, attachActiveBrowserTab and bringToFront', async () => {
  const host = createRepl({
    tabs: [tab('T1', 'https://one.test/', 'One')],
    handlers: {
      'tabs.list': () => [{ targetId: 'U1', url: 'https://mail.test/', title: 'Mail', active: true, windowId: 1 }],
      'tabs.attach': a => ({ tab: tab(a.targetId, 'https://mail.test/', 'Mail', { ownership: 'borrowed', source: 'attachment' }) }),
      'tabs.attachActive': () => { throw new HostError('No active browser tab is available to attach.'); },
    },
  });
  let run = await host.exec(`
    const list = await listBrowserTabs();
    const mail = await attachBrowserTab(list[0].targetId);
    console.log(mail === page, tabs.length);
    await tabs[0].bringToFront();
    console.log(page === tabs[0]);
  `);
  assert.deepEqual(run.out, [
    '\u2714\uFE0E Attached the browser tab and set it active: tabs[1], page \u2192 Mail (https://mail.test/)',
    'true 2',
    'page is now [tabs[0]: One (https://one.test/)]',
    'true',
  ]);
  assert.deepEqual(host.activated, ['U1', 'T1']);
  run = await host.exec('await attachActiveBrowserTab();');
  assert.equal(run.error.message, 'No active browser tab is available to attach.');
  run = await host.exec('await attachBrowserTab();');
  assert.match(run.error.message, /targetId must be a string from listBrowserTabs/);
});

test('host events: popups, dialogs, a tab closed from outside and address changes', async () => {
  const host = createRepl({ tabs: [tab('T1', 'https://one.test/', 'One'), tab('T2', 'https://two.test/', 'Two')], active: 'T1' });
  host.begin();
  host.event({ type: 'popup', opener: 'T1', tab: tab('P1', 'https://pay.test/?utm_source=x&id=7', 'Pay', { source: 'popup' }) });
  host.event({ type: 'dialog', targetId: 'T1', kind: 'confirm', message: 'Delete "it"?' });
  host.event({ type: 'dialog', targetId: 'T2', kind: 'alert', message: 'Saved' });
  host.event({ type: 'dialog', targetId: 'T1', kind: 'prompt', message: 'Name?', defaultValue: 'guest' });
  host.event({ type: 'tab.updated', tab: { targetId: 'T2', url: 'https://two.test/next', title: 'Next' } });
  host.event({ type: 'tab.closed', targetId: 'T2' });
  host.event({ type: 'tab.closed', targetId: 'T1' });
  host.event({ type: 'unknown-kind' });
  host.event({ type: 'tab.closed', targetId: 'P1' });
  const end = host.end();
  assert.deepEqual(host.out, [
    '[system] popup opened: Pay (https://pay.test/?id=7). `page` is unchanged; explicitly access it via `tabs[2]` or switch it with `page = tabs[2];`',
    '[system] `page` showed a confirm dialog: "Delete \\"it\\"?". options: [OK] [Cancel]. auto-accepted (OK).',
    '[system] `tabs[1]` showed an alert dialog: "Saved". options: [OK]. auto-accepted (OK).',
    '[system] `page` showed a prompt dialog: "Name?". options: [OK] [Cancel]. auto-accepted with default value "guest".',
    '[system] tab closed. `page` is changed to the last tab: Pay (https://pay.test/?id=7)',
    '[system] last tab closed. `page` is now null. call openTab(url) to open a new one.',
  ]);
  assert.equal(end.page, null);
  assert.deepEqual(host.activated, ['P1', null]);
});

test('screenshot: returns image bytes; full-page failure falls back to the viewport with the fixed line; /tmp goes to the session', async () => {
  const host = createRepl({
    tabs: [tab('T1')],
    handlers: { 'page.screenshot': a => {
      if (a.fullPage) throw new HostError('Screenshot timed out', 'TimeoutError');
      return { data: PNG, mime: 'image/png', path: a.path ? 'C:/session/' + a.path : undefined };
    } },
  });
  let run = await host.exec(`
    const shot = await page.screenshot();
    console.log(shot instanceof Uint8Array, shot[0], shot[1], shot);
    await page.screenshot({ fullPage: true, type: 'jpeg', quality: 80 });
    await page.screenshot({ path: '/tmp/proof.png' });
    await page.screenshot({ path: 'tmp/kept.png', clip: { x: 1, y: 2, width: 3, height: 4 } });
  `);
  assert.equal(run.error, null);
  assert.deepEqual(run.out, [
    'true 137 80 <image png, 70 bytes>',
    '[system] full-page screenshot failed; returned viewport fallback.',
    '[warning] "/tmp/proof.png" is outside the session folder; the screenshot was saved to the session tmp folder instead: C:/session/tmp/proof.png',
  ]);
  const sent = host.opsOf('page.screenshot').map(request => request.a);
  assert.deepEqual(sent[0], { t: 'T1', type: 'png', fullPage: false });
  assert.deepEqual(sent[1], { t: 'T1', type: 'jpeg', fullPage: true, quality: 80 });
  assert.deepEqual(sent[2], { t: 'T1', type: 'jpeg', fullPage: false, quality: 80 });
  assert.equal(sent[3].path, 'tmp/proof.png');
  assert.deepEqual(sent[4], { t: 'T1', type: 'png', fullPage: false, clip: { x: 1, y: 2, width: 3, height: 4 }, path: 'tmp/kept.png' });
  run = await host.exec("await page.screenshot({ type: 'bmp' });");
  assert.match(run.error.message, /type must be png, jpeg or webp/);
  const denied = createRepl({ tabs: [tab('T1')], handlers: { 'page.screenshot': () => { throw new HostError('Permission denied', 'PermissionDeniedError'); } } });
  run = await denied.exec('await page.screenshot({ fullPage: true });');
  assert.equal(run.error.name, 'PermissionDeniedError');
  assert.equal(denied.opsOf('page.screenshot').length, 1, 'a refusal is not retried as a viewport capture');
});

test('annotatedScreenshot: interactive snapshot, labels in every frame that has refs, PNG, labels removed even on failure', async () => {
  const order = [];
  const host = createRepl({
    tabs: [tab('T1')],
    helper: {
      snapshot: (args, a) => { order.push('snapshot:' + a.f); return a.f === '' ? { tree: '- iframe [ref=e1]\n  \u0001F0', refs: { e1: {} }, frames: [{ slot: 0, ref: 'e1' }], url: 'https://example.test/', title: 'Example' } : { tree: '- button "In" [ref=f1e1]', refs: { f1e1: {} }, frames: [] }; },
      annotate: (args, a) => { order.push('annotate:' + a.f + ':' + args[0].prefix); return 1; },
      unannotate: (args, a) => { order.push('unannotate:' + a.f); return true; },
    },
    handlers: { 'frame.child': () => ({ f: 'f1' }), 'page.screenshot': a => { order.push('shot:' + a.type); return { data: PNG, mime: 'image/png' }; } },
  });
  let run = await host.exec('const result = await annotatedScreenshot(page); console.log(Object.keys(result).join(), result.base64Image.length);');
  assert.deepEqual(run.out, ['base64Image ' + PNG.length]);
  assert.deepEqual(order, ['snapshot:', 'snapshot:f1', 'annotate::', 'annotate:f1:f1', 'shot:png', 'unannotate:', 'unannotate:f1']);
  assert.equal(host.helperCalls('snapshot')[0].a.args[0].interactive, true);
  assert.equal(host.opsOf('snap.swap').length, 0, 'it does not replace the snapshot kept for diffs');
  order.length = 0;
  host.handlers['page.screenshot'] = () => { throw new HostError('capture failed'); };
  run = await host.exec('await annotatedScreenshot(page);');
  assert.equal(run.error.message, 'capture failed');
  assert.deepEqual(order.slice(-2), ['unannotate:', 'unannotate:f1']);
});

test('page reads: content, console logs, url({truncate}) and how a page prints', async () => {
  const long = 'https://example.test/' + 'a'.repeat(200) + '?utm_source=mail&q=1';
  const host = createRepl({
    tabs: [tab('T1', long, 'Long')],
    helper: { content: () => '<!DOCTYPE html><html></html>' },
    handlers: { 'page.console': a => (a.clear ? {} : [{ type: 'error', text: 'boom', ts: 1 }]) },
  });
  const run = await host.exec(`
    console.log(await page.content());
    console.log(await page.console.logs());
    console.log(await page.console.clear());
    console.log(page.url() === ${JSON.stringify(long)}, page.url({ truncate: true }).length);
    console.log(page);
    console.log([page.mouse, page.keyboard]);
  `);
  assert.equal(run.error, null);
  assert.equal(run.out[0], '<!DOCTYPE html><html></html>');
  assert.equal(run.out[1], "[ { type: 'error', text: 'boom', ts: 1 } ]");
  assert.equal(run.out[2], 'undefined');
  assert.equal(run.out[3], 'true 128');
  assert.match(run.out[4], /^Page\(tabs\[0\]\) Long \(https:\/\/example\.test\/a+\u2026\)$/);
  assert.equal(run.out[5], '[ Mouse, Keyboard ]');
  assert.deepEqual(host.opsOf('page.console').map(request => request.a), [{ t: 'T1' }, { t: 'T1', clear: true }]);
});
