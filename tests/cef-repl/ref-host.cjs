'use strict';

// A small reference host for tests/cef-repl/browser-live.cjs (part B): it does over the debug
// port what cef-host/repl/OPS.md asks the Rust host to do, so that prelude.js and page-helper.js
// can be seen working together in a real browser before the real host exists. It is a test aid:
// no permission checks, no time limit, no output limits, one REPL context.
const fs = require('node:fs');
const path = require('node:path');

const REPL_DIR = path.resolve(__dirname, '..', '..', 'cef-host', 'repl');
const PRELUDE = 'globalThis.__naruRecordingFactory = (\n' +
  fs.readFileSync(path.join(REPL_DIR, 'tab-recording.js'), 'utf8') + '\n);\n' +
  fs.readFileSync(path.join(REPL_DIR, 'prelude.js'), 'utf8');
const HELPER = fs.readFileSync(path.join(REPL_DIR, 'page-helper.js'), 'utf8');
const MANIFEST = JSON.parse(fs.readFileSync(path.join(REPL_DIR, 'ops.json'), 'utf8'));
const CALL = 'function(n,a){const h=globalThis.__naruHelper;if(!h)return "__NO_HELPER__";return h.call(n,a)}';
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const fail = (message, name = 'Error') => Object.assign(new Error(message), { name });
const transient = error => /Cannot find context|Execution context was destroyed|__NO_HELPER__|Frame with the given id|No frame/i.test(String(error && error.message));

class RefHost {
  constructor({ repl, port }) {
    this.repl = repl;                 // CDP session of the tab that stands in for the hidden REPL context
    this.port = port;
    this.tabs = new Map();            // targetId -> {cdp, url, title, frames: Map(key -> {frameId, context}), keys: Map(frameId -> key), next, snap}
    this.active = null;
    this.out = [];
    this.runs = 0;
    this.counts = {};
  }

  async start() {
    await this.repl.send('Runtime.enable');
    await this.repl.send('Emulation.setFocusEmulationEnabled', { enabled: true });   // a background tab would throttle the prelude's timers
    await this.repl.send('Runtime.addBinding', { name: '__naru' });
    this.repl.listeners.push(message => {
      if (message.method === 'Runtime.bindingCalled' && message.params.name === '__naru') this.onBinding(message.params.payload);
    });
    const loaded = await this.repl.send('Runtime.evaluate', { expression: PRELUDE, replMode: true, returnByValue: true });
    if (loaded.exceptionDetails || loaded.result.value !== 'installed') throw new Error('prelude did not install: ' + JSON.stringify(loaded));
  }

  async track(targetId, cdp, info) {
    await cdp.send('Page.enable');
    await cdp.send('DOM.enable');
    await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    this.tabs.set(targetId, { cdp, url: info.url, title: info.title, frames: new Map(), keys: new Map(), next: 1, snap: null });
    this.active = targetId;
  }

  close() { /* the sessions belong to the caller */ }

  table() {
    return [...this.tabs].map(([targetId, tab]) => ({ targetId, url: tab.url, title: tab.title, ownership: 'owned', source: 'open_tab', viewport: { width: 1440, height: 900 } }));
  }

  // One tool call the way OPS.md describes it: beginRun, the code in replMode, the error text, endRun.
  async run(code) {
    this.out = [];
    await this.repl.send('Runtime.evaluate', { expression: 'globalThis.__naruBeginRun(' + JSON.stringify(JSON.stringify(
      { run: ++this.runs, code, tabs: this.table(), active: this.active, events: [] })) + ')', returnByValue: true });
    const result = await this.repl.send('Runtime.evaluate', { expression: code + '\n//# sourceURL=repl.js', replMode: true, awaitPromise: true, returnByValue: false }, 120_000);
    let error = '';
    if (result.exceptionDetails) {
      const thrown = result.exceptionDetails.exception || {};
      const argument = thrown.objectId ? { objectId: thrown.objectId } : { value: thrown.value !== undefined ? thrown.value : thrown.description };
      const formatted = thrown.objectId
        ? await this.repl.send('Runtime.callFunctionOn', { objectId: thrown.objectId, functionDeclaration: 'function(){return globalThis.__naruFormatError(this)}', returnByValue: true })
        : await this.repl.send('Runtime.evaluate', { expression: 'globalThis.__naruFormatError(' + JSON.stringify(argument.value) + ')', returnByValue: true });
      error = formatted.result.value;
    }
    const end = await this.repl.send('Runtime.evaluate', { expression: 'globalThis.__naruEndRun(' + JSON.stringify(JSON.stringify({ reason: error ? 'error' : 'done' })) + ')', returnByValue: true });
    return { text: this.out.join('\n'), out: this.out.slice(), error, end: JSON.parse(end.result.value) };
  }

  reply(text) {
    return this.repl.send('Runtime.evaluate', { expression: 'globalThis.__naruReply(' + JSON.stringify(text) + ')' }).catch(() => {});
  }

