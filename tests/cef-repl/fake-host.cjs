'use strict';

// A stand-in for the Rust host, for the node unit tests of cef-host/repl/prelude.js.
// It loads the prelude into a vm context, answers its operations (cef-host/repl/OPS.md)
// with handlers a test supplies, collects the output, and drives a virtual clock so
// that polling schedules can be checked without waiting.
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const REPL_DIR = path.resolve(__dirname, '..', '..', 'cef-host', 'repl');
const PRELUDE = 'globalThis.__naruRecordingFactory = (\n' +
  fs.readFileSync(path.join(REPL_DIR, 'tab-recording.js'), 'utf8') + '\n);\n' +
  fs.readFileSync(path.join(REPL_DIR, 'prelude.js'), 'utf8');
const HELPER = fs.readFileSync(path.join(REPL_DIR, 'page-helper.js'), 'utf8');
const MANIFEST = JSON.parse(fs.readFileSync(path.join(REPL_DIR, 'ops.json'), 'utf8'));

class HostError extends Error {
  constructor(message, name = 'Error') { super(message); this.name = name; }
}

function createClock() {
  const clock = { now: 1_000_000, timers: new Map(), next: 1 };
  clock.set = (fn, ms, repeat) => {
    const id = clock.next++;
    clock.timers.set(id, { at: clock.now + Math.max(0, Number(ms) || 0), fn, every: repeat ? Math.max(1, Number(ms) || 0) : 0, order: id });
    return id;
  };
  clock.clear = id => { clock.timers.delete(id); };
  // Fires the earliest timer, moving the clock to it. Returns false when none is left.
  clock.fireNext = () => {
    let pick = null, pickId = 0;
    for (const [id, timer] of clock.timers) {
      if (!pick || timer.at < pick.at || (timer.at === pick.at && timer.order < pick.order)) { pick = timer; pickId = id; }
    }
    if (!pick) return false;
    clock.now = Math.max(clock.now, pick.at);
    if (pick.every) pick.at = clock.now + pick.every; else clock.timers.delete(pickId);
    pick.fn();
    return true;
  };
  return clock;
}

