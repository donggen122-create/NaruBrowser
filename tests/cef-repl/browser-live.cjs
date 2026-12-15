'use strict';

// Real-browser checks of cef-host/repl/page-helper.js (and, in part B, of prelude.js driving it
// through a small reference host). The helper needs a real DOM, so the debug bundle is started
// with an isolated profile and the helper is injected over the debug port exactly as OPS.md
// tells the host to: Page.createIsolatedWorld + Runtime.evaluate, then Runtime.callFunctionOn.
// Nothing here needs host support. No window is brought to the front and no real keyboard or
// mouse input is used; clicks and text go through CDP Input.* to the test tab only.
//
//   node tests/cef-repl/browser-live.cjs [--keep] [--only <part>]
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const H = require('../helpers/cef-cdp.cjs');
const Fixtures = require('./fixtures.cjs');
const { createRepl, tab: fakeTab } = require('./fake-host.cjs');
const { RefHost } = require('./ref-host.cjs');

const { until, delay } = H;
const REPL_DIR = path.resolve(__dirname, '..', '..', 'cef-host', 'repl');
const HELPER = fs.readFileSync(path.join(REPL_DIR, 'page-helper.js'), 'utf8');
const CALL = 'function(n,a){const h=globalThis.__naruHelper;if(!h)return "__NO_HELPER__";return h.call(n,a)}';
const STALE = ref => 'Ref "' + ref + '" is stale \u2014 the element was removed or the page changed. Take a new snapshot and retry.';

function reservePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.listen(0, '127.0.0.1', () => { const { port } = server.address(); server.close(() => resolve(port)); });
    server.on('error', reject);
  });
}
function startApp(project, profile, port, url) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  delete env.NARU_TEST_AGENT_FIXTURE;
  delete env.NARU_TEST_CHAT_FIXTURE;
  const child = spawn(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=' + url], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

// One frame of a tab: its isolated world with the helper in it.
class Frame {
  constructor(cdp, frameId) { this.cdp = cdp; this.frameId = frameId; this.context = 0; }
  async inject() {
    const world = await this.cdp.send('Page.createIsolatedWorld', { frameId: this.frameId, worldName: 'naru-agent' });
    this.context = world.executionContextId;
    const installed = await this.cdp.send('Runtime.evaluate', { expression: HELPER, contextId: this.context, returnByValue: true });
    assert.equal(installed.exceptionDetails, undefined, JSON.stringify(installed.exceptionDetails));
    assert.equal(installed.result.value, 'installed');
    return this;
  }
  async raw(name, args) {
    const result = await this.cdp.send('Runtime.callFunctionOn', { executionContextId: this.context, functionDeclaration: CALL,
      arguments: [{ value: name }, { value: args }], returnByValue: true, awaitPromise: true });
    if (result.exceptionDetails) throw new Error('helper threw: ' + JSON.stringify(result.exceptionDetails));
    return JSON.parse(result.result.value);
  }
  async call(name, ...args) {
    const envelope = await this.raw(name, args);
    if (!envelope.ok) { const error = new Error(envelope.e.message); error.name = envelope.e.name; throw error; }
    return envelope.v;
  }
  // actionable needs two looks at the element (the "stable" check).
  async ready(chain, options) {
    let state;
    for (let i = 0; i < 20; i++) {
      state = await this.call('actionable', chain, options);
      if (state.state !== 'moving') return state;
      await delay(30);
    }
    return state;
  }
}
const css = (selector, ...more) => [{ k: 'css', s: selector }, ...more];
const ref = (id, shown) => [{ k: 'ref', ref: id, shown: shown || id }];
async function clickAt(cdp, x, y, extra = {}) {
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', buttons: 1, clickCount: 1, ...extra });
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', buttons: 0, clickCount: 1, ...extra });
}
const refOf = (tree, text) => {
  const line = tree.split('\n').find(item => item.includes(text));
  const match = line && /\[ref=((?:f\d+)?e\d+)\]/.exec(line);
  assert.ok(match, 'no ref on a line with ' + text + ' in:\n' + tree);
  return match[1];
};
const has = (tree, line) => assert.ok(tree.split('\n').some(item => item.trim() === line), 'missing line: ' + line + '\n--- tree ---\n' + tree);
const hasNot = (tree, text) => assert.ok(!tree.includes(text), 'unexpected text: ' + text);

async function partA(t) {
  const { cdp, origin, check } = t;
  const tree = await cdp.send('Page.getFrameTree');
  const main = await new Frame(cdp, tree.frameTree.frame.id).inject();
  const childId = tree.frameTree.childFrames[0].frame.id;
  const child = await new Frame(cdp, childId).inject();
  let snap;

  await check('helper: installs once, is invisible to the page and leaves the DOM alone', async () => {
    const again = await cdp.send('Runtime.evaluate', { expression: HELPER, contextId: main.context, returnByValue: true });
    assert.equal(again.result.value, 'present');
    const before = await cdp.evaluate('document.documentElement.outerHTML.length');
    snap = await main.call('snapshot', {});
    assert.equal(await cdp.evaluate('typeof globalThis.__naruHelper'), 'undefined');
    assert.equal(await cdp.evaluate('document.documentElement.outerHTML.length'), before, 'the snapshot wrote to the DOM');
    assert.equal(await cdp.evaluate('document.querySelector("#plain").attributes.length'), 1);
    const inside = await cdp.send('Runtime.evaluate', { expression: 'typeof pageSecret', contextId: main.context, returnByValue: true });
    assert.equal(inside.result.value, 'undefined', 'the isolated world sees page globals');
    assert.deepEqual((await main.raw('nope', [])).e, { name: 'Error', message: 'Unknown page helper function "nope"' });
    assert.equal((await main.raw('evaluate', [css('#plain'), '() => 1'])).ok, false, 'evaluate is not callable through call()');
  });

  await check('snapshot: header, roles, names, flags and indentation', async () => {
    const text = snap.tree;
    assert.equal(text.split('\n')[0], '- title: "R3 Fixture" [url=' + origin + '/main]');
    has(text, '- banner:');
    assert.match(text, /\n {2}- navigation "Primary" \[ref=e\d+\]:\n {4}- link "Home" \[ref=e\d+\]\n {4}- link "Docs" \[ref=e\d+\]\n/);
    has(text, '- main:');
    has(text, '- heading "Fixture page" [level=1]');
    assert.match(text, /\n {2}- text: "Hello bold world\."\n {2}- link "More" \[ref=e\d+\]\n {2}- text: "text\."\n/, 'a paragraph is merged into text around its link');
    has(text, '- text: "' + 'L'.repeat(160) + '\u2026[+100 chars]"');
    has(text, '- text: "Nested inline"');
    assert.match(text, /- button "Plain" \[ref=e\d+\]\n/);
    assert.match(text, /- button "Off" \[ref=e\d+\] \[disabled\]\n/);
    assert.match(text, /- button "Close dialog" \[ref=e\d+\]/);
    has(text, '- text: "\u2605 Rated Item (new)"');
    assert.match(text, /- textbox "Email" \[ref=e\d+\] \[placeholder="you@example\.com"\]\n/);
    assert.match(text, /- textbox "Password" \[ref=e\d+\]: "\u2022{7}"\n/);
    assert.match(text, /- searchbox "Search site" \[ref=e\d+\] \[placeholder="Search"\]\n/);
    assert.match(text, /- textbox "Notes field" \[ref=e\d+\]\n/);
    assert.match(text, /- textbox "Read only" \[ref=e\d+\]: "fixed"\n/);
    assert.match(text, /- spinbutton "Count" \[ref=e\d+\]: "3"\n/);
    assert.match(text, /- combobox "Country" \[ref=e\d+\]:\n {4}- option "Korea" \(selected\) value="kr"\n {4}- option "Japan" value="jp"\n {4}- option "United States" value="us"\n/);
    assert.match(text, /- checkbox "I agree" \[ref=e\d+\]\n/);
    assert.match(text, /- checkbox "Newsletter" \[ref=e\d+\] \[checked\]\n/);
    assert.match(text, /- radio "Pro" \[ref=e\d+\]\n/);
    assert.match(text, /- generic "Editor" \[ref=e\d+\]: "old text"\n/);
    assert.match(text, /- list:\n {4}- listitem: "Alpha"\n {4}- listitem:\n {6}- link "Beta" \[ref=e\d+\]\n {4}- listitem "Gamma item" \[ref=e\d+\]: "Gamma"\n/);
    assert.match(text, /- table "Prices":\n/);
    assert.match(text, /- columnheader "Item" \[ref=e\d+\]\n/);
    assert.match(text, /- row:\n {6}- cell "Milk" \[ref=e\d+\]\n {6}- cell "2" \[ref=e\d+\]\n/);
    assert.match(text, /- rowheader "Bread" \[ref=e\d+\]\n/);
    assert.match(text, /- generic \[ref=e\d+\] \[scrollable\]:\n {4}- text: "s1"\n/);
    assert.match(text, /- generic \[ref=e\d+\]: "Card body"\n/, 'a cursor:pointer block gets a ref');
    assert.match(text, /- listbox "Fruits" \[ref=e\d+\]:\n {4}- option "Apple" \[ref=e\d+\] \[selected\]\n {4}- option "Owned pear" \[ref=e\d+\]\n/, 'aria-owns moves the owned option under its owner');
    assert.equal(text.split('Owned pear').length, 2, 'the owned element is printed once');
    assert.match(text, /- button "Shadow button" \[ref=e\d+\]\n {2}- textbox "Shadow input" \[ref=e\d+\]\n/, 'open shadow roots are walked');
    assert.match(text, /- canvas \[ref=e\d+\] \[size=120x40\]\n/);
    assert.match(text, /- group:\n {4}- button "More info" \[ref=e\d+\]\n/);
    assert.match(text, /- button "Far away" \[ref=e\d+\]$/, 'elements far below the viewport are included');
  });

  await check('snapshot: hidden elements are left out unless asked for', async () => {
    hasNot(snap.tree, 'Hidden button');
    hasNot(snap.tree, 'Aria hidden link');
    hasNot(snap.tree, 'Invisible');
    hasNot(snap.tree, 'Hidden details text');
    assert.match(snap.tree, /- button "Peek" \[ref=e\d+\]/, 'visibility:visible inside visibility:hidden is shown');
    const shown = await main.call('snapshot', { showHidden: true });
    assert.deepEqual(shown.tree.split('\n').slice(0, 2), ['# note: hidden elements are shown.', '- title: "R3 Fixture" [url=' + origin + '/main]']);
    assert.match(shown.tree, /- generic \[hidden\]:\n {4}- button "Hidden button" \[ref=e\d+\] \[hidden\]\n/);
    assert.match(shown.tree, /- link "Aria hidden link" \[ref=e\d+\] \[hidden\]/);
  });

  await check('snapshot: the iframe line is followed by a placeholder for its frame', async () => {
    const lines = snap.tree.split('\n');
    const at = lines.findIndex(line => /- iframe "Child frame" \[ref=e\d+\] \[size=304x124\]$/.test(line));
    assert.ok(at > 0, snap.tree);
    assert.equal(lines[at + 1], '    \u0001F0');
    assert.deepEqual(snap.frames, [{ slot: 0, ref: refOf(snap.tree, 'iframe "Child frame"') }]);
    assert.equal(snap.url, origin + '/main');
    assert.equal(snap.title, 'R3 Fixture');
    assert.equal(snap.refs[refOf(snap.tree, 'button "Plain"')].role, 'button');
  });

  await check('snapshot options: interactive, maxDepth, selector, ref and their errors', async () => {
    const interactive = await main.call('snapshot', { interactive: true });
    assert.equal(interactive.tree.split('\n')[0], '# note: interactive (clickable / focusable) elements only.');
    hasNot(interactive.tree, '- text:');
    hasNot(interactive.tree, '- heading');
    assert.match(interactive.tree, /\n- link "Home" \[ref=e\d+\]\n- link "Docs" \[ref=e\d+\]\n- link "More" \[ref=e\d+\]\n- button "Plain" \[ref=e\d+\]\n/);
    assert.match(interactive.tree, /- combobox "Country" \[ref=e\d+\]:\n {2}- option "Korea" \(selected\) value="kr"/);
    assert.match(interactive.tree, /- textbox "Read only" \[ref=e\d+\]: "fixed"/);
    assert.match(interactive.tree, /- iframe "Child frame" \[ref=e\d+\] \[size=304x124\]\n {2}\u0001F0/);
    assert.match(interactive.tree, /- generic "Editor" \[ref=e\d+\]: "old text"\n/);
    assert.match(interactive.tree, /- generic \[ref=e\d+\]: "Card body"\n/, 'a clickable block without a name shows its text');
    const shallow = await main.call('snapshot', { maxDepth: 0 });
    assert.deepEqual(shallow.tree.split('\n').slice(1), ['- banner', '- main']);
    const list = await main.call('snapshot', { selector: css('#list'), selectorText: '#list' });
    assert.match(list.tree, /^- title: "R3 Fixture" \[url=[^\]]+\]\n- list:\n {2}- listitem: "Alpha"\n/);
    const long = await main.call('snapshot', { selector: css('#long'), selectorText: '#long', header: false });
    assert.equal(long.tree, '- text: "' + 'L'.repeat(260) + '"', 'a narrowed snapshot does not cut text');
    await assert.rejects(main.call('snapshot', { selector: css('.nothing'), selectorText: '.nothing' }), { message: 'Selector ".nothing" matched no elements on page.' });
    const full = await main.call('snapshot', {});
    const listRef = refOf(full.tree, 'listitem "Gamma item"');
    const narrowed = await main.call('snapshot', { ref: listRef, header: false });
    assert.equal(narrowed.tree, '- listitem "Gamma item" [ref=' + listRef + ']: "Gamma"');
    await assert.rejects(main.call('snapshot', { ref: 'e99999' }),
      { message: "Element with ref 'e99999' not found. It may have been removed from the page. Take a snapshot without 'ref' to get fresh refs." });
    assert.equal(await main.call('snapshotHeader', { interactive: true }), '# note: interactive (clickable / focusable) elements only.\n- title: "R3 Fixture" [url=' + origin + '/main]');
  });

  await check('refs: the same element keeps its ref; a renamed one gets a new ref; older refs go stale', async () => {
    const first = await main.call('snapshot', {});
    const second = await main.call('snapshot', {});
    assert.deepEqual(second.refs, first.refs);
    const plain = refOf(first.tree, 'button "Plain"');
    const far = refOf(first.tree, 'button "Far away"');
    await cdp.evaluate('document.getElementById("plain").textContent = "Renamed"');
    const third = await main.call('snapshot', {});
    const renamed = refOf(third.tree, 'button "Renamed"');
    assert.notEqual(renamed, plain);
    assert.equal(refOf(third.tree, 'button "Far away"'), far);
    assert.ok(Number(renamed.slice(1)) > Math.max(...Object.keys(first.refs).map(key => Number(key.slice(1)))), 'refs only count up');
    await assert.rejects(main.call('read', ref(plain), 'textContent'), { name: 'RefStaleError', message: STALE(plain) });
    await cdp.evaluate('document.getElementById("plain").textContent = "Plain"');
    // A narrowed snapshot empties the registry of everything outside it.
    await main.call('snapshot', { selector: css('#list'), selectorText: '#list' });
    await assert.rejects(main.call('count', ref(far)), { name: 'RefStaleError', message: STALE(far) });
    assert.equal((await main.raw('count', [ref('e424242', 'f3e424242')])).e.message, STALE('f3e424242'), 'the error shows the ref as the model wrote it');
  });

  await check('refs: a replaced element is found again by role and name; a removed one is stale', async () => {
    const before = await main.call('snapshot', {});
    const deep = refOf(before.tree, 'button "Deep button"');
    const free = refOf(before.tree, 'radio "Free"');
    await cdp.evaluate('(() => { const old = document.getElementById("deep"); const next = old.cloneNode(true); next.dataset.generation = "2"; old.replaceWith(next); })()');
    assert.deepEqual(await main.call('read', ref(deep), 'getAttribute', 'data-generation'), { n: 1, v: '2' });
    // Two elements with the same role and name: the nth one is the one that comes back.
    await cdp.evaluate('(() => { const form = document.getElementById("form"); for (const id of ["dup1", "dup2"]) { const b = document.createElement("button"); b.id = id; b.type = "button"; b.textContent = "Twin"; form.append(b); } })()');
    const twins = await main.call('snapshot', {});
    const lines = twins.tree.split('\n').filter(line => line.includes('button "Twin"'));
    assert.equal(lines.length, 2);
    const secondTwin = /\[ref=(e\d+)\]/.exec(lines[1])[1];
    await cdp.evaluate('(() => { const old = document.getElementById("dup2"); const next = old.cloneNode(true); next.id = "dup2b"; old.replaceWith(next); })()');
    assert.deepEqual(await main.call('read', ref(secondTwin), 'getAttribute', 'id'), { n: 1, v: 'dup2b' });
    await cdp.evaluate('document.getElementById("dup1").remove(); document.getElementById("dup2b").remove();');
    await assert.rejects(main.call('read', ref(secondTwin), 'textContent'), { name: 'RefStaleError', message: STALE(secondTwin) });
    assert.deepEqual(await main.call('read', ref(free), 'isChecked'), { n: 1, v: false });
  });

  await check('selectors: CSS, :has-text, steps, nth, text, role, label, hasText, refs in scope, shadow DOM', async () => {
    const count = chain => main.call('count', chain);
    assert.equal(await count(css('#list li')), 3);
    assert.equal(await count(css('#list > li:nth-child(2) a')), 1);
    assert.equal(await count(css('li:has-text("Beta")')), 1);
    assert.equal(await count(css('#list li:has-text("alpha"), #list li:has-text("Gamma")')), 2);
    assert.equal(await count(css('li:has-text("Beta") a')), 1);
    assert.equal(await count(css('ul:has-text("Alpha") > li')), 3);
    assert.equal(await count([{ k: 'css', s: '#list' }, { k: 'css', s: 'li' }]), 3);
    assert.equal(await count([{ k: 'css', s: '#list' }, { k: 'css', s: '> li' }, { k: 'nth', n: -1 }]), 1);
    assert.deepEqual(await main.call('read', [{ k: 'css', s: '#list li' }, { k: 'nth', n: 1 }], 'textContent'), { n: 1, v: 'Beta' });
    assert.deepEqual(await main.call('read', [{ k: 'css', s: '#list li' }, { k: 'nth', n: -1 }], 'getAttribute', 'aria-label'), { n: 1, v: 'Gamma item' });
    assert.equal(await count([{ k: 'css', s: '#list li' }, { k: 'nth', n: 7 }]), 0);
    assert.equal(await count([{ k: 'css', s: '#list li' }, { k: 'hasText', text: 'a' }]), 3);
    assert.equal(await count([{ k: 'css', s: '#list li' }, { k: 'hasText', re: { source: '^Gam', flags: '' } }]), 1);
    assert.equal(await count(css('#sbtn')), 1, 'CSS reaches into open shadow roots');
    assert.equal(await count([{ k: 'css', s: 'x-widget' }, { k: 'css', s: 'button' }]), 1);
    await assert.rejects(count(css('li:::bad')), { name: 'SyntaxError' });
    await assert.rejects(count([]), { message: 'Locator selector must be a non-empty string. Take a fresh snapshot and verify the ref exists.' });
    // text
    assert.deepEqual(await main.call('read', [{ k: 'text', text: 'hello bold' }], 'getAttribute', 'id'), { n: 1, v: null });
    assert.equal(await count([{ k: 'text', text: 'Beta' }]), 1, 'the deepest element with the text');
    assert.deepEqual(await main.call('read', [{ k: 'text', text: 'Beta' }], 'getAttribute', 'id'), { n: 1, v: 'beta' });
    assert.equal(await count([{ k: 'text', text: 'beta', exact: true }]), 0);
    assert.equal(await count([{ k: 'text', text: 'Beta', exact: true }]), 1);
    assert.equal(await count([{ k: 'text', re: { source: '^S[0-9]$', flags: 'i' } }]), 5);
    assert.equal(await count([{ k: 'css', s: '#list' }, { k: 'text', text: 'a' }]), 3);
    // role
    assert.equal(await count([{ k: 'role', role: 'link' }]), 4, 'aria-hidden links are not counted');
    assert.equal(await count([{ k: 'role', role: 'link', includeHidden: true }]), 5);
    assert.equal(await count([{ k: 'role', role: 'button', name: 'plain' }]), 1);
    assert.equal(await count([{ k: 'role', role: 'button', name: 'plain', exact: true }]), 0);
    assert.equal(await count([{ k: 'role', role: 'button', re: { source: '^(Plain|Off)$', flags: '' } }]), 2);
    assert.equal(await count([{ k: 'role', role: 'button', disabled: true }]), 1);
    assert.equal(await count([{ k: 'role', role: 'heading', level: 1 }]), 1);
    assert.equal(await count([{ k: 'role', role: 'heading', level: 2 }]), 0);
    assert.equal(await count([{ k: 'role', role: 'checkbox', checked: true }]), 1);
    assert.equal(await count([{ k: 'role', role: 'option', selected: true }]), 1);
    assert.equal(await count([{ k: 'role', role: 'textbox', name: 'Email' }]), 1);
    assert.equal(await count([{ k: 'role', role: 'button', name: 'Hidden button' }]), 0);
    assert.equal(await count([{ k: 'role', role: 'button', name: 'Hidden button', includeHidden: true }]), 1);
    assert.equal(await count([{ k: 'css', s: 'nav' }, { k: 'role', role: 'link' }]), 2);
    // label
    assert.deepEqual(await main.call('read', [{ k: 'label', text: 'email' }], 'getAttribute', 'id'), { n: 1, v: 'email' });
    assert.deepEqual(await main.call('read', [{ k: 'label', text: 'Password' }], 'inputValue'), { n: 1, v: 'hunter2' });
    assert.deepEqual(await main.call('read', [{ k: 'label', text: 'Notes field', exact: true }], 'getAttribute', 'id'), { n: 1, v: 'notes' });
    assert.deepEqual(await main.call('read', [{ k: 'label', text: 'Search site' }], 'getAttribute', 'id'), { n: 1, v: 'search' });
    assert.equal(await count([{ k: 'label', text: 'No such label' }]), 0);
    // refs
    const now = await main.call('snapshot', {});
    const navRef = refOf(now.tree, 'navigation "Primary"');
    const homeRef = refOf(now.tree, 'link "Home"');
    const plainRef = refOf(now.tree, 'button "Plain"');
    assert.equal(await count([{ k: 'ref', ref: navRef }, { k: 'css', s: 'a' }]), 2);
    assert.equal(await count([{ k: 'ref', ref: navRef }, { k: 'ref', ref: homeRef }]), 1);
    assert.equal(await count([{ k: 'ref', ref: navRef }, { k: 'ref', ref: plainRef }]), 0, 'a ref outside the scope does not match');
  });

  await check('reads: text, value, attributes, states, box, waitState, checkedState', async () => {
    const read = (selector, what, argument) => main.call('read', css(selector), what, argument);
    assert.deepEqual(await read('h1', 'textContent'), { n: 1, v: 'Fixture page' });
    assert.deepEqual(await read('h1', 'innerText'), { n: 1, v: 'Fixture page' });
    assert.deepEqual(await read('h1', 'innerHTML'), { n: 1, v: 'Fixture <em>page</em>' });
    assert.deepEqual(await read('#ro', 'inputValue'), { n: 1, v: 'fixed' });
    assert.deepEqual(await read('label[for=email]', 'inputValue'), { n: 1, v: '' });
    assert.deepEqual(await read('#country', 'inputValue'), { n: 1, v: 'kr' });
    await assert.rejects(read('h1', 'inputValue'), { message: 'Node is not an <input>, <textarea> or <select> element' });
    assert.deepEqual(await read('#email', 'getAttribute', 'placeholder'), { n: 1, v: 'you@example.com' });
    assert.deepEqual(await read('#news', 'isChecked'), { n: 1, v: true });
    await assert.rejects(read('#plain', 'isChecked'), { message: 'Not a checkbox or radio button' });
    assert.deepEqual([(await read('#off', 'isDisabled')).v, (await read('#off', 'isEnabled')).v, (await read('#plain', 'isEnabled')).v], [true, false, true]);
    assert.deepEqual([(await read('#ro', 'isEditable')).v, (await read('#email', 'isEditable')).v, (await read('#editor', 'isEditable')).v, (await read('h1', 'isEditable')).v], [false, true, true, false]);
    assert.deepEqual([(await read('#hidden1 button', 'isVisible')).v, (await read('#hidden1 button', 'isHidden')).v, (await read('#peek', 'isVisible')).v, (await read('#agree', 'isVisible')).v], [false, true, true, false]);
    const box = (await read('#cv', 'boundingBox')).v;
    assert.deepEqual([box.width, box.height], [120, 40]);
    assert.equal((await read('#hidden1 button', 'boundingBox')).v, null);
    assert.deepEqual(await read('#list li', 'textContent'), { n: 3 }, 'several matches: no value');
    assert.deepEqual(await read('.nothing', 'textContent'), { n: 0 });
    const wait = (selector, state) => main.call('waitState', css(selector), state);
    assert.deepEqual([(await wait('#plain', 'visible')).ok, (await wait('#plain', 'hidden')).ok, (await wait('#hidden1 button', 'attached')).ok, (await wait('#hidden1 button', 'visible')).ok,
      (await wait('#hidden1 button', 'hidden')).ok, (await wait('.nothing', 'detached')).ok, (await wait('.nothing', 'hidden')).ok, (await wait('.nothing', 'attached')).ok], [true, false, true, false, true, true, true, false]);
    assert.deepEqual(await main.call('checkedState', css('#news')), { n: 1, checked: true, radio: false });
    assert.deepEqual(await main.call('checkedState', css('label[for=free]')), { n: 1, checked: false, radio: true });
    assert.match(await main.call('content'), /^<!DOCTYPE html><html lang="en"><head>/);
    const page = await main.call('pageState');
    assert.deepEqual([page.url, page.title, page.readyState, page.navigating], [origin + '/main', 'R3 Fixture', 'complete', false]);
    assert.ok(page.viewport.width > 100 && page.viewport.height > 100);
  });

  await check('actionable + Input.dispatchMouseEvent: a trusted click lands on the element', async () => {
    await cdp.evaluate('window.log.length = 0');
    assert.equal((await main.call('actionable', css('#plain'))).state, 'moving', 'the first look cannot know the element is still');
    const ready = await main.ready(css('#plain'));
    assert.equal(ready.state, 'ok');
    const box = (await main.call('read', css('#plain'), 'boundingBox')).v;
    assert.ok(ready.x > box.x && ready.x < box.x + box.width && ready.y > box.y && ready.y < box.y + box.height);
    await clickAt(cdp, ready.x, ready.y);
    assert.deepEqual(await cdp.evaluate('window.log.filter(e => e.type === "click").map(e => [e.id, e.trusted])'), [['plain', true]]);
  });

  await check('actionable: scrolls into view, then reports what blocks a click', async () => {
    assert.equal(await cdp.evaluate('scrollY'), 0);
    const far = await main.ready(css('#far'));
    assert.equal(far.state, 'ok');
    assert.ok(await cdp.evaluate('scrollY') > 500, 'the page did not scroll');
    assert.ok(far.y > 0 && far.y < await cdp.evaluate('innerHeight'));
    await cdp.evaluate('window.log.length = 0');
    await clickAt(cdp, far.x, far.y);
    assert.deepEqual(await cdp.evaluate('window.log.filter(e => e.type === "click").map(e => e.id)'), ['far']);
    const deep = await main.ready(css('#deep'));
    assert.equal(deep.state, 'ok', 'scrolled inside its scroll container');
    assert.ok(await cdp.evaluate('document.getElementById("scroller").scrollTop') > 0);
    assert.deepEqual(await main.ready(css('#covered')), { state: 'obscured', message: 'Element is obscured by another element' });
    assert.deepEqual(await main.ready(css('#nopointer')), { state: 'obscured', message: 'Element is not receiving pointer events' });
    assert.deepEqual(await main.ready(css('#plain'), { position: { x: -5000, y: 3 } }), { state: 'obscured', message: 'Element is obscured at click point' });
    assert.deepEqual(await main.ready(css('#off')), { state: 'disabled' });
    assert.equal((await main.ready(css('#off'), { enabled: false })).state, 'ok', 'hover does not need an enabled element');
    assert.deepEqual(await main.ready(css('#hidden1 button')), { state: 'hidden' });
    assert.deepEqual(await main.ready(css('.nothing')), { state: 'missing', n: 0 });
    assert.deepEqual(await main.ready(css('#list li')), { state: 'strict', n: 3 });
    assert.equal((await main.call('actionable', css('#covered'), { force: true })).state, 'ok', 'force skips the checks');
    // The overlay goes away: the same element becomes clickable.
    await cdp.evaluate('document.getElementById("overlay").style.display = "none"');
    assert.equal((await main.ready(css('#covered'))).state, 'ok');
    await cdp.evaluate('document.getElementById("overlay").style.display = ""');
  });

  await check('actionable: a hidden checkbox is clicked through its label, a list item through its only control, shadow DOM hit-tests', async () => {
    const agree = await main.ready(css('#agree'));
    assert.equal(agree.state, 'ok');
    assert.equal(agree.retargeted, 'label');
    await clickAt(cdp, agree.x, agree.y);
    assert.equal(await cdp.evaluate('document.getElementById("agree").checked'), true);
    assert.deepEqual(await main.call('checkedState', css('#agree')), { n: 1, checked: true, radio: false });
    const news = await main.ready(css('#news'));
    assert.equal(news.retargeted, '', 'a visible checkbox is clicked itself');
    await clickAt(cdp, news.x, news.y);
    assert.equal(await cdp.evaluate('document.getElementById("news").checked'), false);
    const item = await main.ready([{ k: 'css', s: '#list li' }, { k: 'nth', n: 1 }]);
    assert.equal(item.retargeted, 'control');
    const link = (await main.call('read', css('#beta'), 'boundingBox')).v;
    assert.ok(item.x >= link.x && item.x <= link.x + link.width);
    assert.equal((await main.ready([{ k: 'css', s: '#list li' }, { k: 'nth', n: 0 }])).retargeted, '');
    const shadow = await main.ready(css('#sbtn'));
    assert.equal(shadow.state, 'ok');
    await cdp.evaluate('window.log.length = 0');
    await clickAt(cdp, shadow.x, shadow.y);
    assert.deepEqual(await cdp.evaluate('window.log.filter(e => e.type === "click").map(e => e.id)'), ['sbtn']);
  });

  await check('fillPrepare + Input.insertText: typed text replaces the old value with trusted input events', async () => {
    await cdp.evaluate('window.log.length = 0');
    assert.deepEqual(await main.call('fillPrepare', css('#email'), 'first@example.com'), { n: 1, state: 'insert' });
    assert.equal(await cdp.evaluate('document.activeElement.id'), 'email');
    await cdp.send('Input.insertText', { text: 'first@example.com' });
    assert.equal(await cdp.evaluate('document.getElementById("email").value'), 'first@example.com');
    assert.deepEqual(await main.call('fillPrepare', css('#email'), 'second@example.com'), { n: 1, state: 'insert' });
    await cdp.send('Input.insertText', { text: 'second@example.com' });
    assert.equal(await cdp.evaluate('document.getElementById("email").value'), 'second@example.com', 'the old value was selected and replaced');
    assert.ok((await cdp.evaluate('window.log.filter(e => e.type === "input" && e.id === "email" && e.trusted).length')) >= 2);
    assert.deepEqual(await main.call('fillPrepare', css('#email'), ''), { n: 1, state: 'done' });
    assert.equal(await cdp.evaluate('document.getElementById("email").value'), '', 'clear');
    assert.deepEqual(await main.call('fillPrepare', css('label[for=email]'), 'via label'), { n: 1, state: 'insert' });
    assert.equal(await cdp.evaluate('document.activeElement.id'), 'email', 'a label hands over to its control');
    assert.deepEqual(await main.call('fillPrepare', css('#num'), '42'), { n: 1, state: 'insert' });
    await cdp.send('Input.insertText', { text: '42' });
    assert.equal(await cdp.evaluate('document.getElementById("num").value'), '42');
    assert.deepEqual(await main.call('fillPrepare', css('#date'), '2026-11-13'), { n: 1, state: 'done' });
    assert.equal(await cdp.evaluate('document.getElementById("date").value'), '2026-11-13');
    assert.ok((await cdp.evaluate('window.log.filter(e => e.type === "change" && e.id === "date").length')) >= 1);
    assert.deepEqual(await main.call('fillPrepare', css('#editor'), 'new text'), { n: 1, state: 'insert' });
    await cdp.send('Input.insertText', { text: 'new text' });
    assert.equal(await cdp.evaluate('document.getElementById("editor").textContent'), 'new text');
    assert.deepEqual(await main.call('fillPrepare', css('#editor'), ''), { n: 1, state: 'done' });
    assert.equal(await cdp.evaluate('document.getElementById("editor").textContent.trim()'), '');
    assert.deepEqual(await main.call('fillPrepare', css('#notes'), 'line one'), { n: 1, state: 'insert' });
    await cdp.send('Input.insertText', { text: 'line one' });
    assert.equal(await cdp.evaluate('document.getElementById("notes").value'), 'line one');
  });

  await check('fillPrepare: what cannot take text says so', async () => {
    assert.deepEqual(await main.call('fillPrepare', css('#ro'), 'x'), { n: 1, state: 'readonly' });
    assert.deepEqual(await main.call('fillPrepare', css('#hidden1 button'), 'x').catch(error => error.message), 'Element is not an <input>, <textarea> or [contenteditable] element');
    await assert.rejects(main.call('fillPrepare', css('#plain'), 'x'), { message: 'Element is not an <input>, <textarea> or [contenteditable] element' });
    await assert.rejects(main.call('fillPrepare', css('#news'), 'x'), { message: 'Input of type "checkbox" cannot be filled' });
    await assert.rejects(main.call('fillPrepare', css('#country'), 'x'), { message: 'Element is not an <input>, <textarea> or [contenteditable] element' });
    assert.deepEqual(await main.call('fillPrepare', css('.nothing'), 'x'), { n: 0 });
    assert.deepEqual(await main.call('fillPrepare', css('#list li'), 'x'), { n: 3 });
    await cdp.evaluate('document.getElementById("email").disabled = true');
    assert.deepEqual(await main.call('fillPrepare', css('#email'), 'x'), { n: 1, state: 'disabled' });
    await cdp.evaluate('document.getElementById("email").disabled = false');
  });

  await check('selectOption, focus, blur, dispatchEvent, scrollIntoView, rect', async () => {
    await cdp.evaluate('window.log.length = 0');
    assert.deepEqual(await main.call('selectOption', css('#country'), 'jp'), { n: 1, state: 'done', values: ['jp'] });
    assert.equal(await cdp.evaluate('document.getElementById("country").value'), 'jp');
    assert.deepEqual(await main.call('selectOption', css('#country'), 'United States'), { n: 1, state: 'done', values: ['us'] });
    assert.deepEqual(await main.call('selectOption', css('#country'), { index: 0 }), { n: 1, state: 'done', values: ['kr'] });
    assert.deepEqual(await main.call('selectOption', css('#country'), [{ label: 'Japan' }]), { n: 1, state: 'done', values: ['jp'] });
    assert.deepEqual(await cdp.evaluate('window.log.filter(e => e.id === "country").map(e => e.type).slice(0, 2)'), ['input', 'change']);
    await assert.rejects(main.call('selectOption', css('#country'), 'mars'), { message: 'No option matches "mars" in this <select>' });
    await assert.rejects(main.call('selectOption', css('#plain'), 'x'), { message: 'Element is not a <select> element' });
    const combo = (await main.call('snapshot', { selector: css('#country'), selectorText: '#country', header: false })).tree;
    assert.match(combo, /- option "Japan" \(selected\) value="jp"/);
    assert.deepEqual(await main.call('focus', css('#search')), { n: 1 });
    assert.equal(await cdp.evaluate('document.activeElement.id'), 'search');
    const focused = (await main.call('snapshot', { selector: css('#search'), selectorText: '#search', header: false })).tree;
    assert.match(focused, /^- searchbox "Search site" \[ref=e\d+\] \[focused\] \[placeholder="Search"\]$/);
    assert.deepEqual(await main.call('blur', css('#search')), { n: 1 });
    assert.notEqual(await cdp.evaluate('document.activeElement.id'), 'search');
    await cdp.evaluate('window.log.length = 0');
    assert.deepEqual(await main.call('dispatchEvent', css('#plain'), 'click', { detail: 3 }), { n: 1 });
    assert.deepEqual(await cdp.evaluate('window.log.map(e => [e.type, e.id, e.trusted])'), [['click', 'plain', false]]);
    await cdp.evaluate('scrollTo(0, 0)');
    assert.deepEqual(await main.call('scrollIntoView', css('#far')), { n: 1 });
    assert.ok(await cdp.evaluate('scrollY') > 500);
    const clip = await main.call('rect', css('#cv'), 8);
    assert.deepEqual([clip.n, clip.visible, clip.width, clip.height], [1, true, 136, 56]);
    assert.deepEqual(await main.call('focus', css('.nothing')), { n: 0 });
  });

  await check('keys: the sequences the prelude builds drive real key events', async () => {
    const keys = createRepl({ tabs: [fakeTab('T1')] }).global('__naruPrelude').internals.keySequence;
    const send = async combo => {
      for (const event of keys(combo)) {
        await cdp.send('Input.dispatchKeyEvent', { type: event.type, key: event.key, code: event.code, windowsVirtualKeyCode: event.vk, nativeVirtualKeyCode: event.vk,
          modifiers: event.modifiers, text: event.text, unmodifiedText: event.text, location: event.location });
      }
    };
    await main.call('fillPrepare', css('#search'), '');
    await main.call('focus', css('#search'));
    await cdp.evaluate('window.log.length = 0');
    for (const key of ['n', 'a', 'Shift+r', 'u', '1', '!', ' ']) await send(key);
    assert.equal(await cdp.evaluate('document.getElementById("search").value'), 'naRu1! ');
    await send('Backspace');
    assert.equal(await cdp.evaluate('document.getElementById("search").value'), 'naRu1!');
    await send('Control+a');
    await send('Delete');
    assert.equal(await cdp.evaluate('document.getElementById("search").value'), '', 'Control+a selected everything');
    const log = await cdp.evaluate('window.log.filter(e => e.type === "keydown").map(e => [e.key, e.trusted, e.ctrl, e.shift])');
    assert.deepEqual(log.slice(0, 4), [['n', true, false, false], ['a', true, false, false], ['Shift', true, false, true], ['R', true, false, true]]);
    assert.ok(log.some(entry => entry[0] === 'a' && entry[2] === true), 'the page saw Control+a');
    await send('Tab');
    assert.notEqual(await cdp.evaluate('document.activeElement.id'), 'search', 'Tab moved the focus');
  });

  await check('iframe: its own world, prefixed refs, frame coordinates translate to a click in the page', async () => {
    const inner = await child.call('snapshot', { prefix: 'f1', header: false });
    assert.match(inner.tree, /^- button "Frame button" \[ref=f1e\d+\]\n- textbox "Frame input" \[ref=f1e\d+\]$/);
    const buttonRef = refOf(inner.tree, 'Frame button');
    assert.deepEqual(Object.keys(inner.refs).sort(), [buttonRef, refOf(inner.tree, 'Frame input')].sort());
    const local = buttonRef.replace(/^f1/, '');
    // How the host finds the frame behind an <iframe> ref: an element handle from the helper, then DOM.describeNode.
    const top = await main.call('snapshot', {});
    const frameRef = refOf(top.tree, 'iframe "Child frame"');
    const handle = await cdp.send('Runtime.callFunctionOn', { executionContextId: main.context, returnByValue: false,
      functionDeclaration: 'function(chain){return globalThis.__naruHelper.elementFor(chain)}', arguments: [{ value: ref(frameRef) }] });
    assert.ok(handle.result.objectId, 'no element handle');
    const described = await cdp.send('DOM.describeNode', { objectId: handle.result.objectId });
    assert.equal(described.node.frameId, childId, 'DOM.describeNode gives the frame of an <iframe> element');
    // Frame offset: the content box of the <iframe> in the page (here from the parent helper; the host uses DOM.getContentQuads).
    const quads = await cdp.send('DOM.getContentQuads', { objectId: handle.result.objectId });
    const offset = { x: quads.quads[0][0], y: quads.quads[0][1] };
    await main.call('scrollIntoView', css('#child'));
    const quadsAfter = await cdp.send('DOM.getContentQuads', { objectId: handle.result.objectId });
    const origin2 = { x: quadsAfter.quads[0][0], y: quadsAfter.quads[0][1] };
    assert.ok(Number.isFinite(offset.x) && origin2.y >= 0);
    const ready = await child.ready(ref(local, buttonRef));
    assert.equal(ready.state, 'ok');
    await clickAt(cdp, origin2.x + ready.x, origin2.y + ready.y);
    const clicks = await cdp.send('Runtime.evaluate', { expression: 'document.querySelector("#fbtn") && 1', contextId: child.context, returnByValue: true });
    assert.equal(clicks.result.value, 1);
    assert.equal(await cdp.evaluate('document.getElementById("child").contentWindow.fclicks'), 1, 'the click did not reach the frame');
    assert.deepEqual(await child.call('fillPrepare', css('#finput'), 'in frame'), { n: 1, state: 'insert' });
    await cdp.send('Input.insertText', { text: 'in frame' });
    assert.equal(await cdp.evaluate('document.getElementById("child").contentDocument.getElementById("finput").value'), 'in frame');
    await assert.rejects(child.call('count', ref('e99', 'f1e99')), { message: STALE('f1e99') });
  });

  await check('evaluate: a function spliced into Runtime.callFunctionOn runs with the element, in the isolated world', async () => {
    const run = async (name, chain, source, argument) => {
      const result = await cdp.send('Runtime.callFunctionOn', { executionContextId: main.context, returnByValue: true, awaitPromise: true,
        functionDeclaration: 'function(chain, arg){return globalThis.__naruHelper.' + name + '(chain, (' + source + '), arg)}', arguments: [{ value: chain }, { value: argument }] });
      assert.equal(result.exceptionDetails, undefined, JSON.stringify(result.exceptionDetails));
      return JSON.parse(result.result.value);
    };
    assert.deepEqual(await run('evaluate', css('#plain'), '(el, suffix) => el.id + suffix', '!'), { ok: true, v: { n: 1, v: 'plain!' } });
    assert.deepEqual(await run('evaluate', css('#plain'), 'async el => ({ tag: el.tagName, secret: typeof pageSecret })'), { ok: true, v: { n: 1, v: { tag: 'BUTTON', secret: 'undefined' } } });
    assert.deepEqual(await run('evaluate', css('#plain'), 'el => undefined'), { ok: true, v: { n: 1 } });
    assert.deepEqual(await run('evaluate', css('#list li'), 'el => 1'), { ok: true, v: { n: 3 } });
    assert.deepEqual(await run('evaluateAll', css('#list li'), '(els, sep) => els.map(el => el.textContent).join(sep)', '|'), { ok: true, v: { n: 3, v: 'Alpha|Beta|Gamma' } });
    assert.deepEqual(await run('evaluate', css('#plain'), '() => { throw new TypeError("from the page") }'), { ok: false, e: { name: 'TypeError', message: 'from the page' } });
    // page.evaluate in the page's own world: "(source)(argument)" as an expression.
    const mainWorld = await cdp.send('Runtime.evaluate', { expression: '(' + '(a) => pageSecret + a.x' + ')(' + JSON.stringify({ x: 1 }) + ')', returnByValue: true, awaitPromise: true });
    assert.equal(mainWorld.result.value, 'main-world1');
  });

  await check('annotate: labels are drawn over the page and removed without counting as page changes', async () => {
    await cdp.evaluate('scrollTo(0, 0)');
    await delay(700);
    await main.call('snapshot', { interactive: true });
    const quietBefore = (await main.call('pageState')).quietMs;
    const children = await cdp.evaluate('document.documentElement.children.length');
    const drawn = await main.call('annotate', { prefix: '' });
    assert.ok(drawn >= 5, 'labels drawn: ' + drawn);
    assert.equal(await cdp.evaluate('document.documentElement.children.length'), children + 1);
    assert.equal(await cdp.evaluate('document.documentElement.lastElementChild.shadowRoot'), null, 'the label layer is a closed shadow root');
    assert.equal((await main.ready(css('#plain'))).state, 'ok', 'labels do not block clicks');
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    assert.ok(shot.data.length > 1000);
    assert.equal(await main.call('unannotate'), true);
    assert.equal(await cdp.evaluate('document.documentElement.children.length'), children);
    await delay(50);
    assert.ok((await main.call('pageState')).quietMs >= quietBefore, 'the label layer reset the quiet clock');
    assert.equal(await main.call('unannotate'), false);
  });

  await check('pageState: the quiet clock restarts on DOM changes and a leaving navigation is seen', async () => {
    await delay(300);
    const calm = await main.call('pageState');
    assert.ok(calm.quietMs >= 250, 'quiet for ' + calm.quietMs);
    await cdp.evaluate('document.getElementById("card").append(document.createElement("i"))');
    await delay(30);
    const stirred = await main.call('pageState');
    assert.ok(stirred.quietMs < 250, 'quiet for ' + stirred.quietMs + ' right after a change');
    await cdp.evaluate('document.getElementById("card").style.color = "red"');
    await delay(300);
    assert.ok((await main.call('pageState')).quietMs >= 250, 'style changes alone do not restart the clock');
    // A navigation the page itself cancels still shows as "navigating" for a moment (nothing leaves the test page).
    await cdp.evaluate('navigation.addEventListener("navigate", event => { if (new URL(event.destination.url).pathname === "/blank") event.preventDefault(); }); 0');
    await cdp.evaluate('location.hash = "#same-document"; 0');
    assert.equal((await main.call('pageState')).navigating, false, 'a hash change is not a navigation away');
    await cdp.evaluate('try { location.href = "/blank"; } catch {} 0');
    assert.equal((await main.call('pageState')).navigating, true);
    assert.equal(await cdp.evaluate('location.pathname'), '/main');
  });
}

