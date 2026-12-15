'use strict';

// Minimal CDP helpers for the CEF live tests (Node 24 built-ins only, 127.0.0.1 only).
const { setTimeout: delay } = require('node:timers/promises');

class CheckFailure extends Error {}
function check(value, message) {
  if (!value) throw new CheckFailure(message);
}

async function until(label, probe, timeout = 20_000, interval = 100) {
  const deadline = Date.now() + timeout;
  let last;
  for (;;) {
    try {
      const value = await probe();
      if (value) return value;
    } catch (error) {
      last = error;
    }
    if (Date.now() > deadline) {
      throw new CheckFailure('Timed out: ' + label + (last instanceof CheckFailure ? ' (' + last.message + ')' : ''));
    }
    await delay(interval);
  }
}

class Cdp {
  static async connect(wsUrl, port) {
    const url = new URL(wsUrl);
    check(url.protocol === 'ws:' && url.hostname === '127.0.0.1' && Number(url.port) === port,
      'Unexpected debugger endpoint');
    const socket = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(new CheckFailure('Cannot connect debugger endpoint'));
    });
    return new Cdp(socket);
  }

  constructor(socket) {
    this.socket = socket;
    this.next = 1;
    this.pending = new Map();
    this.listeners = [];
    socket.onmessage = event => {
      const message = JSON.parse(event.data);
      if (message.id !== undefined) {
        const waiter = this.pending.get(message.id);
        if (!waiter) return;
        this.pending.delete(message.id);
        if (message.error) waiter.fail(new Error(JSON.stringify(message.error)));
        else waiter.ok(message.result);
      } else {
        for (const listener of this.listeners) listener(message);
      }
    };
    socket.onclose = () => {
      for (const waiter of this.pending.values()) waiter.fail(new Error('debugger closed'));
      this.pending.clear();
    };
  }

  send(method, params = {}, timeout = 30_000) {
    const id = this.next++;
    this.socket.send(JSON.stringify({ id, method, params }));
    return new Promise((ok, fail) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        fail(new Error('CDP timeout: ' + method));
      }, timeout);
      this.pending.set(id, { ok: v => { clearTimeout(timer); ok(v); }, fail: e => { clearTimeout(timer); fail(e); } });
    });
  }

  async evaluate(expression, { gesture = false } = {}) {
    const result = await this.send('Runtime.evaluate', {
      expression, awaitPromise: true, returnByValue: true, userGesture: gesture,
    });
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text);
    }
    return result.result.value;
  }

  // A real mouse click: moves, presses and releases at the element centre and
  // verifies the element is what the pointer actually hits.
  async click(selector, button = 'left') {
    check(button === 'left' || button === 'right', 'Unsupported mouse button: ' + button);
    const box = await this.evaluate(`(async () => {
      const e = document.querySelector(${JSON.stringify(selector)});
      if (!e) return { missing: true };
      e.scrollIntoView({ block: 'center', inline: 'center' });
      await Promise.race([new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))), new Promise(r => setTimeout(r, 100))]);
      const r = e.getBoundingClientRect();
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      const hit = document.elementFromPoint(x, y);
      return { x, y, disabled: !!e.disabled, hidden: !r.width || !r.height, hit: !!hit && e.contains(hit) };
    })()`);
    check(box && !box.missing, 'Missing element: ' + selector);
    check(!box.disabled && !box.hidden, 'Element not clickable: ' + selector);
    check(box.hit, 'Pointer would not hit element: ' + selector);
    await this.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box.x, y: box.y });
    for (const type of ['mousePressed', 'mouseReleased']) {
      await this.send('Input.dispatchMouseEvent', { type, x: box.x, y: box.y, button, buttons: type === 'mouseReleased' ? 0 : (button === 'right' ? 2 : 1), clickCount: 1 });
    }
  }

  async key(key, code, vk) {
    for (const type of ['rawKeyDown', 'keyUp']) {
      await this.send('Input.dispatchKeyEvent', { type, key, code, windowsVirtualKeyCode: vk });
    }
  }

  async typeInto(selector, text) {
    await this.click(selector);
    await this.evaluate(`(() => { const e = document.querySelector(${JSON.stringify(selector)}); e.focus(); e.select && e.select(); })()`);
    await this.send('Input.insertText', { text });
  }

  close() {
    try { this.socket.close(); } catch { /* already closed */ }
  }
}

