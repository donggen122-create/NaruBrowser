'use strict';

// The 'filechooser' page event of the prelude: interception follows the listeners of one run,
// choosers carry only an id the host checks, and setFiles reaches the host with session paths.
const test = require('node:test');
const assert = require('node:assert/strict');
const { createRepl, HostError, tab } = require('./fake-host.cjs');

function chooserRepl(handlers = {}) {
  const host = createRepl({
    tabs: [tab('A'), tab('B', 'https://user.test/', 'User', { ownership: 'borrowed' })],
    active: 'A',
    handlers: {
      'page.fileChooser': () => null,
      'page.chooserSetFiles': () => null,
      'page.evaluate': () => ({}),
      ...handlers,
    },
    globals: { sendEvent: event => host.event(event) },
  });
  return host;
}
const switches = host => host.opsOf('page.fileChooser').map(({ a }) => `${a.t}:${a.on}`);

test('waitForEvent intercepts before the next action, hands over a chooser and switches off after it', async () => {
  const host = chooserRepl();
  const run = await host.exec(`
    const ready = page.waitForEvent('filechooser');
    await page.evaluate('1');                       // stands for the click that opens the picker
    sendEvent({ type: 'filechooser', targetId: 'A', id: 7, multiple: true, input: true });
    const chooser = await ready;
    console.log(String(chooser.isMultiple()), chooser.page() === page);
    await chooser.setFiles(['attachments/a.txt', 'tmp/b.txt']);
  `);
  assert.equal(run.error, null, run.formatted);
  assert.ok(run.out.includes('true true'));
  const order = host.requests.filter(({ op }) => ['page.fileChooser', 'page.evaluate'].includes(op)).map(({ op, a }) => op + (op === 'page.fileChooser' ? ':' + a.on : ''));
  assert.deepEqual(order.slice(0, 2), ['page.fileChooser:true', 'page.evaluate'], 'interception is requested before the action');
  assert.deepEqual(switches(host), ['A:true', 'A:false']);
  assert.deepEqual(host.opsOf('page.chooserSetFiles').map(({ a }) => a), [{ t: 'A', id: 7, paths: ['attachments/a.txt', 'tmp/b.txt'] }]);
});

test('on/once/off keep one interception per tab while any listener is left', async () => {
  const host = chooserRepl();
  const run = await host.exec(`
    const seen = [];
    const a = c => seen.push('a' + c.isMultiple()), b = c => seen.push('b');
    page.on('filechooser', a).on('filechooser', b);
    page.off('filechooser', b);
    sendEvent({ type: 'filechooser', targetId: 'A', id: 1, multiple: false, input: true });
    page.once('filechooser', b);
    sendEvent({ type: 'filechooser', targetId: 'A', id: 2, multiple: false, input: true });
    page.off('filechooser', a);
    sendEvent({ type: 'filechooser', targetId: 'A', id: 3, multiple: false, input: true });
    await page.evaluate('1');
    console.log(seen.join(','));
  `);
  assert.equal(run.error, null, run.formatted);
  assert.ok(run.out.includes('afalse,afalse,b'));
  assert.deepEqual(switches(host), ['A:true', 'A:false']);
  assert.ok(run.out.some(line => line.includes('opened a file chooser after its filechooser listener was removed')));
});

test('setFiles checks its arguments, is used once, and null clears', async () => {
  const host = chooserRepl();
  const run = await host.exec(`
    page.on('filechooser', () => {});
    const single = page.waitForEvent('filechooser');
    sendEvent({ type: 'filechooser', targetId: 'A', id: 4, multiple: false, input: true });
    const chooser = await single;
    for (const bad of [['tmp/a', 'tmp/b'], 5, [''], new Array(33).fill('tmp/a')]) {
      try { await chooser.setFiles(bad); console.log('UNEXPECTED'); } catch (error) { console.log(error.name); }
    }
    await chooser.setFiles(null);
    try { await chooser.setFiles('tmp/a'); console.log('UNEXPECTED'); } catch (error) { console.log('reuse', /already used/.test(error.message)); }
    const picker = page.waitForEvent('filechooser');
    sendEvent({ type: 'filechooser', targetId: 'A', id: 5, multiple: false, input: false });
    try { await (await picker).setFiles('tmp/a'); console.log('UNEXPECTED'); } catch (error) { console.log('no input', error.name); }
  `);
  assert.equal(run.error, null, run.formatted);
  assert.ok(!run.out.includes('UNEXPECTED'));
  assert.equal(run.out.filter(line => line === 'TypeError').length, 4);
  assert.ok(run.out.includes('reuse true') && run.out.includes('no input TypeError'));
  assert.deepEqual(host.opsOf('page.chooserSetFiles').map(({ a }) => a), [{ t: 'A', id: 4, paths: [] }]);
});

test('user tabs, timeouts, refused interception and the end of a run', async () => {
  const host = chooserRepl({
    'page.fileChooser': a => { if (a.t === 'A' && a.on && host.refuse) throw new HostError('This tab shows a page of the browser itself.'); return null; },
  });
  let run = await host.exec("await tabs[1].waitForEvent('filechooser');");
  assert.match(run.error.message, /tab opened by this session/);
  run =await host.exec("try { tabs[1].on('filechooser', () => {}); } catch (error) { console.log(error.name); }");
  assert.ok(run.out.includes('TypeError'));
  assert.equal(host.opsOf('page.fileChooser').length, 0, 'a user tab is never intercepted');

  run = await host.exec("await page.waitForEvent('filechooser', { timeout: 5 });");
  assert.equal(run.error.name, 'TimeoutError');
  assert.deepEqual(switches(host), ['A:true', 'A:false']);

  host.refuse = true;
  run = await host.exec("await page.waitForEvent('filechooser');");
  assert.match(run.error.message, /browser itself/);
  run = await host.exec("page.on('filechooser', () => {}); await page.evaluate('1'); await page.evaluate('1');");
  assert.equal(run.error, null);
  assert.ok(run.out.some(line => line.startsWith('[warning] filechooser listener removed:')));
  host.refuse = false;

  const before = host.opsOf('page.fileChooser').length;
  run = await host.exec("page.on('filechooser', () => {}); globalThis.left = page.waitForEvent('filechooser');");
  assert.equal(run.error, null);
  assert.equal(host.opsOf('page.fileChooser').length, before + 1, 'one switch on; the host switches off when the run ends');
  run = await host.exec("sendEvent({ type: 'filechooser', targetId: 'A', id: 9, multiple: false, input: true }); await left;");
  assert.equal(run.error.name, 'AbortError');
  assert.ok(run.out.some(line => line.includes('dismissed without files')), 'listeners of an earlier run are gone');
});
