const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');
const D = require('./fake-dom.cjs');

const ext = path.resolve(__dirname, '../../cef-host/extension');
const moduleEntry = 'ai/index.js';
const pages = ['conversation', 'settings', 'newtab', 'tasks', 'terminal', 'routines', 'minichat', 'sidepanel'];

async function loadPage(page) {
  const html = fs.readFileSync(path.join(ext, page + '.html'), 'utf8');
  const scripts = [...html.matchAll(/<script\b([^>]*)>/g)].map(([, attrs]) => ({
    src: /\bsrc="([^"]+)"/.exec(attrs)?.[1],
    module: /\btype="module"/.test(attrs),
    defer: /\bdefer\b/.test(attrs),
    async: /\basync\b/.test(attrs),
  }));
  const entryAt = scripts.findIndex((script) => script.src === moduleEntry);
  assert.ok(entryAt > 0 && scripts[entryAt].module, page);
  assert.ok(scripts.every((script) => script.src && !script.async), page);
  assert.ok(scripts.slice(entryAt + 1).every((script) => script.defer), page);

  const win = D.fakeWin();
  const doc = D.makeDoc();
  doc.querySelectorAll = () => [];
  win.location.href = `chrome-extension://naru/${page}.html`;
  const context = vm.createContext(Object.assign(win, {
    document: doc,
    chrome: D.fakeChrome(),
    fetch: () => new Promise(() => {}),
    navigator: {},
    URL, URLSearchParams, AbortController, TextDecoder, TextEncoder,
  }));
  vm.runInContext('window = globalThis', context);

  const modules = new Map();
  const getModule = (filename) => {
    if (!modules.has(filename)) {
      assert.ok(filename.startsWith(path.join(ext, 'ai') + path.sep), filename);
      modules.set(filename, new vm.SourceTextModule(fs.readFileSync(filename, 'utf8'), {
        context,
        identifier: filename,
      }));
    }
    return modules.get(filename);
  };

  // Parser-blocking classics run first. The module and deferred classics then run in DOM order.
  const deferred = (script) => script.module || script.defer;
  for (const script of [...scripts.filter((script) => !deferred(script)), ...scripts.filter(deferred)]) {
    const filename = path.join(ext, script.src);
    if (script.module) {
      const entry = getModule(filename);
      await entry.link((specifier, parent) => getModule(path.resolve(path.dirname(parent.identifier), specifier)));
      await entry.evaluate();
      assert.equal(context.NaruAiView, entry.namespace.default);
    } else {
      vm.runInContext(fs.readFileSync(filename, 'utf8'), context, { filename });
    }
  }

  assert.ok(doc.app.children.length > 0, page);
  assert.equal(context.NaruAiView.normalizeAi(null).workspace.ready, false);
  return Object.keys(context.NaruAiView).sort();
}

test('extension pages boot with ES modules and CommonJS exposes the same API', async () => {
  if (!vm.SourceTextModule) {
    execFileSync(process.execPath, ['--experimental-vm-modules', '--test', __filename], { stdio: 'pipe' });
    return;
  }

  const expected = Object.keys(require(path.join(ext, 'ai-view.js'))).sort();
  for (const page of pages) assert.deepEqual(await loadPage(page), expected, page);
});
