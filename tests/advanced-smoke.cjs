'use strict';
// --run explicitly launches a debug app in a unique QA profile; default is --list.
// UI events only: no fake IPC, authentication substitution or CDP download-policy override.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const crypto = require('node:crypto');
const project = path.resolve(__dirname, '..');
const fixtureRoot = path.join(__dirname, 'fixtures');

const plan = Object.freeze([
  { name: 'download success', fixture: '/download-small.txt', requiredEvidence: ['real UI completion', 'explicit saved path inside the QA directory', 'saved bytes match expected SHA-256'], state: 'fixture ready; native scenario not executed' },
  { name: 'download user cancellation', fixture: '/download-slow.txt', requiredEvidence: ['real app cancel control', 'native cancellation UI state', 'client disconnect', 'no completed destination file (retained partial permitted)'], state: '--run implements the real UI scenario; actual run required' },
  { name: 'download interrupted response', fixture: '/download-abort.txt', requiredEvidence: ['server aborted before Content-Length', 'native interruption/failure reason', 'UI must not show successful completion'], state: 'fixture ready; native scenario not executed' },
  { name: 'extension load/toggle/remove/popup', state: '--run implements unpacked demo installation, actual content marker/background storage, popup, disable/enable/remove; actual run required' },
  { name: 'AI connection', state: '--run checks disconnected login/status UI and explicit page context only; authentication and model responses are not tested' }
]);