  async onBinding(payload) {
    const message = JSON.parse(payload);
    this.counts[message.op] = (this.counts[message.op] || 0) + 1;
    if (message.i === 0) {
      if (message.op === 'out') this.out.push(...message.a.parts);
      else if (message.op === 'tab.activate') this.active = message.a.t;
      return;
    }
    try {
      if (!(message.op in MANIFEST.ops)) throw fail('Unknown operation: ' + message.op);
      const value = await this.handle(message.op, message.a || {});
      // A helper answer is already JSON text: it is spliced in, not parsed.
      if (value && value.rawJson !== undefined) await this.reply('{"i":' + message.i + ',"ok":true,"v":' + value.rawJson + '}');
      else await this.reply(JSON.stringify({ i: message.i, ok: true, v: value }));
    } catch (error) {
      await this.reply(JSON.stringify({ i: message.i, ok: false, e: { name: error.name || 'Error', message: String(error.message) } }));
    }
  }

  tab(targetId) {
    const tab = this.tabs.get(targetId);
    if (!tab) throw fail('Tab ' + targetId + ' is not tracked in this session.');
    return tab;
  }

  // The isolated world of a frame, with the helper in it (made again whenever the document changed).
  async context(tab, key) {
    let frame = tab.frames.get(key);
    if (!frame) {
      if (key !== '') throw fail('Frame ' + key + ' is not known. Take a new snapshot.');
      const tree = await tab.cdp.send('Page.getFrameTree');
      frame = { frameId: tree.frameTree.frame.id, context: 0 };
      tab.frames.set('', frame);
    }
    if (!frame.context) {
      const world = await tab.cdp.send('Page.createIsolatedWorld', { frameId: frame.frameId, worldName: 'naru-agent' });
      const installed = await tab.cdp.send('Runtime.evaluate', { expression: HELPER, contextId: world.executionContextId, returnByValue: true });
      if (installed.exceptionDetails) throw new Error('Execution context was destroyed (helper install)');
      frame.context = world.executionContextId;
    }
    return frame;
  }

  // Runs `work(frame)`; a document change in between is retried 10 times, 200 ms apart.
  async inFrame(tab, key, work) {
    let last;
    for (let attempt = 0; attempt < 10; attempt++) {
      try {
        const frame = await this.context(tab, key);
        return await work(frame);
      } catch (error) {
        if (!transient(error)) throw error;
        last = error;
        const frame = tab.frames.get(key);
        if (frame) frame.context = 0;
        if (key === '') { tab.frames.clear(); tab.keys.clear(); }
        await sleep(200);
      }
    }
    throw last;
  }

