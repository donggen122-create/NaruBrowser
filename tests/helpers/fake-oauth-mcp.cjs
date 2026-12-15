'use strict';

// A fake OAuth authorization server and a fake MCP server (Streamable HTTP)
// on one 127.0.0.1 origin, for the account-free MCP checks
// (docs/CEF_C13R_MCP_ASIDE.md "시험"). It follows the MCP authorization flow
// the client is specified to use (docs/ASIDE_MCP_CLIENT.md 3절): a 401 with a
// resource metadata pointer, protected-resource metadata, authorization
// server metadata, dynamic client registration, the authorization code grant
// with PKCE S256, and the refresh grant.
//
// It never asks for input: /authorize answers at once according to `mode`.
//   approve  redirect back with a code (the default)
//   deny     redirect back with error=access_denied
//   wait     show a page and never redirect (for the cancel checks)
const http = require('node:http');
const crypto = require('node:crypto');

const PROTOCOLS = ['2025-11-25', '2025-06-18', '2025-03-26', '2024-11-05'];
const TOOLS = [
  { name: 'echo', title: 'Echo', description: 'Returns the text it was given.',
    inputSchema: { type: 'object', properties: { text: { type: 'string' } }, required: ['text'] } },
  { name: 'add', title: 'Add', description: 'Adds two numbers.',
    inputSchema: { type: 'object', properties: { a: { type: 'number' }, b: { type: 'number' } }, required: ['a', 'b'] } },
];

const token = () => crypto.randomBytes(18).toString('base64url');

function readBody(request) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    request.on('data', chunk => {
      size += chunk.length;
      if (size > 1024 * 1024) { reject(new Error('body too large')); request.destroy(); return; }
      chunks.push(chunk);
    });
    request.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    request.on('error', reject);
  });
}

function json(response, status, body, headers = {}) {
  const text = JSON.stringify(body);
  response.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store', ...headers });
  response.end(text);
}