function createDownloadFixtureServer(options = {}) {
  const small = fs.readFileSync(path.join(fixtureRoot, 'download-small.txt'));
  const index = fs.readFileSync(path.join(fixtureRoot, 'download-index.html'));
  const chunkSize = 32 * 1024;
  const streamBytes = options.streamBytes ?? 8 * 1024 * 1024;
  const intervalMs = options.intervalMs ?? 250;
  const abortAfterMs = options.abortAfterMs ?? 1000;
  assert(Number.isSafeInteger(streamBytes) && streamBytes >= 128 * 1024 && streamBytes <= 32 * 1024 * 1024, 'streamBytes must be 128 KiB..32 MiB');
  assert(Number.isSafeInteger(intervalMs) && intervalMs >= 10 && intervalMs <= 2000, 'intervalMs must be 10..2000');
  assert(Number.isSafeInteger(abortAfterMs) && abortAfterMs >= 100 && abortAfterMs <= 10000, 'abortAfterMs must be 100..10000');
  const seed = Buffer.from('Naru harmless deterministic streaming download fixture.\n', 'utf8');
  const chunk = Buffer.alloc(chunkSize);
  for (let offset = 0; offset < chunk.length; offset += seed.length) seed.copy(chunk, offset);
  const events = [];
  const transfers = new Map();
  let sequence = 0;
  let shuttingDown = false;
  function record(type, fields = {}) {
    const event = { at: new Date().toISOString(), type, ...fields };
    if (events.length < 10000) events.push(event);
    if (options.onEvent) options.onEvent(event);
  }
  const metadata = {
    small: { bytes: small.length, sha256: crypto.createHash('sha256').update(small).digest('hex'), filename: 'naru-qa-small.txt' },
    slow: { declaredBytes: streamBytes, chunkBytes: chunkSize, intervalMs, filename: 'naru-qa-slow.txt' },
    abort: { declaredBytes: streamBytes, sentBeforeAbort: chunkSize * 2, abortAfterMs, filename: 'naru-qa-abort.txt' },
    note: 'Server finish means bytes were handed to HTTP, not that the browser saved a file. Client disconnect alone does not prove user cancellation.'
  };
  const server = http.createServer((request, response) => {
    if (!['GET', 'HEAD'].includes(request.method)) { response.writeHead(405, { Allow: 'GET, HEAD' }).end(); return; }
    let pathname;
    try { pathname = decodeURIComponent(new URL(request.url, 'http://127.0.0.1').pathname); }
    catch { response.writeHead(400).end('Invalid URL'); return; }
    if (pathname === '/__qa/status') {
      const body = JSON.stringify({ metadata, transfers: [...transfers.values()], events }, null, 2);
      response.writeHead(200, { 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff' });
      response.end(request.method === 'HEAD' ? undefined : body); return;
    }
    if (pathname === '/context-page.html' || pathname === '/page-b.html') {
      const filename = pathname === '/context-page.html' ? 'context-page.html' : 'page-b.html';
      const body = fs.readFileSync(path.join(fixtureRoot, filename));
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
      response.end(request.method === 'HEAD' ? undefined : body); return;
    }
    if (pathname === '/' || pathname === '/download-index.html') {
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store', 'X-Content-Type-Options': 'nosniff' });
      response.end(request.method === 'HEAD' ? undefined : index); return;
    }
    // Fixed route mapping: no request path is ever passed to fs.readFile.
    const kind = ({ '/download-small.txt': 'small', '/download-slow.txt': 'slow', '/download-abort.txt': 'abort' })[pathname];
    if (!kind) { response.writeHead(404).end('Download fixture not found'); return; }
    const declaredBytes = kind === 'small' ? small.length : streamBytes;
    if (request.headers.range) {
      record('range-rejected', { kind, range: request.headers.range });
      response.writeHead(416, { 'Content-Range': `bytes */${declaredBytes}`, 'Cache-Control': 'no-store' }).end(); return;
    }
    if (transfers.size >= 1000) { response.writeHead(429).end('QA transfer limit reached'); return; }
    const transfer = { id: ++sequence, kind, method: request.method, declaredBytes, sentBytes: 0, state: 'started' };
    transfers.set(transfer.id, transfer);
    record('request-started', { ...transfer });
    let timer;
    response.on('error', error => record('response-error', { id: transfer.id, message: error.message }));
    response.once('finish', () => {
      if (timer) clearInterval(timer);
      transfer.state = request.method === 'HEAD' ? 'head-finished' : 'http-finished';
      record(transfer.state, { id: transfer.id, sentBytes: transfer.sentBytes });
    });
    response.once('close', () => {
      if (timer) clearInterval(timer);
      if (!response.writableFinished && transfer.state !== 'server-aborted') {
        transfer.state = shuttingDown ? 'server-shutdown' : 'client-disconnected';
        record(transfer.state, { id: transfer.id, sentBytes: transfer.sentBytes });
      }
    });
    response.writeHead(200, {
      'Content-Type': 'application/octet-stream',
      'Content-Disposition': `attachment; filename="${metadata[kind].filename}"`,
      'Content-Length': declaredBytes,
      'Cache-Control': 'no-store',
      'Accept-Ranges': 'none',
      'X-Content-Type-Options': 'nosniff',
      'X-Naru-QA-Transfer': String(transfer.id)
    });
    if (request.method === 'HEAD') { response.end(); return; }
    if (kind === 'small') { transfer.sentBytes = small.length; response.end(small); return; }
    response.flushHeaders();
    if (kind === 'abort') {
      response.write(chunk); response.write(chunk);
      transfer.sentBytes = chunkSize * 2;
      record('partial-body-sent', { id: transfer.id, sentBytes: transfer.sentBytes });
      timer = setTimeout(() => {
        transfer.state = 'server-aborted';
        record('server-aborted', { id: transfer.id, sentBytes: transfer.sentBytes, declaredBytes });
        response.destroy();
      }, abortAfterMs);
      return;
    }
    timer = setInterval(() => {
      if (response.destroyed || response.writableEnded || response.writableNeedDrain) return;
      const body = chunk.subarray(0, Math.min(chunkSize, declaredBytes - transfer.sentBytes));
      response.write(body); transfer.sentBytes += body.length;
      if (transfer.sentBytes === declaredBytes) { clearInterval(timer); response.end(); }
    }, intervalMs);
  });
  server.requestTimeout = 120000;
  server.headersTimeout = 15000;
  return {
    server, metadata, events, transfers,
    listen: async (port = 0) => {
      assert(Number.isSafeInteger(port) && port >= 0 && port <= 65535, 'Invalid loopback port');
      await new Promise((resolve, reject) => { server.once('error', reject); server.listen(port, '127.0.0.1', resolve); });
      return `http://127.0.0.1:${server.address().port}`;
    },
    close: async () => {
      shuttingDown = true;
      if (server.listening) await new Promise(resolve => { server.closeAllConnections(); server.close(resolve); });
    }
  };
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes('--run')) {
    await require('./helpers/advanced-runner.cjs').runAdvanced(args.filter(arg => arg !== '--run'), createDownloadFixtureServer);
    return;
  }
  if (args.length === 0 || args.includes('--list')) {
    console.log(JSON.stringify({ scope: 'fixture infrastructure only; no native tests have run', plan }, null, 2));
    return;
  }
  let port = 0;
  let serve = false;
  let outputProject = process.cwd();
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--serve-fixtures') serve = true;
    else if (args[i] === '--port' && args[i + 1]) port = Number(args[++i]);
    else if (args[i] === '--project' && args[i + 1]) outputProject = path.resolve(args[++i]);
    else throw new Error(`Unknown/incomplete argument: ${args[i]}`);
  }
  assert(serve, 'Use --serve-fixtures to start the loopback fixture server');
  const runId = `${new Date().toISOString().replace(/[:.]/g, '-')}-${process.pid}`;
  const artifacts = path.join(outputProject, 'artifacts', `advanced-fixtures-${runId}`);
  fs.mkdirSync(artifacts, { recursive: true });
  const fixture = createDownloadFixtureServer({ onEvent: event => fs.appendFileSync(path.join(artifacts, 'transfers.jsonl'), JSON.stringify(event) + '\n') });
  const origin = await fixture.listen(port);
  const manifest = { started: new Date().toISOString(), origin, metadata: fixture.metadata, plan, scope: 'fixture server only; native UI/download assertions not executed' };
  fs.writeFileSync(path.join(artifacts, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  console.log(`Loopback download fixtures: ${origin}/download-index.html`);
  console.log(`Expected small file SHA-256: ${fixture.metadata.small.sha256}`);
  console.log(`Transfer log: ${path.join(artifacts, 'transfers.jsonl')}`);
  console.log('No app was launched. Use the real app UI and a dedicated QA download folder. Ctrl+C stops this fixture server.');
  let stopping = false;
  const stop = async () => {
    if (stopping) return;
    stopping = true;
    try {
      await fixture.close();
      fs.writeFileSync(path.join(artifacts, 'server-result.json'), JSON.stringify({ finished: new Date().toISOString(), transfers: [...fixture.transfers.values()], nativeTestsExecuted: false }, null, 2) + '\n');
    } catch (error) { console.error(error.stack); process.exitCode = 1; }
  };
  process.once('SIGINT', stop);
  process.once('SIGTERM', stop);
}

if (require.main === module) main().catch(error => { console.error(error.stack); process.exitCode = 1; });
module.exports = { createDownloadFixtureServer, plan };