async function partLimits(t) {
  const { cdp, origin, check } = t;
  await check('limits: a large page is cut at 16 KiB with the fixed text; cap:false returns it whole', async () => {
    await cdp.send('Page.navigate', { url: origin + '/big' });
    await until('big page', () => cdp.evaluate('document.readyState === "complete" && document.title === "Big"'), 20_000);
    const tree = await cdp.send('Page.getFrameTree');
    const frame = await new Frame(cdp, tree.frameTree.frame.id).inject();
    const started = Date.now();
    const capped = await frame.call('snapshot', {});
    t.notes.bigSnapshotMs = Date.now() - started;
    const tail = ' ... [snapshot truncated at 16 KiB; narrow it with { interactive: true }, selector or ref]';
    assert.ok(capped.tree.endsWith(tail));
    assert.equal(capped.truncated, true);
    assert.equal(Buffer.byteLength(capped.tree.slice(0, -tail.length)), 16384);
    assert.equal(Object.keys(capped.refs).length, 1500, 'refs are registered for the whole page, not only the printed part');
    const whole = await frame.call('snapshot', { cap: false });
    assert.equal(whole.truncated, false);
    assert.ok(whole.tree.split('\n').length > 3000 && !whole.tree.endsWith(tail));
    const interactive = await frame.call('snapshot', { interactive: true, cap: false });
    assert.equal(interactive.tree.split('\n').length, 1502);
    assert.equal(await frame.call('count', [{ k: 'role', role: 'link', name: 'Item number 1499' }]), 1);
    assert.equal(await frame.call('count', [{ k: 'text', text: 'Item number 77', exact: true }]), 1);
    t.notes.bigElements = await cdp.evaluate('document.querySelectorAll("*").length');
  });

  await check('strict CSP page: the helper installs and a spliced function still runs', async () => {
    await cdp.send('Page.navigate', { url: origin + '/csp' });
    await until('csp page', () => cdp.evaluate('document.readyState === "complete" && document.title === "Strict"'), 20_000);
    const tree = await cdp.send('Page.getFrameTree');
    const frame = await new Frame(cdp, tree.frameTree.frame.id).inject();
    assert.match((await frame.call('snapshot', {})).tree, /- button "Strict button" \[ref=e1\]\n- text: "Strict text"$/, 'refs start again in a new document');
    const spliced = await cdp.send('Runtime.callFunctionOn', { executionContextId: frame.context, returnByValue: true, awaitPromise: true,
      functionDeclaration: 'function(chain, arg){return globalThis.__naruHelper.evaluate(chain, (el => el.textContent), arg)}', arguments: [{ value: css('#btn') }, {}] });
    assert.deepEqual(JSON.parse(spliced.result.value), { ok: true, v: { n: 1, v: 'Strict button' } });
    const asText = await cdp.send('Runtime.callFunctionOn', { executionContextId: frame.context, returnByValue: true, awaitPromise: true,
      functionDeclaration: 'function(chain, src){return globalThis.__naruHelper.evaluate(chain, src)}', arguments: [{ value: css('#btn') }, { value: 'el => el.textContent' }] });
    t.notes.cspBlocksStringSource = JSON.parse(asText.result.value).ok === false;
  });
}