async function start({ mode = 'approve' } = {}) {
  const state = {
    mode,
    log: [],            // every request, in order: {kind, ...}
    clients: new Map(), // client_id -> registration body
    codes: new Map(),   // code -> {client_id, redirect_uri, challenge, scope, resource}
    access: new Set(),
    refresh: new Map(), // refresh token -> {client_id, scope}
    sessions: new Set(),
  };
  let origin = '';
  const issue = (client_id, scope) => {
    const access_token = 'at-' + token();
    const refresh_token = 'rt-' + token();
    state.access.add(access_token);
    state.refresh.set(refresh_token, { client_id, scope });
    return { access_token, token_type: 'Bearer', expires_in: 3600, refresh_token, scope };
  };

  const server = http.createServer(async (request, response) => {
    try {
      const url = new URL(request.url, origin);
      const route = request.method + ' ' + url.pathname;

      if (request.method === 'GET' && url.pathname.startsWith('/.well-known/oauth-protected-resource')) {
        state.log.push({ kind: 'resource-metadata', path: url.pathname });
        return json(response, 200, { resource: origin + '/mcp', authorization_servers: [origin],
          scopes_supported: ['mcp.read', 'offline_access'], bearer_methods_supported: ['header'] });
      }
      if (request.method === 'GET' && (url.pathname.startsWith('/.well-known/oauth-authorization-server')
        || url.pathname.startsWith('/.well-known/openid-configuration'))) {
        state.log.push({ kind: 'server-metadata', path: url.pathname });
        if (url.pathname.startsWith('/.well-known/openid-configuration')) return json(response, 404, { error: 'not_found' });
        return json(response, 200, {
          issuer: origin, authorization_endpoint: origin + '/authorize', token_endpoint: origin + '/token',
          registration_endpoint: origin + '/register', response_types_supported: ['code'],
          grant_types_supported: ['authorization_code', 'refresh_token'], code_challenge_methods_supported: ['S256'],
          token_endpoint_auth_methods_supported: ['none', 'client_secret_post'],
          scopes_supported: ['mcp.read', 'offline_access'], authorization_response_iss_parameter_supported: true,
        });
      }
      if (route === 'POST /register') {
        const body = JSON.parse(await readBody(request));
        const client_id = 'client-' + (state.clients.size + 1);
        state.clients.set(client_id, body);
        state.log.push({ kind: 'register', client_id, body });
        return json(response, 201, { ...body, client_id, client_id_issued_at: Math.floor(Date.now() / 1000),
          token_endpoint_auth_method: 'none' });
      }
      if (route === 'GET /authorize') {
        const q = Object.fromEntries(url.searchParams);
        state.log.push({ kind: 'authorize', query: q, mode: state.mode });
        const client = state.clients.get(q.client_id);
        const fine = client && Array.isArray(client.redirect_uris) && client.redirect_uris.includes(q.redirect_uri)
          && q.response_type === 'code' && q.code_challenge_method === 'S256' && q.code_challenge && q.state;
        if (!fine) { response.writeHead(400, { 'content-type': 'text/plain' }); return response.end('bad authorization request'); }
        if (state.mode === 'wait') {
          response.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
          return response.end('<!doctype html><title>Fake sign-in</title><p id="fake-auth">waiting</p>');
        }
        const back = new URL(q.redirect_uri);
        back.searchParams.set('state', q.state);
        back.searchParams.set('iss', origin);
        if (state.mode === 'deny') back.searchParams.set('error', 'access_denied');
        else {
          const code = 'code-' + token();
          state.codes.set(code, { client_id: q.client_id, redirect_uri: q.redirect_uri, challenge: q.code_challenge,
            scope: q.scope || '', resource: q.resource || '' });
          back.searchParams.set('code', code);
        }
        response.writeHead(302, { location: back.href, 'cache-control': 'no-store' });
        return response.end();
      }
      if (route === 'POST /token') {
        const form = Object.fromEntries(new URLSearchParams(await readBody(request)));
        state.log.push({ kind: 'token', grant: form.grant_type, has_verifier: !!form.code_verifier, resource: form.resource || null,
          client_id: form.client_id || null });
        if (form.grant_type === 'authorization_code') {
          const grant = state.codes.get(form.code);
          state.codes.delete(form.code);
          const challenge = form.code_verifier
            ? crypto.createHash('sha256').update(form.code_verifier).digest('base64url') : '';
          if (!grant || grant.client_id !== form.client_id || grant.redirect_uri !== form.redirect_uri || grant.challenge !== challenge) {
            return json(response, 400, { error: 'invalid_grant' });
          }
          return json(response, 200, issue(grant.client_id, grant.scope));
        }
        if (form.grant_type === 'refresh_token') {
          const grant = state.refresh.get(form.refresh_token);
          if (!grant) return json(response, 400, { error: 'invalid_grant' });
          state.refresh.delete(form.refresh_token);
          return json(response, 200, issue(grant.client_id, grant.scope));
        }
        return json(response, 400, { error: 'unsupported_grant_type' });
      }

      if (url.pathname === '/mcp') {
        const bearer = /^Bearer (.+)$/.exec(request.headers.authorization || '');
        if (!bearer || !state.access.has(bearer[1])) {
          state.log.push({ kind: 'mcp-unauthorized', method: request.method, had_token: !!bearer });
          response.writeHead(401, { 'content-type': 'application/json',
            'www-authenticate': 'Bearer resource_metadata="' + origin + '/.well-known/oauth-protected-resource/mcp"' });
          return response.end(JSON.stringify({ error: 'invalid_token' }));
        }
        if (request.method === 'GET') { response.writeHead(405, { allow: 'POST, DELETE' }); return response.end(); }
        if (request.method === 'DELETE') {
          state.sessions.delete(request.headers['mcp-session-id']);
          state.log.push({ kind: 'mcp-delete' });
          response.writeHead(200); return response.end();
        }
        if (request.method !== 'POST') { response.writeHead(405); return response.end(); }
        const message = JSON.parse(await readBody(request));
        state.log.push({ kind: 'mcp', method: message.method });
        if (message.id === undefined) { response.writeHead(202); return response.end(); }
        const reply = result => ({ jsonrpc: '2.0', id: message.id, result });
        if (message.method === 'initialize') {
          const asked = message.params && message.params.protocolVersion;
          const session = 'session-' + token();
          state.sessions.add(session);
          return json(response, 200, reply({ protocolVersion: PROTOCOLS.includes(asked) ? asked : PROTOCOLS[0],
            capabilities: { tools: {} }, serverInfo: { name: 'fake-oauth-mcp', version: '1.0.0' } }), { 'mcp-session-id': session });
        }
        if (message.method === 'tools/list') return json(response, 200, reply({ tools: TOOLS }));
        if (message.method === 'tools/call') {
          const a = (message.params && message.params.arguments) || {};
          const text = message.params.name === 'add' ? String(Number(a.a) + Number(a.b)) : String(a.text);
          return json(response, 200, reply({ content: [{ type: 'text', text }], isError: false }));
        }
        if (message.method === 'ping') return json(response, 200, reply({}));
        return json(response, 200, { jsonrpc: '2.0', id: message.id, error: { code: -32601, message: 'Method not found' } });
      }

      state.log.push({ kind: 'other', route });
      response.writeHead(404, { 'content-type': 'text/plain' });
      response.end('not found');
    } catch (error) {
      response.writeHead(500, { 'content-type': 'text/plain' });
      response.end(String(error && error.message));
    }
  });
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
  origin = 'http://127.0.0.1:' + server.address().port;
  return {
    origin,
    mcpUrl: origin + '/mcp',
    log: state.log,
    setMode(next) { state.mode = next; },
    // Makes every issued access token invalid; refresh tokens stay good.
    expireAccess() { state.access.clear(); },
    kinds: () => state.log.map(entry => entry.kind),
    close: () => new Promise(resolve => { server.closeAllConnections?.(); server.close(() => resolve()); }),
  };
}

