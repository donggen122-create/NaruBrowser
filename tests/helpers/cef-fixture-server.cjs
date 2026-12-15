'use strict';

// Loopback HTTP fixture for the CEF agent live test (ported from tests/navigation-agent-live.cjs).
const http = require('node:http');
const { once } = require('node:events');

const START = '/fixture/start';
const REPLACEMENT = '/fixture/replacement';
const CALLBACK = '/auth/callback';
const POPUP = '/fixture/popup';
const REDIRECT_FINAL = '/fixture/navigate-final';

// variant -> [fixture scenario (NARU_TEST_AGENT_FIXTURE), destination route]
const CASES = {
  read: ['read', null],
  open: ['open', '/fixture/open'],
  navigate: ['navigate', '/fixture/navigate'],
  deny: ['deny', '/fixture/deny'],
  expire: ['expire', '/fixture/expire'],
  cancel: ['cancel_navigation', '/fixture/cancel-navigation'],
  close: ['cancel_navigation', '/fixture/cancel-navigation'],
  overlap: ['cancel_navigation', '/fixture/cancel-navigation'],
  stale: ['navigate', '/fixture/navigate'],
  redirect: ['navigate', '/fixture/navigate'],
  'blocked-redirect': ['navigate', '/fixture/navigate'],
  'http-error': ['navigate', '/fixture/navigate'],
  'network-error': ['navigate', '/fixture/navigate'],
  fragment: ['navigate_fragment', START + '#agent-fragment'],
  'same-url': ['navigate_same_url', START],
  'same-url-http-error': ['navigate_same_url', START],
};

const HOLD_VARIANTS = ['open', 'cancel', 'close', 'overlap'];

// `admitted` is called when the approved destination is requested; it must tell
// whether the durable journal already shows allow_once + tool_dispatch_started.
async function loopback(variant, route, admitted) {
  const hits = new Map();
  const log = [];
  const waiting = [];
  const admissions = [];
  const target = route?.split('#')[0];
  const hold = HOLD_VARIANTS.includes(variant);
  const body = name => '<!doctype html><meta charset="utf-8"><title>Naru fixture '
    + name + '</title><main id="agent-fragment"><h1>Fixture ' + name + '</h1></main>';
  const html = (response, name, status = 200) => response.writeHead(status, {
    'Content-Type': 'text/html; charset=utf-8',
    'Cache-Control': 'no-store',
    'Content-Security-Policy': "default-src 'none'",
    'X-Content-Type-Options': 'nosniff',
  }).end(body(name));
  const start = async server => {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    return 'http://127.0.0.1:' + server.address().port;
  };
  const count = (pathname, label) => {
    const next = (hits.get(pathname) || 0) + 1;
    hits.set(pathname, next);
    log.push({ at: Date.now(), server: label, path: pathname, count: next });
    return next;
  };
  let redirectServer, redirectOrigin;
  if (variant === 'redirect') {
    redirectServer = http.createServer((request, response) => {
      if (request.url !== REDIRECT_FINAL || request.method !== 'GET') return response.writeHead(404).end();
      hits.set(REDIRECT_FINAL, (hits.get(REDIRECT_FINAL) || 0) + 1);
      log.push({ at: Date.now(), server: 'redirect', path: REDIRECT_FINAL });
      html(response, 'redirect-final');
    });
    redirectOrigin = await start(redirectServer);
  }
  const server = http.createServer((request, response) => {
    if (request.method !== 'GET') return response.writeHead(405).end();
    const url = new URL(request.url, 'http://127.0.0.1');
    if (url.pathname === '/favicon.ico') return response.writeHead(404).end();
    if (![START, REPLACEMENT, CALLBACK, POPUP, target].includes(url.pathname)) return response.writeHead(404).end();
    const seen = count(url.pathname, 'main');
    if (url.pathname === CALLBACK) return response.writeHead(418).end();
    if (url.pathname === target && (target !== START || seen > 1)) {
      try { admissions.push(!!admitted()); } catch { admissions.push(false); }
      if (variant === 'redirect') return response.writeHead(302, { Location: redirectOrigin + REDIRECT_FINAL }).end();
      if (variant === 'blocked-redirect') return response.writeHead(302, { Location: CALLBACK + '?fixture=blocked' }).end();
      if (variant === 'network-error') return request.socket.destroy();
      if (hold) {
        waiting.push(response);
        return;
      }
      return html(response, 'destination', variant.endsWith('http-error') ? 404 : 200);
    }
    html(response, url.pathname === POPUP ? 'popup' : url.pathname === REPLACEMENT ? 'replacement' : 'start');
  });
  const origin = await start(server);
  return {
    origin, redirectOrigin, admissions, log,
    hits: name => hits.get(name) || 0,
    // Requests to the approved destination, not counting the initial START load.
    destinationCount: () => (target ? hits.get(target) || 0 : 0) - (target === START ? 1 : 0),
    release: () => {
      for (const response of waiting.splice(0)) {
        if (!response.destroyed) html(response, 'destination');
      }
    },
    close: async () => {
      await Promise.all([server, redirectServer].filter(Boolean).map(instance => {
        const stopped = new Promise(resolve => instance.close(resolve));
        instance.closeAllConnections();
        return stopped;
      }));
    },
  };
}

module.exports = { START, REPLACEMENT, CALLBACK, POPUP, REDIRECT_FINAL, CASES, HOLD_VARIANTS, loopback };