async function partB(t) {
  const { port, origin, check } = t;
  // The prelude runs in a second tab standing in for the hidden REPL context; RefHost answers its
  // operations over CDP against a third tab (the "agent tab"), the way OPS.md describes the host.
  const before = new Set((await H.listTargets(port)).map(item => item.id));
  await H.openTab(port, origin + '/blank');
  const replTab = (await H.attach(port, item => item.url === origin + '/blank' && !before.has(item.id), 'REPL stand-in tab')).cdp;
  const seen = new Set((await H.listTargets(port)).map(item => item.id));
  await H.openTab(port, origin + '/main?agent');
  const agent = await H.attach(port, item => item.url === origin + '/main?agent' && !seen.has(item.id), 'agent tab');
  const host = new RefHost({ repl: replTab, port });
  t.cleanup.push(() => { host.close(); replTab.close(); agent.cdp.close(); });
  await host.start();
  await host.track(agent.target.id, agent.cdp, { url: origin + '/main?agent', title: 'R3 Fixture' });
  await until('agent page', () => agent.cdp.evaluate('document.readyState === "complete" && !!window.log'), 20_000);

  await check('e2e: replMode keeps the globals; page is assignable and cannot be redeclared', async () => {
    let run = await host.run('console.log(typeof page, tabs.length, page === tabs[0], typeof fetch, typeof XMLHttpRequest, typeof localStorage);\nconst kept = 41;');
    assert.equal(run.error, '');
    assert.equal(run.text, 'object 1 true function undefined undefined');
    run = await host.run('console.log(kept + 1); page = tabs[0]; page = null; console.log(page); page = tabs[0];');
    assert.equal(run.text, '42\nnull');
    run = await host.run('let page = 1;');
    assert.match(run.error, /^Error: SyntaxError: Identifier 'page' has already been declared\n\[hint\] This REPL keeps one persistent top-level scope\. Use a fresh variable name across calls\.$/);
    run = await host.run('const kept = 1; console.log(kept);');
    t.notes.sameKindRedeclare = run.error ? 'error' : 'allowed';
    run = await host.run('console.log("before");\nawait page.locator("").click();');
    assert.equal(run.text, 'before');
    assert.match(run.error, /^Error: Error: Locator selector must be a non-empty string\. Take a fresh snapshot and verify the ref exists\.\n {4}at .*repl\.js:2:\d+/);
    run = await host.run('return 5;');
    assert.match(run.error, /Illegal return statement/);
  });

  await check('e2e: the context survives navigation attempts; hidden channels stay hidden; a forgotten await is reported', async () => {
    let run = await host.run(`
      const marker = 'still here';
      try { location.href = ${JSON.stringify(origin + '/frame')}; } catch {}
      try { location.replace('about:blank'); } catch {}
      try { history.pushState({}, '', '/elsewhere'); } catch {}
      await sleep(400);
      let written = 'blocked';
      try { document.write('<p>gone</p>'); written = 'written'; } catch (error) { written = error.message; }
      console.log(written, typeof open, typeof close, typeof WebSocket, typeof indexedDB, typeof navigator.serviceWorker, navigator.sendBeacon('/x', 'y'), document.cookie === '');
    `);
    assert.equal(run.error, '', run.error);
    assert.equal(run.text, 'document.write is not available in the REPL. undefined undefined undefined undefined undefined false true');
    run = await host.run('console.log(marker, location.pathname, typeof page.goto);');
    assert.equal(run.text, 'still here /blank function', 'the variables and the document are still there');
    run = await host.run("page.locator('#gone-for-good').click({ timeout: 100 }); await sleep(600); console.log('end');");
    assert.equal(run.error, '');
    assert.deepEqual(run.out, ['[warning] unhandled promise rejection (missing await?): TimeoutError: locator.click: timed out after 100ms waiting for Locator@#gone-for-good to be attached', 'end']);
    run = await host.run('let n = 0; const id = setInterval(() => { n++; }, 20); await sleep(100); globalThis.__seen = () => n;');
    const afterRun = await host.run('const first = __seen(); await sleep(150); console.log(first > 2, __seen() === first);');
    assert.equal(afterRun.text, 'true true', 'an interval of an earlier run is gone');
    assert.ok(run.end.timers >= 1);
  });

  await check('e2e: snapshot with the child frame merged, then click and fill by ref, then the diff', async () => {
    let run = await host.run('const s1 = await snapshot(page);\nconsole.log(s1.tree);');
    assert.equal(run.error, '');
    const tree = run.text;
    assert.match(tree, /- iframe "Child frame" \[ref=e\d+\] \[size=304x124\]:\n {4}- button "Frame button" \[ref=f1e\d+\]\n {4}- textbox "Frame input" \[ref=f1e\d+\]\n/);
    const plain = refOf(tree, 'button "Plain"'), email = refOf(tree, 'textbox "Email"'), frameButton = refOf(tree, 'Frame button'), frameInput = refOf(tree, 'Frame input');
    const agree = refOf(tree, 'checkbox "I agree"'), country = refOf(tree, 'combobox "Country"');
    run = await host.run(`
      await page.locator('${plain}').click();
      await page.locator('${email}').fill('agent@example.com');
      await page.locator('${frameButton}').click();
      await page.locator('${frameInput}').fill('typed in the frame');
      await page.locator('${agree}').check();
      await page.locator('${country}').selectOption('jp');
      await page.locator('${email}').press('Control+a');
      await page.keyboard.press('Delete');
      await page.locator('${email}').pressSequentially('ab');
      console.log(await page.locator('${email}').inputValue(), await page.locator('${agree}').isChecked(), await page.locator('${frameInput}').inputValue());
      console.log(await page.evaluate(() => window.log.filter(e => e.type === 'click').map(e => e.id + ':' + e.trusted).join(',')));
      console.log(await page.locator('${frameButton}').evaluate(el => el.ownerDocument.defaultView.fclicks === undefined ? 'isolated' : 'main'));
      console.log(JSON.stringify(await page.locator('${frameButton}').boundingBox()));
      const s2 = await snapshot(page);
      console.log(s2);
    `);
    assert.equal(run.error, '', run.error);
    const lines = run.text.split('\n');
    assert.equal(lines[0], 'ab true typed in the frame');
    assert.equal(lines[1], 'plain:true,span:true,agree:true', 'the click on the label span is followed by the checkbox activation');
    assert.equal(lines[2], 'isolated');
    const frameBox = JSON.parse(lines[3]);
    assert.ok(frameBox.width > 20 && frameBox.y > 300, 'the box of an element in a frame is in page coordinates: ' + lines[3]);
    const diff = lines.slice(4).join('\n');
    assert.match(diff, /^# snapshot diff: /);
    assert.match(diff, /\+ +- textbox "Email" \[ref=e\d+\] \[focused\] \[placeholder="you@example\.com"\]: "ab"/);
    assert.match(diff, /\+ +- checkbox "I agree" \[ref=e\d+\] \[checked\]/);
    assert.match(diff, /\+ +- option "Japan" \(selected\) value="jp"/);
    assert.match(diff, /\+ +- textbox "Frame input" \[ref=f1e\d+\]: "typed in the frame"/);
    assert.ok(diff.length < tree.length);
    assert.equal(await agent.cdp.evaluate('document.getElementById("child").contentWindow.fclicks'), 1);
  });

  await check('e2e: errors and waits against the real page', async () => {
    let run = await host.run("await page.locator('#covered').click();");
    assert.match(run.error, /^Error: Error: Element is obscured by another element\n {4}at .*repl\.js:1:/);
    run = await host.run("await page.locator('#off').click({ timeout: 400 });");
    assert.match(run.error, /^Error: TimeoutError: Element did not become clickable in time/);
    run = await host.run("await page.locator('e999999').click();");
    assert.match(run.error, /^Error: RefStaleError: Ref "e999999" is stale \u2014 the element was removed or the page changed\. Take a new snapshot and retry\./);
    run = await host.run("await page.locator('#list li').click();");
    assert.match(run.error, /strict mode violation: Locator@#list li resolved to 3 elements/);
    run = await host.run("setTimeout(() => document, 0); await page.locator('.never').waitFor({ timeout: 300 });");
    assert.match(run.error, /^Error: TimeoutError: locator\.waitFor: timed out after 300ms waiting for Locator@\.never to be visible/);
    run = await host.run(`
      await page.evaluate(() => { setTimeout(() => { const b = document.createElement('button'); b.id = 'late'; b.textContent = 'Late'; document.body.prepend(b); }, 300); });
      await page.locator('#late').waitFor();
      console.log(await page.getByRole('button', { name: 'Late' }).count(), await page.getByText('Hello bold').count(), await page.getByLabel('Email').count());
      console.log(await page.title(), page.url() === ${JSON.stringify(origin + '/main?agent')}, page.viewportSize().width > 0);
    `);
    assert.equal(run.error, '', run.error);
    assert.equal(run.text, '1 1 1\nR3 Fixture true true');
  });

  await check('e2e: goto waits for the new document; screenshots come back as images', async () => {
    const run = await host.run(`
      await page.goto(${JSON.stringify(origin + '/frame')});
      console.log(page.url().endsWith('/frame'), await page.title());
      console.log(await snapshot(page));
      const shot = await page.screenshot();
      console.log(shot);
      const marked = await annotatedScreenshot(page);
      console.log(typeof marked.base64Image, marked.base64Image.slice(0, 8));
      await page.goBack();
      console.log(await page.title());
    `);
    assert.equal(run.error, '', run.error);
    const lines = run.text.split('\n');
    assert.equal(lines[0], 'true Frame doc');
    assert.equal(lines[1], '- title: "Frame doc" [url=' + origin + '/frame]');
    assert.match(lines[2], /^- button "Frame button" \[ref=e\d+\]$/);
    assert.match(lines[4], /^<image png, \d+ bytes>$/);
    assert.equal(lines[5], 'string iVBORw0K');
    assert.equal(lines[6], 'R3 Fixture');
    assert.equal(await agent.cdp.evaluate('!!document.documentElement.lastElementChild.id || document.documentElement.children.length'), 2, 'the label layer was removed');
  });
  t.notes.hostOps = host.counts;
}

async function run(project, keep, only) {
  const report = { status: 'failed', checks: [], notes: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'r3js-live-'));
  report.profile = profile;
  let record, server, cdp;
  const cleanup = [];
  const check = async (name, body) => {
    const started = Date.now();
    try { await body(); report.checks.push({ name, ok: true, ms: Date.now() - started }); console.log('  ok   ' + name); }
    catch (error) { report.checks.push({ name, ok: false, message: String(error && error.message).slice(0, 4000) }); console.log('  FAIL ' + name + '\n       ' + String(error && error.message).split('\n').slice(0, 40).join('\n       ')); }
  };
  try {
    server = await Fixtures.start();
    const port = await reservePort();
    record = startApp(project, profile, port, server.origin + '/main');
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version', { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 40_000);
    cdp = (await H.attach(port, item => item.url === server.origin + '/main', 'fixture tab', 40_000)).cdp;
    await until('fixture loaded', () => cdp.evaluate('document.readyState === "complete" && !!window.log && !!document.getElementById("child").contentDocument'), 20_000);
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const t = { cdp, port, origin: server.origin, check, notes: report.notes, cleanup };
    if (!only || only === 'a') { console.log('part A: page helper'); await partA(t); }
    if (!only || only === 'limits') { console.log('part A: limits'); await partLimits(t); }
    if (!only || only === 'b') { console.log('part B: prelude with a reference host'); await partB(t); }
    report.status = report.checks.length && report.checks.every(item => item.ok) ? 'passed' : 'failed';
  } catch (error) {
    report.failure = String(error && error.stack || error);
    console.log('  FAIL (setup) ' + report.failure);
  } finally {
    for (const step of cleanup) { try { step(); } catch { /* closing */ } }
    cdp?.close();
    if (record) {
      try {
        if (!record.exited) await H.browserClose(record.port).catch(() => {});
        await until('Browser exit', () => record.exited, 50_000);
        report.exitCode = record.exitCode;
      } catch { report.left = 'the app did not exit after Browser.close (pid ' + record.child.pid + '); it was not killed'; report.status = 'failed'; }
    }
    if (server) await server.close();
    // Remove only our own profile: inside .tools\smoke, named r3js-*, not a link, and the app has exited.
    if (!keep && record && record.exited) {
      try {
        const real = fs.realpathSync(profile);
        const inside = path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^r3js-live-[A-Za-z0-9]+$/.test(path.basename(real));
        if (inside && real.toLowerCase() === path.resolve(profile).toLowerCase() && !fs.lstatSync(profile).isSymbolicLink()) {
          await delay(500);
          fs.rmSync(real, { recursive: true, force: true, maxRetries: 5, retryDelay: 300 });
          report.profileRemoved = !fs.existsSync(real);
        } else report.profileRemoved = false;
      } catch (error) { report.profileRemoved = false; report.profileError = String(error && error.message); }
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..', '..'));
  const args = process.argv.slice(2);
  const only = args.includes('--only') ? args[args.indexOf('--only') + 1] : '';
  const report = await run(project, args.includes('--keep'), only);
  const passed = report.checks.filter(item => item.ok).length;
  console.log(report.status.toUpperCase() + ' cef-repl browser-live: ' + passed + '/' + report.checks.length + ' checks' +
    ' | exit code ' + report.exitCode + ' | profile removed: ' + report.profileRemoved + (report.left ? ' | ' + report.left : ''));
  console.log('notes: ' + JSON.stringify(report.notes));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
