'use strict';

// Test pages for tests/cef-repl/browser-live.cjs, served from 127.0.0.1 only.
const http = require('node:http');

const MAIN = `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>R3 Fixture</title>
<style>
  body { font: 14px sans-serif; margin: 8px; }
  .star::before { content: "\\2605  "; } .after::after { content: " (new)"; }
  #scroller { height: 60px; overflow: auto; border: 1px solid #888; }
  #covered-wrap { position: relative; width: 200px; height: 40px; }
  #overlay { position: absolute; left: 0; top: 0; width: 100%; height: 100%; background: rgba(0,0,0,.2); }
  .toggle input { position: absolute; opacity: 0; width: 0; height: 0; }
  .toggle span { display: inline-block; padding: 4px 8px; border: 1px solid #333; }
  .clickable { cursor: pointer; }
  #far { margin-top: 2000px; display: block; }
</style></head><body>
<header><nav aria-label="Primary"><a href="#home">Home</a> <a href="#docs" title="Documentation">Docs</a></nav></header>
<main>
  <h1>Fixture <em>page</em></h1>
  <p>Hello <b>bold</b> world. <a href="#more">More</a> text.</p>
  <p id="long"></p>
  <div><div><span>Nested</span> <span>inline</span></div></div>
  <button id="plain">Plain</button>
  <button id="off" disabled>Off</button>
  <button aria-label="Close dialog" id="close"><svg width="10" height="10"><title>x</title></svg></button>
  <div><span class="star" id="star">Rated</span> <span class="after">Item</span></div>
  <form id="form" onsubmit="return false">
    <label for="email">Email</label><input id="email" type="email" placeholder="you@example.com">
    <label>Password <input id="pw" type="password" value="hunter2"></label>
    <input id="search" type="search" aria-label="Search site" placeholder="Search">
    <textarea id="notes" aria-labelledby="notes-label"></textarea><span id="notes-label">Notes field</span>
    <input id="ro" value="fixed" readonly aria-label="Read only">
    <input id="num" type="number" aria-label="Count" value="3">
    <input id="date" type="date" aria-label="When">
    <select id="country" aria-label="Country"><option value="kr" selected>Korea</option><option value="jp">Japan</option><option value="us">United States</option></select>
    <label class="toggle"><input type="checkbox" id="agree"><span>I agree</span></label>
    <input type="checkbox" id="news" checked><label for="news">Newsletter</label>
    <input type="radio" name="plan" id="free" value="free"><label for="free">Free</label>
    <input type="radio" name="plan" id="pro" value="pro"><label for="pro">Pro</label>
    <div id="editor" contenteditable="true" aria-label="Editor">old text</div>
  </form>
  <ul id="list"><li>Alpha</li><li><a href="#beta" id="beta">Beta</a></li><li aria-label="Gamma item">Gamma</li></ul>
  <table><caption>Prices</caption><thead><tr><th>Item</th><th>Price</th></tr></thead>
    <tbody><tr><td>Milk</td><td>2</td></tr><tr><th scope="row">Bread</th><td>3</td></tr></tbody></table>
  <div id="hidden1" style="display:none"><button>Hidden button</button></div>
  <div id="hidden2" aria-hidden="true"><a href="#x">Aria hidden link</a></div>
  <div id="hidden3" style="visibility:hidden">Invisible <span style="visibility:visible"><button id="peek">Peek</button></span></div>
  <div id="scroller"><p>s1</p><p>s2</p><p>s3</p><p>s4</p><p>s5</p><button id="deep">Deep button</button></div>
  <div id="covered-wrap"><button id="covered">Covered</button><div id="overlay"></div></div>
  <button id="nopointer" style="pointer-events:none">No pointer</button>
  <div class="clickable" id="card">Card <span>body</span></div>
  <div role="listbox" aria-label="Fruits" aria-owns="owned-opt"><div role="option" aria-selected="true">Apple</div></div>
  <div id="owned-opt" role="option">Owned pear</div>
  <x-widget id="widget"></x-widget>
  <canvas id="cv" width="120" height="40"></canvas>
  <iframe id="child" src="/frame" title="Child frame" width="300" height="120"></iframe>
  <details id="det"><summary>More info</summary><p>Hidden details text</p></details>
  <button id="far">Far away</button>
</main>
<script>
  customElements.define('x-widget', class extends HTMLElement {
    constructor() {
      super();
      const root = this.attachShadow({ mode: 'open' });
      root.innerHTML = '<button id="sbtn">Shadow button</button><input aria-label="Shadow input">';
    }
  });
  window.pageSecret = 'main-world';
  window.log = [];
  document.getElementById('long').textContent = 'L'.repeat(260);
  for (const type of ['click', 'input', 'change', 'keydown']) {
    document.addEventListener(type, event => {
      const target = event.composedPath()[0];
      window.log.push({ type, id: target.id || target.localName, trusted: event.isTrusted, key: event.key, ctrl: event.ctrlKey, shift: event.shiftKey });
    }, true);
  }
</script></body></html>`;

const FRAME = `<!doctype html><html><head><meta charset="utf-8"><title>Frame doc</title></head><body style="margin:4px">
<button id="fbtn" onclick="window.fclicks=(window.fclicks||0)+1">Frame button</button>
<input id="finput" aria-label="Frame input">
</body></html>`;

function bigPage() {
  let rows = '';
  for (let i = 0; i < 1500; i++) rows += '<li><a href="#item-' + i + '">Item number ' + i + '</a> <span>described with some words ' + i + '</span></li>';
  return '<!doctype html><html><head><meta charset="utf-8"><title>Big</title></head><body><ul>' + rows + '</ul></body></html>';
}

const CSP = `<!doctype html><html><head><meta charset="utf-8"><title>Strict</title></head><body>
<button id="btn">Strict button</button><p id="p">Strict text</p></body></html>`;

function start() {
  return new Promise((resolve, reject) => {
    const hits = [];
    const server = http.createServer((request, response) => {
      const path = new URL(request.url, 'http://127.0.0.1').pathname;
      hits.push(path);
      const send = (body, headers = {}) => { response.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store', ...headers }); response.end(body); };
      if (path === '/main') send(MAIN);
      else if (path === '/frame') send(FRAME);
      else if (path === '/big') send(bigPage());
      else if (path === '/csp') send(CSP, { 'content-security-policy': "default-src 'none'; script-src 'none'" });
      else if (path === '/blank') send('<!doctype html><meta charset="utf-8"><title>blank</title>');
      else { response.writeHead(404); response.end('not found'); }
    });
    server.on('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const origin = 'http://127.0.0.1:' + server.address().port;
      resolve({ origin, hits, close: () => new Promise(done => { server.closeAllConnections(); server.close(done); }) });
    });
  });
}

module.exports = { start, MAIN, FRAME, CSP };
