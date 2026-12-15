'use strict';
// The `visual` block of an answer (docs/CEF_R5B_OUTPUTS.md, "visual"): what the renderer hands over, what the block
// is while it is being written and when it is finished, what it reads of the frame's messages, and where in the
// extension model-written HTML may become a document at all.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const { renderMarkdown } = require(path.join(ext, 'markdown.js'));
const V = require(path.join(ext, 'visual-block.js'));

const HTML = '<!doctype html><html><body><p>표</p><script>document.body.dataset.ran = "1"</script></body></html>';
const block = (body, closed = true) => '```visual\n' + body + (closed ? '\n```' : '');

// A window that keeps its message listeners, so a test can deliver a message as a frame would.
function fakeWin() {
  const listeners = [];
  return {
    listeners,
    addEventListener(type, fn) { if (type === 'message') listeners.push(fn); },
    removeEventListener(type, fn) { const at = listeners.indexOf(fn); if (at !== -1) listeners.splice(at, 1); },
    deliver(event) { for (const fn of listeners.slice()) fn(event); },
  };
}
// The frame element of the fake DOM has no window: give it one that records what it is sent.
function withWindow(iframe) {
  const posted = [];
  iframe.contentWindow = { postMessage(message, target) { posted.push([message, target]); } };
  return posted;
}

test('the renderer hands a visual block to the view, and keeps a code block when the view takes none', () => {
  const doc = D.makeDoc();
  const seen = [];
  const mark = (html, info) => { seen.push([html, info]); const el = doc.createElement('div'); el.setAttribute('data-role', 'drawn'); return el; };
  const root = renderMarkdown(doc, '앞\n\n' + block(HTML) + '\n\n뒤', { visual: mark });
  assert.equal(D.byRole(root, 'drawn').length, 1);
  assert.equal(D.byRole(root, 'md-code').length, 0);
  assert.deepEqual(seen, [[HTML, { closed: true }]]);
  // not closed yet (the answer is still being written)
  seen.length = 0;
  renderMarkdown(doc, block('<html><body>쓰는 중', false), { visual: mark, streaming: true });
  assert.deepEqual(seen, [['<html><body>쓰는 중', { closed: false }]]);
  // without the option, with a view that declines, and with one that throws: an ordinary code block
  for (const visual of [undefined, () => null, () => { throw new Error('x'); }]) {
    const plain = renderMarkdown(doc, block(HTML), visual ? { visual } : {});
    assert.equal(D.byRole(plain, 'md-code').length, 1);
    assert.equal(D.all(plain, (e) => e.tagName === 'CODE')[0].textContent, HTML);
  }
  // another language is never handed over
  seen.length = 0;
  renderMarkdown(doc, '```html\n' + HTML + '\n```', { visual: mark });
  assert.deepEqual(seen, []);
});

test('while the answer is written the block is a placeholder; an empty one too', () => {
  const doc = D.makeDoc();
  for (const opts of [{ html: HTML, complete: false }, { html: '   ', complete: true }, { complete: true }]) {
    const el = V.create(doc, { ...opts, win: fakeWin() });
    assert.equal(D.byRole(el, 'md-visual-building').length, 1);
    assert.equal(D.one(el, 'md-visual-building').textContent, '시각화를 만드는 중');
    assert.equal(D.byRole(el, 'md-visual-frame').length, 0);
  }
});

test('a finished block is a sandboxed frame of the extension page that is sent the document once', () => {
  const doc = D.makeDoc();
  const win = fakeWin();
  const el = V.create(doc, { html: HTML, complete: true, win, theme: () => ({ scheme: 'dark', bg: '#111' }) });
  const frame = D.one(el, 'md-visual-frame');
  assert.equal(frame.tagName, 'IFRAME');
  assert.equal(frame.attributes.src, 'visual-frame.html');
  assert.equal(frame.attributes.sandbox, 'allow-scripts allow-forms');
  assert.equal(frame.attributes.title, '시각화');
  // nothing of the document is in the attributes of the page: it goes by message
  assert.equal(JSON.stringify(frame.attributes).includes('표'), false);
  assert.equal('srcdoc' in frame.attributes, false);
  const posted = withWindow(frame);
  // the frame says it is ready: it gets the document, with the theme, and only once
  win.deliver({ source: frame.contentWindow, data: { type: 'naru-visual-ready' } });
  win.deliver({ source: frame.contentWindow, data: { type: 'naru-visual-ready' } });
  assert.deepEqual(posted, [[{ type: 'naru-visual', html: HTML, theme: { scheme: 'dark', bg: '#111' } }, '*']]);
});