  async helper(tab, key, name, args) {
    return this.inFrame(tab, key, async frame => {
      const result = await tab.cdp.send('Runtime.callFunctionOn', { executionContextId: frame.context, functionDeclaration: CALL,
        arguments: [{ value: name }, { value: args }], returnByValue: true, awaitPromise: true });
      if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description || 'Execution context was destroyed');
      if (result.result.value === '__NO_HELPER__') throw new Error('__NO_HELPER__');
      return result.result.value;
    });
  }

  async frameOrigin(tab, key) {
    if (!key) return { x: 0, y: 0 };
    const frame = tab.frames.get(key);
    if (!frame) throw fail('Frame ' + key + ' is not known. Take a new snapshot.');
    const owner = await tab.cdp.send('DOM.getFrameOwner', { frameId: frame.frameId });
    const quads = await tab.cdp.send('DOM.getContentQuads', { backendNodeId: owner.backendNodeId });
    if (!quads.quads.length) throw fail('Frame ' + key + ' is not visible.');
    return { x: quads.quads[0][0], y: quads.quads[0][1] };
  }

  async handle(op, a) {
    if (op === 'tabs.list') {
      const response = await fetch('http://127.0.0.1:' + this.port + '/json/list', { signal: AbortSignal.timeout(2000) });
      return (await response.json()).filter(item => item.type === 'page').map(item => ({ targetId: item.id, url: item.url, title: item.title, active: false, windowId: 0 }));
    }
    if (op === 'display') return { path: 'tmp/repl-display.' + a.format, format: a.format };
    if (/^tabs\./.test(op)) throw fail(op + ' is not part of the reference host');
    const tab = this.tab(a.t);
    const cdp = tab.cdp;
    switch (op) {
      case 'helper': {
        if (!(a.fn in MANIFEST.helper)) throw fail('Unknown page helper function: ' + a.fn);
        return { rawJson: await this.helper(tab, a.f || '', a.fn, a.args || []) };
      }
      case 'frame.child': {
        return this.inFrame(tab, a.f || '', async parent => {
          const handle = await cdp.send('Runtime.callFunctionOn', { executionContextId: parent.context, returnByValue: false,
            functionDeclaration: 'function(chain){return globalThis.__naruHelper.elementFor(chain, true)}', arguments: [{ value: a.chain || [{ k: 'ref', ref: a.ref }] }] });
          if (handle.exceptionDetails) throw fail(handle.exceptionDetails.exception?.description || handle.exceptionDetails.text);
          if (!handle.result.objectId) return null;
          const described = await cdp.send('DOM.describeNode', { objectId: handle.result.objectId });
          const frameId = described.node.frameId;
          if (!frameId) return null;
          let key = tab.keys.get(frameId);
          if (!key) { key = 'f' + tab.next++; tab.keys.set(frameId, key); tab.frames.set(key, { frameId, context: 0 }); }
          return { f: key };
        });
      }
      case 'frame.offset': return this.frameOrigin(tab, a.f || '');
      case 'snap.swap': {
        const previous = tab.snap;
        tab.snap = { key: a.key, url: a.url, tree: a.tree };
        return previous;
      }
      case 'page.navigate': {
        const result = await cdp.send('Page.navigate', { url: a.url });
        tab.frames.clear(); tab.keys.clear(); tab.snap = null;
        if (result.errorText) return { errorText: result.errorText };
        tab.url = a.url;
        return { url: a.url };
      }
      case 'page.history': {
        const history = await cdp.send('Page.getNavigationHistory');
        const entry = history.entries[history.currentIndex + a.delta];
        if (!entry) return { none: true };
        await cdp.send('Page.navigateToHistoryEntry', { entryId: entry.id });
        tab.frames.clear(); tab.keys.clear(); tab.snap = null;
        tab.url = entry.url;
        return { url: entry.url };
      }
      case 'page.reload': {
        await cdp.send('Page.reload');
        tab.frames.clear(); tab.keys.clear();
        return { url: tab.url };
      }
      case 'page.evaluate': {
        if (a.chain) {
          return this.inFrame(tab, a.f || '', async frame => {
            const result = await cdp.send('Runtime.callFunctionOn', { executionContextId: frame.context, returnByValue: true, awaitPromise: true, userGesture: !!a.userGesture,
              functionDeclaration: 'function(chain, arg){return globalThis.__naruHelper.' + (a.all ? 'evaluateAll' : 'evaluate') + '(chain, (' + a.fn + '), arg)}',
              arguments: [{ value: a.chain }, a.arg === undefined ? {} : { value: a.arg }] });
            if (result.exceptionDetails) throw fail('Evaluation failed: ' + String(result.exceptionDetails.exception?.description || result.exceptionDetails.text).split('\n')[0]);
            return { rawJson: result.result.value };
          });
        }
        const expression = a.fn !== undefined ? '(' + a.fn + ')(' + (a.arg === undefined ? '' : JSON.stringify(a.arg)) + ')' : a.expr;
        const params = { expression, returnByValue: true, awaitPromise: true, userGesture: !!a.userGesture };
        if (a.world === 'isolated') params.contextId = (await this.context(tab, '')).context;
        const result = await cdp.send('Runtime.evaluate', params);
        if (result.exceptionDetails) throw fail('Evaluation failed: ' + String(result.exceptionDetails.exception?.description || result.exceptionDetails.text).split('\n')[0]);
        return { v: result.result.value };
      }
      case 'page.screenshot': {
        const params = { format: a.type || 'png' };
        if (a.quality != null && params.format !== 'png') params.quality = a.quality;
        if (a.clip) params.clip = { ...a.clip, scale: 1 };
        if (a.fullPage) params.captureBeyondViewport = true;
        const shot = await cdp.send('Page.captureScreenshot', params);
        return { data: shot.data, mime: 'image/' + params.format, path: a.path };
      }
      case 'page.console': return [];
      case 'input.mouse': {
        const origin = await this.frameOrigin(tab, a.f || '');
        const x = a.x + origin.x, y = a.y + origin.y;
        const base = { x, y, modifiers: a.modifiers || 0 };
        if (a.type === 'move') await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...base });
        else if (a.type === 'down') await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...base, button: a.button || 'left', buttons: 1, clickCount: a.clickCount || 1 });
        else if (a.type === 'up') await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...base, button: a.button || 'left', buttons: 0, clickCount: a.clickCount || 1 });
        else if (a.type === 'wheel') await cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', ...base, deltaX: a.deltaX || 0, deltaY: a.deltaY || 0 });
        else if (a.type === 'click') {
          await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...base });
          for (let n = 1; n <= (a.clickCount || 1); n++) {
            await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...base, button: a.button || 'left', buttons: 1, clickCount: n });
            if (a.delay) await sleep(a.delay);
            await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...base, button: a.button || 'left', buttons: 0, clickCount: n });
          }
        } else throw fail('Unknown mouse action: ' + a.type);
        return {};
      }
      case 'input.tap': {
        const origin = await this.frameOrigin(tab, a.f || '');
        await this.handle('input.mouse', { t: a.t, type: 'click', x: a.x + origin.x, y: a.y + origin.y });
        return {};
      }
      case 'input.keys': {
        for (const event of a.seq) {
          await cdp.send('Input.dispatchKeyEvent', { type: event.type, key: event.key, code: event.code, windowsVirtualKeyCode: event.vk, nativeVirtualKeyCode: event.vk,
            modifiers: event.modifiers || 0, text: event.text, unmodifiedText: event.text, location: event.location });
          if (a.delay && event.type !== 'keyUp') await sleep(a.delay);
        }
        return {};
      }
      case 'input.text': await cdp.send('Input.insertText', { text: a.text }); return {};
      default: throw fail('Unknown operation: ' + op);
    }
  }
}

module.exports = { RefHost };