// createRepl({tabs, active, handlers, helper, globals})
//   handlers: {'<op>': (a, host) => value | Promise}   (throw HostError to fail an operation)
//   helper:   {'<fn>': (args, a, host) => value}       (page-helper functions, answered inside the "helper" operation)
function createRepl(options = {}) {
  const clock = createClock();
  const host = {
    clock,
    out: [],                // output pieces, in order
    requests: [],           // {op, a, at} for every operation and notification
    activated: [],          // tab.activate notifications
    tabs: (options.tabs || []).map(tab => ({ ...tab })),
    active: options.active ?? null,
    handlers: { ...(options.handlers || {}) },
    helper: { ...(options.helper || {}) },
    queue: [],
    run: 0,
  };
  const sandbox = {
    TextEncoder, TextDecoder, URL, URLSearchParams, Response, atob, btoa, queueMicrotask, structuredClone,
    setTimeout: (fn, ms) => clock.set(fn, ms, false),
    setInterval: (fn, ms) => clock.set(fn, ms, true),
    clearTimeout: id => clock.clear(id),
    clearInterval: id => clock.clear(id),
    ...(options.globals || {}),
  };
  sandbox.__naru = payload => {
    if (typeof payload !== 'string') throw new Error('Invalid arguments: should be exactly one string.');
    const message = JSON.parse(payload);
    host.requests.push({ op: message.op, a: message.a, at: clock.now, i: message.i });
    if (message.i === 0) {
      if (message.op === 'out') host.out.push(...message.a.parts);
      else if (message.op === 'tab.activate') { host.activated.push(message.a.t); host.active = message.a.t; }
      else throw new Error('Unknown notification ' + message.op);
      return;
    }
    host.queue.push(message);
  };
  const context = vm.createContext(sandbox);
  vm.runInContext('Date.now = () => __clockNow();', Object.assign(context, { __clockNow: () => clock.now }));
  host.installed = vm.runInContext(PRELUDE, context, { filename: 'naru-prelude.js' });
  host.context = context;
  host.global = name => vm.runInContext(name, context);

  const answer = async message => {
    let reply;
    try {
      if (!(message.op in MANIFEST.ops)) throw new HostError('Unknown operation: ' + message.op);
      let value;
      if (message.op === 'helper') {
        const fn = host.helper[message.a.fn];
        if (!(message.a.fn in MANIFEST.helper)) throw new HostError('Unknown page helper function: ' + message.a.fn);
        if (!fn) throw new HostError('The test has no page helper function ' + message.a.fn);
        try { value = { ok: true, v: await fn(message.a.args, message.a, host) }; }
        catch (error) { if (error.hostLevel) throw error; value = { ok: false, e: { name: error.name, message: error.message } }; }
      } else {
        const handler = host.handlers[message.op];
        if (!handler) throw new HostError('The test has no handler for ' + message.op);
        value = await handler(message.a, host);
        // Like the real host, keep the session tab table in step with what the operations did.
        if (/^tabs\.(open|attach|attachActive)$/.test(message.op) && value && value.tab && !host.tabs.some(item => item.targetId === value.tab.targetId)) host.tabs.push({ ...value.tab });
        if (message.op === 'tabs.close') host.tabs = host.tabs.filter(item => item.targetId !== message.a.t);
      }
      reply = { i: message.i, ok: true, v: value };
    } catch (error) {
      reply = { i: message.i, ok: false, e: { name: error.name || 'Error', message: error.message } };
    }
    context.__naruReply(JSON.stringify(reply));
  };
  // Answers what is queued. Returns true when something was answered.
  host.deliver = async () => {
    if (!host.queue.length) return false;
    const batch = host.queue.splice(0);
    for (const message of batch) await answer(message);
    return true;
  };
  host.begin = (extra = {}) => JSON.parse(context.__naruBeginRun(JSON.stringify({ run: ++host.run, tabs: host.tabs, active: host.active, events: [], ...extra })));
  host.end = (reason = 'done') => JSON.parse(context.__naruEndRun(JSON.stringify({ reason })));
  host.event = event => context.__naruEvent(JSON.stringify(event));
  // Waits for a promise from the context while answering operations and firing virtual timers.
  host.settle = async promise => {
    let state = null;
    Promise.resolve(promise).then(value => { state = { value }; }, error => { state = { error }; });
    for (let guard = 0; guard < 200_000; guard++) {
      await new Promise(resolve => setImmediate(resolve));
      if (state) break;
      if (await host.deliver()) continue;
      if (!clock.fireNext()) throw new Error('The REPL code is waiting for something that never comes');
    }
    if (!state) throw new Error('The REPL code did not finish');
    if ('error' in state) throw state.error;
    return state.value;
  };
  // One tool call: begin, run the code the way the host does (top-level await), end. -> {out, error, end}
  host.exec = async (code, extra = {}) => {
    const from = host.out.length;
    host.begin({ code, ...extra });
    let error = null;
    try {
      const script = new vm.Script('(async () => {\n' + code + '\n})()', { filename: 'repl.js', lineOffset: -1 });
      await host.settle(script.runInContext(context));
    } catch (caught) { error = caught; }
    const end = host.end(error ? 'error' : 'done');
    return { out: host.out.slice(from), text: host.out.slice(from).join('\n'), error, end, formatted: error ? context.__naruFormatError(error) : '' };
  };
  host.opsOf = name => host.requests.filter(request => request.op === name);
  host.helperCalls = name => host.requests.filter(request => request.op === 'helper' && request.a.fn === name);
  return host;
}

const tab = (targetId, url = 'https://example.test/', title = 'Example', extra = {}) =>
  ({ targetId, url, title, ownership: 'owned', source: 'open_tab', viewport: { width: 1440, height: 900 }, ...extra });

module.exports = { createRepl, createClock, HostError, tab, PRELUDE, HELPER, MANIFEST, REPL_DIR };