test('only the height is read, only from the frame of the block, and within limits', () => {
  const doc = D.makeDoc();
  const win = fakeWin();
  const el = V.create(doc, { html: HTML, complete: true, win });
  const frame = D.one(el, 'md-visual-frame');
  withWindow(frame);
  const height = () => frame.style.height;
  assert.equal(height(), '160px');
  win.deliver({ source: frame.contentWindow, data: { type: 'naru-visual-height', height: 321.2 } });
  assert.equal(height(), '322px');
  // from somewhere else, of another kind, or not a number: ignored
  win.deliver({ source: {}, data: { type: 'naru-visual-height', height: 900 } });
  win.deliver({ source: frame.contentWindow, data: { type: 'open', url: 'https://example.com/' } });
  win.deliver({ source: frame.contentWindow, data: 'naru-visual-height' });
  win.deliver({ source: frame.contentWindow, data: null });
  assert.equal(height(), '322px');
  win.deliver({ source: frame.contentWindow, data: { type: 'naru-visual-height', height: 'tall' } });
  assert.equal(height(), '160px', 'a height that is no number is the starting height');
  // limits
  win.deliver({ source: frame.contentWindow, data: { type: 'naru-visual-height', height: 5 } });
  assert.equal(height(), V.MIN_HEIGHT + 'px');
  win.deliver({ source: frame.contentWindow, data: { type: 'naru-visual-height', height: 1e9 } });
  assert.equal(height(), V.MAX_HEIGHT + 'px');
  assert.equal(V.clampHeight(Infinity), 160);
});

test('"크게 보기" opens the same document in a dialog and closing removes it', () => {
  const doc = D.makeDoc();
  const win = fakeWin();
  const el = V.create(doc, { html: HTML, complete: true, win });
  doc.app.appendChild(el);
  const button = D.one(el, 'md-visual-expand');
  assert.equal(button.attributes['aria-label'], '시각화 크게 보기');
  const before = win.listeners.length;
  button.click();
  const dialogs = D.byRole(doc.body || doc.app, 'md-visual-dialog').concat(D.byRole(doc.app, 'md-visual-dialog'));
  assert.ok(dialogs.length >= 1);
  const dialog = dialogs[0];
  const large = D.one(dialog, 'md-visual-frame');
  assert.equal(large.attributes.sandbox, 'allow-scripts allow-forms');
  const posted = withWindow(large);
  win.deliver({ source: large.contentWindow, data: { type: 'naru-visual-ready' } });
  assert.equal(posted[0][0].html, HTML);
  assert.equal(win.listeners.length, before + 1);
  D.one(dialog, 'md-visual-close').click();
  assert.equal(win.listeners.length, before, 'the listener of the large frame is gone');
});

test('model-written HTML becomes a document in one place only, a page that may load nothing', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(ext, 'manifest.json'), 'utf8'));
  assert.deepEqual(manifest.sandbox, { pages: ['visual-frame.html'] });
  const policy = manifest.content_security_policy;
  // the pages of the extension: scripts of the extension only, frames of the extension only
  assert.equal(policy.extension_pages, "script-src 'self'; object-src 'self'; frame-src 'self'");
  // the sandboxed page: no extension origin, nothing from the network, no form target, no other frame
  const parts = policy.sandbox.split(';').map((part) => part.trim());
  assert.equal(parts[0], 'sandbox allow-scripts allow-forms');
  for (const wanted of ["default-src 'none'", "connect-src 'none'", "form-action 'none'", "frame-src 'none'", "base-uri 'none'", "script-src 'self' 'unsafe-inline'"]) {
    assert.ok(parts.includes(wanted), wanted);
  }
  assert.equal(/https?:|\*/.test(policy.sandbox), false, 'no host may be loaded');
  assert.equal(/allow-same-origin|allow-popups|allow-top-navigation|allow-downloads|allow-modals/.test(policy.sandbox), false);
  // `srcdoc` is the sink, and it is used by the sandboxed page alone
  const users = fs.readdirSync(ext).filter((file) => /\.(js|html)$/.test(file)).filter((file) => /setAttribute\(\s*["']srcdoc["']|\.srcdoc\s*=|\ssrcdoc=/.test(fs.readFileSync(path.join(ext, file), 'utf8')));
  assert.deepEqual(users, ['visual-frame.js']);
  // the sandboxed page is not listed as something a web page may load
  assert.equal(manifest.web_accessible_resources, undefined);
  // and the frame page loads one script of the extension and nothing else
  const page = fs.readFileSync(path.join(ext, 'visual-frame.html'), 'utf8');
  assert.deepEqual(page.match(/<script[^>]*>/g), ['<script src="visual-frame.js">']);
});