module.exports = { start, TOOLS };

if (require.main === module) {
  // Self-test without a browser: the whole grant against this server.
  (async () => {
    const assert = require('node:assert/strict');
    const fake = await start();
    try {
      const unauth = await fetch(fake.mcpUrl, { method: 'POST', body: '{}' });
      assert.equal(unauth.status, 401);
      const pointer = /resource_metadata="([^"]+)"/.exec(unauth.headers.get('www-authenticate'))[1];
      const resource = await (await fetch(pointer)).json();
      const meta = await (await fetch(resource.authorization_servers[0] + '/.well-known/oauth-authorization-server')).json();
      const redirect = 'http://127.0.0.1:1/mcp/oauth/callback';
      const client = await (await fetch(meta.registration_endpoint, { method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ client_name: 'self-test', redirect_uris: [redirect] }) })).json();
      const verifier = token() + token();
      const challenge = crypto.createHash('sha256').update(verifier).digest('base64url');
      const authorize = new URL(meta.authorization_endpoint);
      for (const [k, v] of Object.entries({ response_type: 'code', client_id: client.client_id, redirect_uri: redirect, state: 's1',
        code_challenge: challenge, code_challenge_method: 'S256', scope: 'mcp.read offline_access', resource: resource.resource })) authorize.searchParams.set(k, v);
      const hop = await fetch(authorize, { redirect: 'manual' });
      assert.equal(hop.status, 302);
      const back = new URL(hop.headers.get('location'));
      assert.equal(back.searchParams.get('state'), 's1');
      const form = body => fetch(meta.token_endpoint, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded' },
        body: new URLSearchParams(body) });
      const bad = await form({ grant_type: 'authorization_code', code: back.searchParams.get('code'), redirect_uri: redirect,
        client_id: client.client_id, code_verifier: 'wrong' });
      assert.equal(bad.status, 400);
      const hop2 = await fetch(authorize, { redirect: 'manual' });
      const code = new URL(hop2.headers.get('location')).searchParams.get('code');
      const tokens = await (await form({ grant_type: 'authorization_code', code, redirect_uri: redirect, client_id: client.client_id,
        code_verifier: verifier })).json();
      const call = (bearer, message) => fetch(fake.mcpUrl, { method: 'POST', headers: { authorization: 'Bearer ' + bearer,
        'content-type': 'application/json' }, body: JSON.stringify(message) });
      const init = await call(tokens.access_token, { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-11-25' } });
      assert.equal((await init.json()).result.protocolVersion, '2025-11-25');
      const list = await (await call(tokens.access_token, { jsonrpc: '2.0', id: 2, method: 'tools/list' })).json();
      assert.deepEqual(list.result.tools.map(t => t.name), ['echo', 'add']);
      fake.expireAccess();
      assert.equal((await call(tokens.access_token, { jsonrpc: '2.0', id: 3, method: 'tools/list' })).status, 401);
      const fresh = await (await form({ grant_type: 'refresh_token', refresh_token: tokens.refresh_token, client_id: client.client_id })).json();
      assert.equal((await call(fresh.access_token, { jsonrpc: '2.0', id: 4, method: 'tools/list' })).status, 200);
      console.log('PASSED fake-oauth-mcp self-test');
    } finally { await fake.close(); }
  })().catch(error => { console.error(error); process.exitCode = 1; });
}