async function listTargets(port) {
  const response = await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(2000) });
  check(response.ok, 'Target list unavailable');
  return response.json();
}

async function attach(port, predicate, label, timeout = 20_000) {
  return until(label, async () => {
    const target = (await listTargets(port)).find(item => item.type === 'page' && item.webSocketDebuggerUrl && predicate(item));
    return target ? { target, cdp: await Cdp.connect(target.webSocketDebuggerUrl, port) } : null;
  }, timeout);
}

async function openTab(port, url) {
  const response = await fetch('http://127.0.0.1:' + port + '/json/new?' + encodeURIComponent(url), {
    method: 'PUT', signal: AbortSignal.timeout(5000),
  });
  check(response.ok, 'Could not open the extension page');
  return response.json();
}

// Which page targets report document.visibilityState === "visible" (the active tabs).
async function visibleTargets(port) {
  const visible = [];
  for (const target of (await listTargets(port)).filter(item => item.type === 'page' && item.webSocketDebuggerUrl)) {
    let cdp;
    try {
      cdp = await Cdp.connect(target.webSocketDebuggerUrl, port);
      if (await cdp.evaluate('document.visibilityState') === 'visible') visible.push(target.id);
    } catch { /* A closing or non-scriptable target is not an active tab. */ } finally { cdp?.close(); }
  }
  return visible.sort();
}

// A PNG of the page as a buffer. A capture that does not answer in time is asked for once more:
// now and then the first one of a page hangs ("CDP timeout: Page.captureScreenshot", cause not
// found) and the second one answers at once.
async function screenshot(cdp, timeout = 15_000) {
  const capture = () => cdp.send('Page.captureScreenshot', { format: 'png' }, timeout);
  let png;
  try {
    png = await capture();
  } catch (error) {
    if (!/CDP timeout/.test(String(error && error.message))) throw error;
    png = await capture();
  }
  return Buffer.from(png.data, 'base64');
}

// Normal close through the debug port (never kills other instances).
async function browserClose(port) {
  const version = await (await fetch('http://127.0.0.1:' + port + '/json/version', { signal: AbortSignal.timeout(2000) })).json();
  const cdp = await Cdp.connect(version.webSocketDebuggerUrl, port);
  try {
    await cdp.send('Browser.close', {}, 5000);
  } catch { /* The connection can drop while the browser exits. */ } finally { cdp.close(); }
}

// Starts the app for a test where the user cannot see it and it cannot take the user's focus: on a Windows desktop
// of its own (helpers/hidden-desktop.ps1). A window that is started on the desktop the user works on comes to the
// front by itself, whatever the test does afterwards, so every live test starts the app through this.
// What comes back is the process of the launcher: it lives as long as the app and exits with the app's exit code, and
// its `kill` ends the app with it. Windows notifications are drawn by the app itself in a test (on that desktop),
// never by Windows on the user's screen.
// NARU_TEST_VISIBLE=1 starts the app on the user's desktop instead: only when the user asks to watch a test.
const QUIET_FEATURES = '--disable-features=NativeNotifications,SystemNotifications';
function spawnApp(exe, args = [], options = {}) {
  const { spawn, spawnSync } = require('node:child_process');
  const path = require('node:path');
  const list = args.some(arg => String(arg).startsWith('--disable-features=')) ? args.map(String) : [...args.map(String), QUIET_FEATURES];
  if (process.env.NARU_TEST_VISIBLE === '1') return spawn(exe, list, options);
  const launcher = path.join(__dirname, 'hidden-desktop.ps1');
  const child = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', '-File', launcher,
    '-Exe', exe, '-ArgumentsBase64', Buffer.from(JSON.stringify(list), 'utf8').toString('base64'),
    ...(options.cwd ? ['-WorkingDirectory', options.cwd] : [])], { ...options, windowsHide: true });
  // The app is a child of the launcher: ending the launcher alone would leave it running where nobody sees it.
  child.kill = () => {
    if (child.pid && child.exitCode === null) spawnSync('taskkill.exe', ['/PID', String(child.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' });
    return true;
  };
  return child;
}

module.exports = { CheckFailure, check, until, delay, Cdp, listTargets, attach, openTab, visibleTargets, screenshot, browserClose, spawnApp };
