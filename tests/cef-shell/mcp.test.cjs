'use strict';
// W3-C exercises the MCP tab through the settings document and its route lifecycle.
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');

const V = require('../../cef-host/extension/ai-view.js');

const SECRET = 'sk-SECRET-VALUE-123';
const AUTH_URL = 'https://auth.example.com/authorize?client_id=x&state=y';
const conn = (status = 'connect', over = {}) => ({ status, auth_status: 'not_required', message: null, authorization_url: null, ...over });
const httpS = (name, over = {}) => ({
  name, enabled: true, tools_cached: 3, refreshed_at_ms: 1794470000000,
  transport: { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type: 'auto', client_id: null, has_client_secret: false } },
  connection: conn('connected', { auth_status: 'authorized' }), ...over,
});
const stdioS = (name, over = {}) => ({
  name, enabled: true, tools_cached: 0, refreshed_at_ms: null,
  transport: { kind: 'stdio', command_line: 'npx -y @scope/srv', env_names: [] },
  connection: conn('connected'), ...over,
});
const mcp = (servers = [], over = {}) => ({ servers, error: null, ...over });
const withMcp = (m) => D.sampleAi({ mcp: m });

async function mount(t, { servers = [], ai = withMcp(mcp(servers)), reply, hash = '#plugins/mcp' } = {}) {
  const api = D.fakeApi((command) => reply ? reply(command, api) : { ok: true });
  const mounted = D.mountSettings({ hash, api });
  t.after(() => mounted.page.dispose());
  api.push(ai);
  // Await the same module the settings route imports, then verify the view was attached.
  await import('../../cef-host/extension/ai/mcp.js');
  assert.equal(mounted.win.location.hash, '#plugins/mcp');
  assert.equal(one(mounted.root, 'mcp-add').disabled, false);
  assert.equal(api.subscribers.size, 1);
  assert.deepEqual(api.commands, [{ type: 'ai_status' }]);
  api.commands.length = 0;
  return mounted;
}
const one = (root, role) => D.one(root, role);
const type = (el, value) => { el.value = value; return el.fire('input'); };
const rowOf = (root, name) => D.all(root, (e) => e.tagName === 'LI' && e.attributes['data-name'] === name)[0];
const inRow = (row, role) => D.byRole(row, role)[0];
const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise((resolve) => setImmediate(resolve)); };
const allAttrText = (root) => D.all(root, () => true).flatMap((el) => Object.values(el.attributes)).join('\n');
const visibleText = (root) => D.text(root) + '\n' + allAttrText(root);
function assertNoSecret(root, secret = SECRET) {
  for (const tree of [root, root.doc.body]) {
    assert.equal(visibleText(tree).includes(secret), false, 'secret in DOM text or attributes');
    assert.equal(D.all(tree, (el) => String(el.value).includes(secret)).length, 0, 'secret in DOM control values');
  }
}
const openGeneral = (root) => D.all(root, (el) => el.tagName === 'A' && el.getAttribute('data-page') === 'general')[0].click();
const menuActions = (row) => D.byRole(row, 'mcp-menu-item').map((e) => e.attributes['data-action']);
const menuLabels = (row) => D.byRole(row, 'mcp-menu-item').map((e) => e.textContent);
async function openMenu(root, name) { await inRow(rowOf(root, name), 'mcp-menu-button').click(); return rowOf(root, name); }
async function pick(root, name, action) {
  const row = await openMenu(root, name);
  const item = D.byRole(row, 'mcp-menu-item').find((e) => e.attributes['data-action'] === action);
  assert.ok(item, `menu item ${action}`);
  return item.click();
}
const toasts = (root) => D.byRole(root, 'mcp-toast-text').map((e) => e.textContent);
const cmds = (api) => api.commands.map((c) => c.type);
const push = (api, servers, revision) => api.push(withMcp(mcp(servers)), revision);

// ---- normalization -----------------------------------------------------------------------

test('normalizeAi gives safe mcp defaults when the host sends none', () => {
  for (const raw of [undefined, null, 'x', [], {}]) {
    assert.deepEqual(V.normalizeAi(raw === undefined ? {} : { mcp: raw }).mcp, { servers: [], error: '' });
  }
});

test('normalizeMcp keeps valid servers and drops malformed, duplicate or unknown-kind ones', () => {
  const m = V.normalizeMcp({
    servers: [
      httpS('a'), null, { name: '' }, { name: 'x' }, { name: 'u', transport: { kind: 'sse' } }, httpS('a'),
      { name: 'b', enabled: 'yes', transport: { kind: 'stdio', command_line: 7, env_names: ['A', 4] }, connection: { status: 'weird', auth_status: 5, message: '', authorization_url: 3 }, tools_cached: -1, refreshed_at_ms: 'x' },
      { name: 'c', enabled: true, transport: { kind: 'streamable-http', url: 'https://e.com/mcp', auth: { type: 'oauth9', client_id: '  ', has_client_secret: 1 } } },
    ],
    error: '파일 손상',
  });
  assert.deepEqual(m.servers.map((s) => s.name), ['a', 'b', 'c']);
  const b = m.servers[1];
  assert.deepEqual(b.transport, { kind: 'stdio', command_line: '', env_names: ['A'] });
  assert.equal(b.enabled, false);
  assert.deepEqual(b.connection, { status: 'connect', auth_status: 'not_required', message: null, authorization_url: null });
  assert.equal(b.tools_cached, 0); assert.equal(b.refreshed_at_ms, null);
  assert.deepEqual(m.servers[2].transport.auth, { type: 'auto', client_id: '  ', has_client_secret: false });
  assert.equal(m.error, '파일 손상');
});

// ---- rules (1.3, 3.13, 3.5) --------------------------------------------------------------

test('name rules: filtered while typing, at most 32, unique with _2, _3 within 32 characters', () => {
  assert.equal(V.filterMcpName('a b!가_c-1'), 'ab_c-1');
  assert.equal(V.filterMcpName('x'.repeat(40)).length, 32);
  assert.equal(V.mcpNameProblem(''), '이름을 입력해 주세요.');
  assert.equal(V.mcpNameProblem('ok_name-1'), '');
  assert.notEqual(V.mcpNameProblem('x'.repeat(33)), '');
  assert.notEqual(V.mcpNameProblem('a b'), '');
  assert.equal(V.uniqueMcpName('Granola', new Set()), 'Granola');
  assert.equal(V.uniqueMcpName('Granola', new Set(['Granola'])), 'Granola_2');
  assert.equal(V.uniqueMcpName('Granola', new Set(['Granola', 'Granola_2'])), 'Granola_3');
  const long = 'x'.repeat(32);
  const dup = V.uniqueMcpName(long, new Set([long]));
  assert.equal(dup.length, 32); assert.ok(dup.endsWith('_2'));
});

test('URL rule: https anywhere, http only for loopback hosts, no credentials', () => {
  for (const ok of ['https://example.com/mcp', 'http://localhost:3000/mcp', 'http://127.0.0.1:3845/mcp', 'http://127.9.8.7/x', 'http://app.localhost/x', 'http://[::1]:8080/x', 'http://0.0.0.0:1/x']) assert.equal(V.mcpUrlProblem(ok), '', ok);
  for (const bad of ['', 'example.com', 'http://example.com', 'http://localhost.evil.com', 'http://128.0.0.1/x', 'ftp://x.com', 'file:///c:/x', 'https://user:pw@example.com', 'https://', 'javascript:alert(1)']) assert.notEqual(V.mcpUrlProblem(bad), '', bad);
});

test('authorization URLs are opened only when https or loopback http', () => {
  for (const ok of [AUTH_URL, 'http://127.0.0.1:9000/authorize']) assert.equal(V.isSafeAuthUrl(ok), true, ok);
  for (const bad of ['', 'http://evil.example.com/a', 'javascript:alert(1)', 'data:text/html,x', 'file:///c:/a', 'https://a.example.com/ b', 'https://u:p@a.example.com/', null, 7]) assert.equal(V.isSafeAuthUrl(bad), false, String(bad));
});

test('command line parsing: quotes, escapes, one line, first token required', () => {
  assert.deepEqual(V.parseCommandLine(`npx -y '@scope/a b' "c d" e\\ f`).tokens, ['npx', '-y', '@scope/a b', 'c d', 'e f']);
  assert.deepEqual(V.parseCommandLine('x ""').tokens, ['x', '']);
  assert.notEqual(V.parseCommandLine('"" x').error, '', 'an empty executable is not a command');
  assert.notEqual(V.parseCommandLine('').error, '');
  assert.notEqual(V.parseCommandLine('   ').error, '');
  assert.notEqual(V.parseCommandLine('"unclosed').error, '');
  assert.notEqual(V.parseCommandLine('a\nb').error, '');
});

test('NAME=value lines: env and headers', () => {
  assert.deepEqual(V.parseNameValueLines('A=1\r\n\n B = x=y \nC=', 'env'), { error: '', values: { A: '1', B: 'x=y', C: '' } });
  assert.notEqual(V.parseNameValueLines('novalue', 'env').error, '');
  assert.notEqual(V.parseNameValueLines('=v', 'env').error, '');
  assert.notEqual(V.parseNameValueLines('A B=v', 'env').error, '');
  assert.equal(V.parseNameValueLines('Authorization=Bearer token', 'header').values.Authorization, 'Bearer token');
  const bad = V.parseNameValueLines('Bad Name=v', 'header');
  assert.match(bad.error, /헤더는 줄마다 NAME=value/);
  assert.notEqual(V.parseNameValueLines('X(y)=v', 'header').error, '');
});

// ---- section layout ----------------------------------------------------------------------

// Replaces "settings page has the MCP section, the info box, the add row and the three presets".
test('settings page has the MCP section, the add row and the three presets', async (t) => {
  const { doc, root, replaced } = await mount(t, { hash: '#mcp' });
  assert.deepEqual(replaced, ['#plugins/mcp']);
  const tabs = D.all(root, (e) => e.className === 'settings-tab' && e.getAttribute('aria-current') === 'page');
  assert.deepEqual(tabs.map((tab) => tab.textContent), ['MCP 서버']);
  const servers = doc.getElementById('settings-row-mcp-servers');
  const presets = doc.getElementById('settings-row-mcp-presets');
  assert.deepEqual(D.all(servers, (e) => e.tagName === 'H2').map((e) => e.textContent), ['서버']);
  assert.deepEqual(D.all(presets, (e) => e.tagName === 'H2').map((e) => e.textContent), ['프리셋']);
  assert.equal(D.byRole(servers, 'mcp-menu-button').length, 0);
  assert.equal(one(servers, 'mcp-add').textContent, '연결');
  assert.deepEqual(D.byRole(root, 'mcp-preset-name').map((e) => e.textContent), ['Granola', 'Figma', 'Blender']);
  assert.equal(one(root, 'mcp-form-dialog').hidden, true);
  assert.equal(one(root, 'mcp-tools-dialog').hidden, true);
  assert.equal(one(root, 'mcp-confirm').hidden, true);
});

test('state error is shown in place and list text is never HTML', async (t) => {
  const nasty = '<img src=x onerror=alert(1)>';
  const server = httpS(nasty, { connection: conn('unreachable', { message: SECRET }) });
  const { root, api } = await mount(t, {
    ai: withMcp(mcp([server], { error: SECRET })),
    reply: () => ({ ok: true, tools: [{ name: nasty, description: nasty }] }),
  });
  assert.equal(one(root, 'mcp-error').textContent, '서버 정보를 불러오지 못했습니다.');
  assert.equal(one(root, 'mcp-error').hidden, false);
  assert.equal(inRow(rowOf(root, nasty), 'mcp-name').textContent, nasty);
  await pick(root, nasty, 'tools');
  await one(root, 'mcp-tool-toggle').click();
  assert.equal(one(root, 'mcp-tool-name').textContent, nasty);
  assert.equal(one(root, 'mcp-tool-description').textContent, nasty);
  assertNoSecret(root);
  assert.equal(D.all(root, (e) => e.tagName === 'IMG').length, 0);
  push(api, [server], 2);
  assert.equal(one(root, 'mcp-error').hidden, true);
});

// ---- server row --------------------------------------------------------------------------

// Replaces "row: name, tool count with endpoint or message, enable switch; stdio has no status dot".
test('row: name and enable switch; stdio has no status dot', async (t) => {
  const { root } = await mount(t, { servers: [
    httpS('web'),
    httpS('bad', { enabled: false }),
    stdioS('local'),
    httpS('blank', { transport: { kind: 'streamable-http', url: '', auth: { type: 'none' } } }),
  ] });
  assert.equal(inRow(rowOf(root, 'web'), 'mcp-name').textContent, 'web');
  assert.equal(inRow(rowOf(root, 'web'), 'mcp-enable').getAttribute('aria-checked'), 'true');
  assert.equal(inRow(rowOf(root, 'web'), 'mcp-enable').attributes.role, 'switch');
  assert.equal(inRow(rowOf(root, 'bad'), 'mcp-enable').getAttribute('aria-checked'), 'false');
  assert.equal(inRow(rowOf(root, 'local'), 'mcp-enable').getAttribute('aria-label'), 'local 사용');
  assert.equal(inRow(rowOf(root, 'local'), 'mcp-status-dot').hidden, true);
  const row = await openMenu(root, 'blank');
  assert.equal(D.byRole(row, 'mcp-menu-item').find((e) => e.getAttribute('data-action') === 'test').disabled, true);
});

test('status dots and tooltips (4.2) for enabled http servers only', async (t) => {
  const cases = [
    [conn('connected', { auth_status: 'authorized' }), 'ok', '연결됨'],
    [conn('connected', { auth_status: 'required' }), 'warn', '연결됨 · 인증 필요'],
    [conn('unreachable'), 'bad', '연결할 수 없음'],
    [conn('invalid_server'), 'bad', '잘못된 서버'],
    [conn('connect'), null, null],
    [conn('connecting'), null, null],
    [conn('reconnect'), null, null],
  ];
  const servers = cases.map(([c], i) => httpS(`s${i}`, { connection: c }));
  servers.push(httpS('off', { enabled: false, connection: conn('unreachable') }));
  const { root } = await mount(t, { servers });
  cases.forEach(([, tone, label], i) => {
    const dot = inRow(rowOf(root, `s${i}`), 'mcp-status-dot');
    assert.equal(dot.hidden, tone === null, `s${i}`);
    if (tone) { assert.equal(dot.attributes['data-tone'], tone); assert.equal(dot.attributes.title, label); assert.equal(dot.attributes['aria-label'], label); }
  });
  assert.equal(inRow(rowOf(root, 'off'), 'mcp-status-dot').hidden, true);
});

// Replaces "connected server that still needs authentication explains it in the description".
test('connected server that still needs authentication shows an accessible warning and an authorize action', async (t) => {
  const { root } = await mount(t, { servers: [httpS('a', { connection: conn('connected', { auth_status: 'required' }) })] });
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-status-dot').getAttribute('aria-label'), '연결됨 · 인증 필요');
  assert.equal(menuLabels(await openMenu(root, 'a'))[0], '인증');
});

test('progress indicator shows while connecting', async (t) => {
  const { root } = await mount(t, { servers: [httpS('a', { connection: conn('connecting') }), httpS('b')] });
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-progress').hidden, false);
  assert.equal(inRow(rowOf(root, 'b'), 'mcp-progress').hidden, true);
});

test('enable switch sends ai_mcp_enable; a refusal shows a toast and the state wins again', async (t) => {
  let reply = { ok: false, error: SECRET };
  const { root, api } = await mount(t, {
    servers: [stdioS('a', { enabled: false })],
    reply: (cmd) => cmd.type === 'ai_mcp_enable' ? reply : { ok: true },
  });
  const toggle = inRow(rowOf(root, 'a'), 'mcp-enable');
  await toggle.click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_mcp_enable', name: 'a', enabled: true });
  assert.deepEqual(toasts(root), ['MCP 서버를 켜지 못했습니다.']);
  assertNoSecret(root);
  assert.equal(toggle.getAttribute('aria-checked'), 'false');
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-progress').hidden, true);
  reply = { ok: true, enabled: true };
  await toggle.click();
  assert.deepEqual(api.commands, [{ type: 'ai_mcp_enable', name: 'a', enabled: true }]);
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
});

// ---- menu --------------------------------------------------------------------------------

test('menu items follow the status exactly (6.2)', async (t) => {
  const http = (status, auth = 'authorized', type = 'auto', enabled = true) => httpS('s', { enabled, transport: { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type, client_id: null, has_client_secret: false } }, connection: conn(status, { auth_status: auth }) });
  const cases = [
    ['http connect', http('connect', 'required'), ['connect', 'test', 'tools', 'edit', 'delete']],
    ['http connecting', http('connecting', 'required'), ['cancel', 'test', 'tools', 'edit', 'delete']],
    ['http reconnect', http('reconnect', 'required'), ['reconnect', 'test', 'tools', 'edit', 'delete']],
    ['http unreachable', http('unreachable'), ['retry', 'test', 'tools', 'edit', 'delete']],
    ['http invalid', http('invalid_server'), ['test', 'tools', 'edit', 'delete']],
    ['http connected auto', http('connected'), ['test', 'tools', 'refresh', 'edit', 'disconnect', 'delete']],
    ['http connected none', http('connected', 'not_required', 'none'), ['test', 'tools', 'refresh', 'edit', 'delete']],
    ['http connected headers', http('connected', 'not_required', 'headers'), ['test', 'tools', 'refresh', 'edit', 'delete']],
    ['http connected needs auth', http('connected', 'required'), ['authorize', 'test', 'tools', 'refresh', 'edit', 'disconnect', 'delete']],
    ['http disabled connected', http('connected', 'authorized', 'auto', false), ['test', 'tools', 'edit', 'disconnect', 'delete']],
    ['stdio', stdioS('s'), ['test', 'tools', 'refresh', 'edit', 'delete']],
    ['stdio disabled', stdioS('s', { enabled: false }), ['test', 'tools', 'edit', 'delete']],
  ];
  for (const [label, server, expected] of cases) {
    const { root } = await mount(t, { servers: [server] });
    const row = await openMenu(root, 's');
    assert.deepEqual(menuActions(row), expected, label);
  }
  const { root } = await mount(t, { servers: [http('connect', 'required')] });
  assert.deepEqual(menuLabels(await openMenu(root, 's')), ['연결', '연결 테스트', '도구 보기', '편집', '삭제']);
  const labelsOf = async (server) => menuLabels(await openMenu((await mount(t, { servers: [server] })).root, 's'));
  assert.equal((await labelsOf(http('connecting')))[0], '취소');
  assert.equal((await labelsOf(http('reconnect')))[0], '다시 연결');
  assert.equal((await labelsOf(http('unreachable')))[0], '다시 시도');
  assert.equal((await labelsOf(http('connected', 'required')))[0], '인증');
  assert.deepEqual((await labelsOf(http('connected'))).slice(-2), ['연결 해제', '삭제']);
});

test('연결 테스트 is disabled without an endpoint', async (t) => {
  const { root } = await mount(t, { servers: [stdioS('s', { transport: { kind: 'stdio', command_line: '  ', env_names: [] } })] });
  const row = await openMenu(root, 's');
  assert.equal(D.byRole(row, 'mcp-menu-item').find((e) => e.attributes['data-action'] === 'test').disabled, true);
});

test('menu opens and closes: button toggles, outside click and Escape close it, one menu at a time', async (t) => {
  const { root, doc } = await mount(t, { servers: [stdioS('a'), stdioS('b')] });
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-menu').hidden, true);
  await openMenu(root, 'a');
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-menu').hidden, false);
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-menu-button').attributes['aria-expanded'], 'true');
  await openMenu(root, 'b');
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-menu').hidden, true);
  assert.equal(inRow(rowOf(root, 'b'), 'mcp-menu').hidden, false);
  await doc.fire('click', {});
  assert.equal(inRow(rowOf(root, 'b'), 'mcp-menu').hidden, true);
  await openMenu(root, 'a');
  await doc.fire('keydown', { key: 'Escape' });
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-menu').hidden, true);
  await inRow(rowOf(root, 'a'), 'mcp-menu-button').click();
  await inRow(rowOf(root, 'a'), 'mcp-menu-button').click();
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-menu').hidden, true);
});

test('연결 테스트 fetches the saved server and tests it; result toasts', async (t) => {
  const server = { enabled: true, transport: { kind: 'stdio', command_line: 'node s.js', env: { K: SECRET } } };
  let ok = true;
  const { root, api } = await mount(t, {
    servers: [stdioS('a')],
    reply: (cmd) => (cmd.type === 'ai_mcp_server_get' ? { ok: true, server } : { ok, error: SECRET }),
  });
  await pick(root, 'a', 'test');
  assert.deepEqual(api.commands, [{ type: 'ai_mcp_server_get', name: 'a' }, { type: 'ai_mcp_test', name: 'a', server }]);
  assert.deepEqual(toasts(root), ['a에 연결되었습니다.']);
  ok = false;
  await pick(root, 'a', 'test');
  assert.equal(toasts(root).at(-1), 'a에 연결하지 못했습니다.');
  assert.equal(inRow(rowOf(root, 'a'), 'mcp-progress').hidden, true);
  assertNoSecret(root);
});

test('연결 테스트 shows a toast when the saved server cannot be read', async (t) => {
  const { root, api } = await mount(t, { servers: [stdioS('a')], reply: () => ({ ok: false, error: SECRET }) });
  await pick(root, 'a', 'test');
  assert.deepEqual(cmds(api), ['ai_mcp_server_get']);
  assert.deepEqual(toasts(root), ['서버 정보를 불러오지 못했습니다.']);
  assertNoSecret(root);
});

test('도구 새로고침 sends ai_mcp_refresh; failure toast', async (t) => {
  const { root, api } = await mount(t, { servers: [stdioS('a')], reply: (cmd) => (cmd.type === 'ai_mcp_refresh' ? { ok: false } : { ok: true }) });
  await pick(root, 'a', 'refresh');
  assert.deepEqual(api.commands.pop(), { type: 'ai_mcp_refresh', name: 'a' });
  assert.deepEqual(toasts(root), ['a 도구를 새로 고치지 못했습니다.']);
});

// ---- delete / disconnect -----------------------------------------------------------------

test('삭제 and 연결 해제 confirm first, then both call ai_mcp_delete', async (t) => {
  const { root, api, doc } = await mount(t, { servers: [stdioS('a'), httpS('b')] });
  await pick(root, 'a', 'delete');
  assert.equal(one(root, 'mcp-confirm').hidden, false);
  assert.equal(one(root, 'mcp-confirm-title').textContent, 'a · 삭제');
  assert.match(one(root, 'mcp-confirm-text').textContent, /새 브라우저 세션부터/);
  assert.equal(one(root, 'mcp-confirm-yes').textContent, '삭제');
  assert.equal(doc.activeElement, one(root, 'mcp-confirm-cancel'));
  assert.equal(api.commands.length, 0);
  await one(root, 'mcp-confirm-cancel').click();
  assert.equal(one(root, 'mcp-confirm').hidden, true);
  assert.equal(api.commands.length, 0);
  await pick(root, 'a', 'delete');
  await one(root, 'mcp-confirm-yes').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_mcp_delete', name: 'a' });
  assert.equal(one(root, 'mcp-confirm').hidden, true);
  await pick(root, 'b', 'disconnect');
  assert.equal(one(root, 'mcp-confirm-title').textContent, 'b · 연결 해제');
  assert.equal(one(root, 'mcp-confirm-yes').textContent, '연결 해제');
  assert.equal(api.commands.length, 0);
  await one(root, 'mcp-confirm-yes').click();
  assert.deepEqual(api.commands.pop(), { type: 'ai_mcp_delete', name: 'b' });
});

test('delete failures and credential warnings are toasts', async (t) => {
  let reply = { ok: false, error: SECRET };
  const { root } = await mount(t, { servers: [stdioS('a')], reply: (cmd) => (cmd.type === 'ai_mcp_delete' ? reply : { ok: true }) });
  await pick(root, 'a', 'delete'); await one(root, 'mcp-confirm-yes').click();
  assert.deepEqual(toasts(root), ['MCP 서버를 지우지 못했습니다.']);
  assertNoSecret(root);
  reply = { ok: true, credential_error: '서버는 삭제했지만 OAuth 인증 정보를 지우지 못했습니다.' };
  await pick(root, 'a', 'delete'); await one(root, 'mcp-confirm-yes').click();
  assert.equal(toasts(root).at(-1), '서버는 삭제했지만 OAuth 인증 정보를 지우지 못했습니다.');
});

// ---- create dialog -----------------------------------------------------------------------

const openCreate = (root) => one(root, 'mcp-add').click();
const save = (root) => one(root, 'mcp-form-save');
const mapNames = (root, role) => D.byRole(root, `${role}-name`);
const mapValues = (root, role) => D.byRole(root, `${role}-value`);
const mapButton = (root, role, label) => D.all(one(root, role), (e) => e.getAttribute('aria-label') === label)[0];
async function typeMapRow(root, role, name, value, index = 0) {
  await type(mapNames(root, role)[index], name);
  await type(mapValues(root, role)[index], value);
}

test('create dialog: HTTP is the default, with the settings labels and placeholders', async (t) => {
  const { root } = await mount(t);
  await openCreate(root);
  assert.equal(one(root, 'mcp-form-dialog').hidden, false);
  assert.equal(one(root, 'mcp-form-title').textContent, 'MCP 서버 추가');
  assert.equal(save(root).textContent, '저장');
  assert.equal(one(root, 'mcp-form-kind').value, 'streamable-http');
  assert.deepEqual(one(root, 'mcp-form-kind').children.map((o) => o.textContent), ['Streamable HTTP', '로컬 stdio']);
  assert.equal(one(root, 'mcp-form-name').attributes.placeholder, '예: Granola');
  assert.equal(one(root, 'mcp-form-name').attributes.maxlength, '32');
  assert.equal(one(root, 'mcp-form-url').attributes.placeholder, 'https://mcp.example.com/mcp');
  assert.equal(one(root, 'mcp-form-command').attributes.placeholder, 'npx -y @example/mcp-server');
  assert.deepEqual(one(root, 'mcp-form-auth').children.map((o) => o.textContent), ['자동 (기본)', '인증 없음', '요청 헤더']);
  assert.equal(one(root, 'mcp-form-auth').value, 'auto');
  assert.equal(one(root, 'mcp-form-http').hidden, false);
  assert.equal(one(root, 'mcp-form-stdio').hidden, true);
  assert.equal(one(root, 'mcp-form-headers-field').hidden, true);
  assert.equal(one(root, 'mcp-form-advanced-field').hidden, false);
  assert.equal(one(root, 'mcp-form-advanced').hidden, true, '고급 설정 starts collapsed');
  assert.equal(save(root).disabled, true);
});

test('create dialog: name is filtered as typed, switching transport keeps only the name', async (t) => {
  const { root } = await mount(t);
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), '내 서버 a-b_c!1');
  assert.equal(one(root, 'mcp-form-name').value, 'a-b_c1');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await type(one(root, 'mcp-form-client-id'), 'cid');
  one(root, 'mcp-form-kind').value = 'stdio';
  await one(root, 'mcp-form-kind').fire('change');
  assert.equal(one(root, 'mcp-form-name').value, 'a-b_c1');
  assert.equal(one(root, 'mcp-form-stdio').hidden, false);
  assert.equal(one(root, 'mcp-form-http').hidden, true);
  assert.equal(one(root, 'mcp-form-url').value, '');
  assert.equal(one(root, 'mcp-form-client-id').value, '');
  await type(one(root, 'mcp-form-command'), 'node x');
  await typeMapRow(root, 'mcp-form-env', 'A', SECRET);
  const envValue = one(root, 'mcp-form-env-value');
  one(root, 'mcp-form-kind').value = 'streamable-http';
  await one(root, 'mcp-form-kind').fire('change');
  assert.equal(one(root, 'mcp-form-command').value, '');
  assert.equal(envValue.value, '');
  assert.equal(one(root, 'mcp-form-env-name').value, '');
  assert.equal(one(root, 'mcp-form-env-value').value, '');
  assert.equal(one(root, 'mcp-form-name').value, 'a-b_c1');
});

test('create dialog: stdio payload is one command line and environment variable rows', async (t) => {
  const { root, api } = await mount(t, { servers: [stdioS('files')] });
  await openCreate(root);
  one(root, 'mcp-form-kind').value = 'stdio';
  await one(root, 'mcp-form-kind').fire('change');
  assert.match(one(root, 'mcp-form-stdio-warning').textContent, /나루와 같은 권한/);
  await type(one(root, 'mcp-form-name'), 'files');
  await type(one(root, 'mcp-form-command'), '  npx -y @scope/server --root "D:\\a b"  ');
  await typeMapRow(root, 'mcp-form-env', 'API_KEY', SECRET);
  const submittedValue = one(root, 'mcp-form-env-value');
  await mapButton(root, 'mcp-form-env', '환경 변수 추가').click();
  await typeMapRow(root, 'mcp-form-env', 'REGION', 'us', 1);
  assert.equal(save(root).disabled, false);
  await save(root).click();
  assert.deepEqual(api.commands.shift(), {
    type: 'ai_mcp_save', name: 'files_2',
    server: { enabled: true, transport: { kind: 'stdio', command_line: 'npx -y @scope/server --root "D:\\a b"', env: { API_KEY: SECRET, REGION: 'us' } } },
  });
  assert.equal(api.commands.length, 0, 'a stdio server is checked by the save itself; no connect');
  assert.equal(one(root, 'mcp-form-dialog').hidden, true);
  assert.equal(submittedValue.value, '', 'the submitted control is wiped after closing');
  assertNoSecret(root);
});

// The OAuth payload case keeps its original name and asserts save-only behavior.
test('create dialog: http none, headers and auto payloads (Client ID and Secret from the advanced section)', async (t) => {
  const { root, api, win } = await mount(t);
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'n1');
  await type(one(root, 'mcp-form-url'), ' http://127.0.0.1:3845/mcp ');
  one(root, 'mcp-form-auth').value = 'none';
  await one(root, 'mcp-form-auth').fire('change');
  assert.equal(one(root, 'mcp-form-advanced-field').hidden, true);
  await save(root).click();
  assert.deepEqual(api.commands.shift(), { type: 'ai_mcp_save', name: 'n1', server: { enabled: true, transport: { kind: 'streamable-http', url: 'http://127.0.0.1:3845/mcp', auth: { type: 'none' } } } });
  assert.equal(api.commands.length, 0, 'no OAuth, no connect');

  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'n2');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  one(root, 'mcp-form-auth').value = 'headers';
  await one(root, 'mcp-form-auth').fire('change');
  assert.equal(one(root, 'mcp-form-headers-field').hidden, false);
  assert.equal(one(root, 'mcp-form-advanced-field').hidden, true);
  await typeMapRow(root, 'mcp-form-headers', 'Authorization', `Bearer ${SECRET}`);
  await mapButton(root, 'mcp-form-headers', '요청 헤더 추가').click();
  await typeMapRow(root, 'mcp-form-headers', 'X-Org', '7', 1);
  await save(root).click();
  assert.deepEqual(api.commands.shift(), { type: 'ai_mcp_save', name: 'n2', server: { enabled: true, transport: { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type: 'headers', headers: { Authorization: `Bearer ${SECRET}`, 'X-Org': '7' } } } } });
  assert.equal(api.commands.length, 0);

  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'n3');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await one(root, 'mcp-form-advanced-toggle').click();
  assert.equal(one(root, 'mcp-form-advanced').hidden, false);
  assert.equal(one(root, 'mcp-form-client-secret').attributes.type, 'password');
  assert.equal(one(root, 'mcp-form-client-secret').attributes.placeholder, '');
  await type(one(root, 'mcp-form-client-id'), ' my-client ');
  await type(one(root, 'mcp-form-client-secret'), SECRET);
  await save(root).click();
  assert.deepEqual(api.commands.shift(), { type: 'ai_mcp_save', name: 'n3', server: { enabled: true, transport: { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type: 'auto', client_id: 'my-client' } } }, client_secret: SECRET });
  assert.deepEqual(cmds(api), [], 'saving an OAuth server sends only the save command');
  assert.deepEqual(win.opened, []);
  assert.equal(one(root, 'mcp-form-client-secret').value, '');
  assertNoSecret(root);
});

test('create dialog: a duplicate name becomes name_2', async (t) => {
  const { root, api } = await mount(t, { servers: [stdioS('Granola')], reply: () => ({ ok: true, connection: conn('connected') }) });
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'Granola');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await save(root).click();
  assert.equal(api.commands[0].name, 'Granola_2');
});

test('validation: name, command, env rows, URL and header rows keep the save button disabled with a reason', async (t) => {
  const { root, api } = await mount(t);
  await openCreate(root);
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  assert.equal(save(root).disabled, true, 'name missing');
  assert.match(one(root, 'mcp-form-problem').textContent, /이름/);
  await type(one(root, 'mcp-form-name'), 'x');
  assert.equal(save(root).disabled, false);
  for (const bad of ['', 'http://example.com/mcp', 'ftp://x', 'example.com', 'https://u:p@example.com']) {
    await type(one(root, 'mcp-form-url'), bad);
    assert.equal(save(root).disabled, true, bad);
  }
  assert.match(one(root, 'mcp-form-problem').textContent, /주소/);
  for (const ok of ['https://example.com/mcp', 'http://localhost:8080/mcp', 'http://127.0.0.1:9/x']) {
    await type(one(root, 'mcp-form-url'), ok);
    assert.equal(save(root).disabled, false, ok);
  }
  one(root, 'mcp-form-auth').value = 'headers';
  await one(root, 'mcp-form-auth').fire('change');
  await typeMapRow(root, 'mcp-form-headers', '', 'v');
  assert.equal(save(root).disabled, true);
  assert.equal(one(root, 'mcp-form-problem').textContent, '헤더는 줄마다 NAME=value 한 개씩 써 주세요.');
  await type(one(root, 'mcp-form-headers-name'), 'Bad Name');
  assert.equal(save(root).disabled, true);
  await type(one(root, 'mcp-form-headers-name'), 'X-Api-Key');
  assert.equal(save(root).disabled, false);
  one(root, 'mcp-form-kind').value = 'stdio';
  await one(root, 'mcp-form-kind').fire('change');
  assert.equal(save(root).disabled, true, 'blank command');
  await type(one(root, 'mcp-form-command'), '"unclosed');
  assert.equal(save(root).disabled, true);
  await type(one(root, 'mcp-form-command'), 'node');
  assert.equal(save(root).disabled, false);
  await typeMapRow(root, 'mcp-form-env', '', '1');
  assert.equal(save(root).disabled, true);
  assert.match(one(root, 'mcp-form-problem').textContent, /NAME=value/);
  await type(one(root, 'mcp-form-env-name'), 'A');
  assert.equal(save(root).disabled, false);
  await type(one(root, 'mcp-form-env-name'), 'A=B');
  assert.equal(save(root).disabled, true);
  assert.equal(one(root, 'mcp-form-problem').textContent, '이름에 =을 넣을 수 없습니다.');
  await type(one(root, 'mcp-form-env-name'), 'A');
  assert.equal(save(root).disabled, false);
  await type(one(root, 'mcp-form-command'), ' ');
  await save(root).click();
  assert.equal(api.commands.length, 0, 'nothing invalid is sent');
});

test('a refused save keeps the dialog open with the error and wipes the client secret', async (t) => {
  const { root, api } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_save' ? { ok: false, error: SECRET } : { ok: true }) });
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'x');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await one(root, 'mcp-form-advanced-toggle').click();
  await type(one(root, 'mcp-form-client-secret'), SECRET);
  await save(root).click();
  assert.equal(api.commands.length, 1);
  assert.equal(one(root, 'mcp-form-dialog').hidden, false);
  assert.equal(one(root, 'mcp-form-error').textContent, 'MCP 서버를 저장하거나 연결하지 못했습니다.');
  assert.equal(one(root, 'mcp-form-client-secret').value, '');
  assertNoSecret(root);
  api.commands.length = 0;
  await save(root).click();
  assert.equal(api.commands.length, 1, 'the user can try again');
});

test('save with no error text falls back to the default message; credential warnings become toasts', async (t) => {
  let reply = { ok: false };
  const { root } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_save' ? reply : { ok: true, connection: conn('connected') }) });
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'x');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await save(root).click();
  assert.equal(one(root, 'mcp-form-error').textContent, 'MCP 서버를 저장하거나 연결하지 못했습니다.');
  reply = { ok: true, credential_error: SECRET };
  await save(root).click();
  assert.equal(one(root, 'mcp-form-dialog').hidden, true);
  assert.equal(toasts(root)[0], 'MCP 서버를 저장하거나 연결하지 못했습니다.');
  assertNoSecret(root);
});

test('cancel and Escape close the dialog without sending anything', async (t) => {
  const { root, api, doc } = await mount(t);
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'x');
  await one(root, 'mcp-form-cancel').click();
  assert.equal(one(root, 'mcp-form-dialog').hidden, true);
  await openCreate(root);
  assert.equal(one(root, 'mcp-form-name').value, '', 'a fresh dialog is empty');
  await doc.fire('keydown', { key: 'Escape' });
  assert.equal(one(root, 'mcp-form-dialog').hidden, true);
  assert.equal(api.commands.length, 0);
});

// ---- edit dialog -------------------------------------------------------------------------

const httpFull = (auth) => ({ enabled: true, transport: { kind: 'streamable-http', url: 'https://example.com/mcp', auth } });

// Replaces "edit dialog loads the values with ai_mcp_server_get (Env and Headers shown), secret is never shown".
test('edit dialog loads server details and shows only stored environment and header names', async (t) => {
  const stdioFull = { enabled: true, transport: { kind: 'stdio', command_line: 'node a.js --v', env: { TOKEN: SECRET, REGION: 'saved-region-value' } } };
  const { root, api } = await mount(t, { servers: [stdioS('a'), httpS('h')], reply: (cmd) => (cmd.type === 'ai_mcp_server_get' ? { ok: true, server: cmd.name === 'a' ? stdioFull : httpFull({ type: 'headers', headers: { Authorization: `Bearer ${SECRET}` } }) } : { ok: true }) });
  await pick(root, 'a', 'edit');
  assert.deepEqual(api.commands.shift(), { type: 'ai_mcp_server_get', name: 'a' });
  assert.equal(one(root, 'mcp-form-title').textContent, 'MCP 서버 편집');
  assert.equal(save(root).textContent, '저장');
  assert.equal(one(root, 'mcp-form-kind').value, 'stdio');
  assert.equal(one(root, 'mcp-form-name').value, 'a');
  assert.equal(one(root, 'mcp-form-command').value, 'node a.js --v');
  assert.deepEqual(mapNames(root, 'mcp-form-env').map((e) => e.value), ['TOKEN', 'REGION']);
  assert.deepEqual(mapValues(root, 'mcp-form-env').map((e) => e.value), ['', '']);
  assert.equal(one(root, 'mcp-form-loading').hidden, true);
  assert.equal(save(root).disabled, false);
  assertNoSecret(root);
  assertNoSecret(root, 'saved-region-value');
  await one(root, 'mcp-form-cancel').click();
  assert.equal(one(root, 'mcp-form-env-name').value, '');
  assert.equal(one(root, 'mcp-form-env-value').value, '');

  await pick(root, 'h', 'edit');
  assert.deepEqual(api.commands, [{ type: 'ai_mcp_server_get', name: 'h' }]);
  assert.equal(one(root, 'mcp-form-kind').value, 'streamable-http');
  assert.equal(one(root, 'mcp-form-auth').value, 'headers');
  assert.equal(one(root, 'mcp-form-headers-name').value, 'Authorization');
  assert.equal(one(root, 'mcp-form-headers-value').value, '');
  assert.equal(one(root, 'mcp-form-headers-field').hidden, false);
  assertNoSecret(root);
});

test('edit dialog: saving sends previous_name, keeps enabled, and a blank client secret is omitted', async (t) => {
  const full = httpFull({ type: 'auto', client_id: 'cid' });
  const { root, api } = await mount(t, {
    servers: [httpS('h', { enabled: false, transport: {
      ...full.transport, auth: { ...full.transport.auth, has_client_secret: true },
    } })],
    reply: (cmd) => cmd.type === 'ai_mcp_server_get' ? { ok: true, server: { ...full, enabled: false } } : { ok: true },
  });
  await pick(root, 'h', 'edit');
  api.commands.length = 0;
  assert.equal(one(root, 'mcp-form-client-id').value, 'cid');
  assert.equal(one(root, 'mcp-form-advanced').hidden, false, 'a stored Client ID opens the advanced section');
  assert.equal(one(root, 'mcp-form-client-secret').attributes.placeholder, '비워 두면 기존 값을 유지합니다');
  assert.equal(one(root, 'mcp-form-client-secret').value, '');
  await type(one(root, 'mcp-form-name'), 'h2');
  assert.equal(one(root, 'mcp-form-client-secret').getAttribute('placeholder'), '');
  await save(root).click();
  assert.deepEqual(api.commands.shift(), { type: 'ai_mcp_save', name: 'h2', previous_name: 'h', server: { enabled: false, transport: { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type: 'auto', client_id: 'cid' } } } });
  assert.equal(api.commands.length, 0, 'a disabled server is not connected after saving');
});

// Replaces "edit dialog: an enabled OAuth server connects after saving; the current name does not collide with itself".
test('edit dialog: an enabled OAuth server saves once under its current name', async (t) => {
  const { root, api, win } = await mount(t, {
    servers: [httpS('h'), stdioS('o')],
    reply: (cmd) => cmd.type === 'ai_mcp_server_get' ? { ok: true, server: httpFull({ type: 'auto' }) } : { ok: true },
  });
  await pick(root, 'h', 'edit');
  api.commands.length = 0;
  await type(one(root, 'mcp-form-url'), 'https://example.com/other');
  await save(root).click();
  assert.deepEqual(api.commands, [{
    type: 'ai_mcp_save', name: 'h', previous_name: 'h',
    server: { enabled: true, transport: { kind: 'streamable-http', url: 'https://example.com/other', auth: { type: 'auto' } } },
  }]);
  assert.deepEqual(win.opened, []);
});

test('edit dialog: a failed load closes it with a toast; the transport can be switched (form is cleared)', async (t) => {
  const { root } = await mount(t, { servers: [stdioS('a')], reply: () => ({ ok: false, error: SECRET }) });
  await pick(root, 'a', 'edit');
  assert.equal(one(root, 'mcp-form-dialog').hidden, true);
  assert.deepEqual(toasts(root), ['서버 정보를 불러오지 못했습니다.']);
  assertNoSecret(root);
  await openCreate(root);
  one(root, 'mcp-form-kind').value = 'stdio';
  await one(root, 'mcp-form-kind').fire('change');
  assert.equal(one(root, 'mcp-form-stdio').hidden, false);
  assert.equal(one(root, 'mcp-form-command').value, '');
  assert.equal(one(root, 'mcp-form-env-value').value, '');
});

test('edit dialog is disabled while its values load', async (t) => {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  const { root } = await mount(t, {
    servers: [stdioS('a')],
    async reply(cmd) {
      if (cmd.type !== 'ai_mcp_server_get') return { ok: true };
      await gate;
      return { ok: true, server: { enabled: true, transport: { kind: 'stdio', command_line: 'x', env: {} } } };
    },
  });
  const pending = pick(root, 'a', 'edit');
  await flush();
  assert.equal(one(root, 'mcp-form-loading').hidden, false);
  assert.equal(save(root).disabled, true);
  assert.equal(one(root, 'mcp-form-name').disabled, true);
  release();
  await pending;
  assert.equal(one(root, 'mcp-form-loading').hidden, true);
  assert.equal(one(root, 'mcp-form-name').disabled, false);
  assert.equal(one(root, 'mcp-form-command').value, 'x');
});

// ---- OAuth popup flow --------------------------------------------------------------------

const connecting = (over = {}) => ({ ok: true, connection: conn('connecting', { authorization_url: AUTH_URL, ...over }) });
const oauthServer = (name = 'Acme') => httpS(name, { connection: conn('connect', { auth_status: 'required' }) });

// Replaces "OAuth: save, connect, open the popup with the exact features, show progress".
test('OAuth: save, explicitly connect, open the popup with the exact features, show progress', async (t) => {
  const { root, api, win } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await openCreate(root);
  await type(one(root, 'mcp-form-name'), 'Acme');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await save(root).click();
  assert.deepEqual(cmds(api), ['ai_mcp_save']);
  assert.deepEqual(win.opened, []);
  push(api, [oauthServer()], 2);
  await pick(root, 'Acme', 'connect');
  assert.deepEqual(api.commands[1], { type: 'ai_mcp_connect', name: 'Acme' });
  assert.deepEqual(cmds(api), ['ai_mcp_save', 'ai_mcp_connect']);
  assert.deepEqual(win.opened, [{ url: AUTH_URL, target: '_blank', features: 'popup,width=720,height=800' }]);
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }), tools_cached: 0 })], 3);
  assert.equal(inRow(rowOf(root, 'Acme'), 'mcp-progress').hidden, false);
  assert.equal(win.timers.length > 0, true, 'the popup is watched');
});

test('OAuth: the popup is closed without connecting -> ai_mcp_cancel (once)', async (t) => {
  const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_cancel' ? { ok: true, connection: conn('connect') } : cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await pick(root, 'Acme', 'connect');
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 2);
  api.commands.length = 0;
  win.runTimers(); await flush();
  assert.equal(api.commands.length, 0, 'popup still open: only watching');
  win.popups[0].closed = true;
  win.runTimers(); await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_mcp_cancel', name: 'Acme' }]);
  win.runTimers(); await flush();
  assert.equal(api.commands.length, 1, 'no second cancel');
  assert.equal(win.opened.length, 1);
});

test('OAuth: reaching connected stops the watch, closes the popup and never cancels', async (t) => {
  const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await pick(root, 'Acme', 'connect');
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 2);
  push(api, [httpS('Acme', { connection: conn('connected', { auth_status: 'authorized' }) })], 3);
  await flush();
  assert.equal(win.popups[0].closeCalled, true);
  api.commands.length = 0;
  win.popups[0].closed = true;
  win.runTimers(); await flush();
  assert.equal(api.commands.length, 0, 'connected: no cancel');
  assert.equal(inRow(rowOf(root, 'Acme'), 'mcp-progress').hidden, true);
  assert.deepEqual(toasts(root), []);
});

test('OAuth: the popup closing right after the callback succeeded does not cancel when the state already says connected', async (t) => {
  const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await pick(root, 'Acme', 'connect');
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 2);
  win.popups[0].closed = true; // the success page closed itself ...
  api.commands.length = 0;
  push(api, [httpS('Acme', { connection: conn('connected') })], 3); // ... and the state push arrives
  win.runTimers(); await flush();
  assert.equal(api.commands.length, 0);
});

test('OAuth: cancel that finds the server connected keeps it (no cleanup)', async (t) => {
  const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_cancel' ? { ok: true, connection: conn('connected') } : cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await pick(root, 'Acme', 'connect');
  win.popups[0].closed = true;
  win.runTimers(); await flush();
  assert.deepEqual(cmds(api), ['ai_mcp_connect', 'ai_mcp_cancel']);
});

test('OAuth: an authorization_url that arrives later in the state opens the popup', async (t) => {
  const { root, api, win } = await mount(t, {
    servers: [oauthServer()],
    reply(cmd, host) {
      if (cmd.type !== 'ai_mcp_connect') return { ok: true };
      push(host, [httpS('Acme', { connection: conn('connecting') })], 2);
      return { ok: true, connection: conn('connecting') };
    },
  });
  await pick(root, 'Acme', 'connect');
  assert.deepEqual(cmds(api), ['ai_mcp_connect']);
  assert.equal(win.opened.length, 0);
  assert.equal(inRow(rowOf(root, 'Acme'), 'mcp-progress').hidden, false);
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 3);
  assert.equal(win.opened.length, 1);
  assert.equal(win.opened[0].url, AUTH_URL);
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 4);
  assert.equal(win.opened.length, 1, 'opened once');
});

test('OAuth: the state moves on without a connected result (expired or refused) -> flow ends with a toast, no popup left', async (t) => {
  const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await pick(root, 'Acme', 'connect');
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 2);
  push(api, [httpS('Acme', { connection: conn('connect', { message: SECRET }) })], 3);
  await flush();
  assert.equal(win.popups[0].closeCalled, true);
  assert.equal(toasts(root).at(-1), 'Acme에 연결하지 못했습니다.');
  assertNoSecret(root);
  assert.ok(!api.commands.some((c) => c.type === 'ai_mcp_cancel'), 'the core already ended the flow');
});

test('OAuth: only safe URLs are opened', async (t) => {
  for (const url of ['http://evil.example.com/a', 'javascript:alert(1)', 'data:text/html,x']) {
    const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting({ authorization_url: url }) : { ok: true }) });
    await pick(root, 'Acme', 'connect');
    await flush();
    assert.equal(win.opened.length, 0, url);
    assert.deepEqual(cmds(api), ['ai_mcp_connect', 'ai_mcp_cancel'], url);
    assert.equal(toasts(root).at(-1), '안전하지 않은 인증 주소라서 열지 않았습니다.');
  }
});

test('OAuth: a blocked popup cancels and says so', async (t) => {
  const { root, api, win } = await mount(t, { servers: [oauthServer()], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  win.openReturns = null;
  await pick(root, 'Acme', 'connect');
  await flush();
  assert.equal(win.opened.length, 1);
  assert.deepEqual(cmds(api), ['ai_mcp_connect', 'ai_mcp_cancel']);
  assert.equal(toasts(root).at(-1), '인증을 시작하지 못했습니다.');
});

test('OAuth: connect refusal and failing connection results are toasts (the saved server stays)', async (t) => {
  let reply = { ok: false, error: SECRET };
  const { root, api, win } = await mount(t, {
    servers: [oauthServer('A1'), oauthServer('A2')],
    reply: (cmd) => cmd.type === 'ai_mcp_connect' ? reply : { ok: true },
  });
  await pick(root, 'A1', 'connect');
  assert.deepEqual(toasts(root), ['인증을 시작하지 못했습니다.']);
  reply = { ok: true, connection: conn('invalid_server', { message: SECRET }) };
  await pick(root, 'A2', 'connect');
  assert.equal(toasts(root).at(-1), 'A2에 연결하지 못했습니다.');
  assert.deepEqual(api.commands, [
    { type: 'ai_mcp_connect', name: 'A1' },
    { type: 'ai_mcp_connect', name: 'A2' },
  ]);
  assert.ok(rowOf(root, 'A1'));
  assert.ok(rowOf(root, 'A2'));
  assert.deepEqual(win.opened, []);
  assertNoSecret(root);
});

test('menu actions Connect, Reconnect, Retry and Authorize all run the popup flow; Cancel sends ai_mcp_cancel', async (t) => {
  for (const [status, auth, action] of [['connect', 'required', 'connect'], ['reconnect', 'required', 'reconnect'], ['unreachable', 'authorized', 'retry'], ['connected', 'required', 'authorize']]) {
    const { root, api, win } = await mount(t, { servers: [httpS('s', { connection: conn(status, { auth_status: auth }) })], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
    await pick(root, 's', action);
    assert.deepEqual(api.commands, [{ type: 'ai_mcp_connect', name: 's' }], action);
    assert.equal(win.opened.length, 1, action);
  }
  const { root, api } = await mount(t, { servers: [httpS('s', { connection: conn('connecting') })] });
  await pick(root, 's', 'cancel');
  assert.deepEqual(api.commands, [{ type: 'ai_mcp_cancel', name: 's' }]);
});

test('cancel from the menu closes the popup of a running flow and a failed cancel is a toast', async (t) => {
  const { root, api, win } = await mount(t, { servers: [httpS('s', { connection: conn('connect') })], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : cmd.type === 'ai_mcp_cancel' ? { ok: false } : { ok: true }) });
  await pick(root, 's', 'connect');
  push(api, [httpS('s', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 2);
  await pick(root, 's', 'cancel');
  assert.equal(win.popups[0].closeCalled, true);
  assert.equal(toasts(root).at(-1), 's 연결 취소에 실패했습니다.');
  win.runTimers(); await flush();
  assert.equal(api.commands.filter((c) => c.type === 'ai_mcp_cancel').length, 1, 'the stopped flow does not cancel again');
});

// ---- presets -----------------------------------------------------------------------------

const presetButton = (root, name) => D.byRole(root, 'mcp-preset-connect').find((b) => b.attributes['aria-label'].endsWith(` ${name}`));

// Replaces "preset rows: names, descriptions, accessible connect buttons".
test('preset rows: names and accessible connect buttons', async (t) => {
  const { root } = await mount(t);
  assert.deepEqual(D.byRole(root, 'mcp-preset-connect').map((b) => b.attributes['aria-label']), ['연결 Granola', '연결 Figma', '연결 Blender']);
  assert.deepEqual(D.byRole(one(root, 'mcp-presets'), 'mcp-preset-name').map((e) => e.textContent), ['Granola', 'Figma', 'Blender']);
  assert.equal(D.byRole(root, 'mcp-preset-desc').length, 0);
});

test('a preset whose server is connected is hidden; others stay', async (t) => {
  const { root } = await mount(t, { servers: [
    httpS('My Granola'.replace(' ', '_'), { transport: { kind: 'streamable-http', url: 'https://MCP.granola.ai/mcp/', auth: { type: 'auto', client_id: null, has_client_secret: false } } }),
    stdioS('b', { transport: { kind: 'stdio', command_line: 'uvx   blender-mcp', env_names: [] }, connection: conn('connect') }),
  ] });
  assert.deepEqual(D.byRole(root, 'mcp-preset-name').map((e) => e.textContent), ['Figma', 'Blender']);
});

test('an http server connecting for a preset address is listed through the preset row only', async (t) => {
  const { root } = await mount(t, { servers: [httpS('Granola', { transport: { kind: 'streamable-http', url: 'https://mcp.granola.ai/mcp', auth: { type: 'auto', client_id: null, has_client_secret: false } }, connection: conn('connecting') }), httpS('Other', { connection: conn('connecting') })] });
  assert.equal(rowOf(root, 'Granola'), undefined);
  assert.ok(rowOf(root, 'Other'));
});

test('Granola preset: save with the exact settings, connect, open the popup; closing it cancels and deletes the new server', async (t) => {
  const { root, api, win } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : cmd.type === 'ai_mcp_cancel' ? { ok: true, connection: conn('connect') } : { ok: true }) });
  await presetButton(root, 'Granola').click();
  assert.deepEqual(api.commands.slice(0, 2), [
    { type: 'ai_mcp_save', name: 'Granola', server: { enabled: true, transport: { kind: 'streamable-http', url: 'https://mcp.granola.ai/mcp', auth: { type: 'auto' } } } },
    { type: 'ai_mcp_connect', name: 'Granola' },
  ]);
  assert.equal(win.opened.length, 1);
  assert.equal(presetButton(root, 'Granola').disabled, true, 'connecting');
  assert.equal(presetButton(root, 'Granola').attributes['aria-label'], '연결 중 Granola');
  assert.equal(D.byRole(root, 'mcp-preset-progress')[0].hidden, false);
  win.popups[0].closed = true;
  win.runTimers(); await flush();
  assert.deepEqual(cmds(api), ['ai_mcp_save', 'ai_mcp_connect', 'ai_mcp_cancel', 'ai_mcp_delete']);
  assert.deepEqual(api.commands.at(-1), { type: 'ai_mcp_delete', name: 'Granola' });
  assert.equal(presetButton(root, 'Granola').disabled, false);
  assert.equal(D.byRole(root, 'mcp-preset-progress')[0].hidden, true);
});

test('Granola preset: connected after the popup keeps the server', async (t) => {
  const { root, api, win } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await presetButton(root, 'Granola').click();
  const granola = (c) => httpS('Granola', { transport: { kind: 'streamable-http', url: 'https://mcp.granola.ai/mcp', auth: { type: 'auto', client_id: null, has_client_secret: false } }, connection: c });
  push(api, [granola(conn('connecting', { authorization_url: AUTH_URL }))], 2);
  push(api, [granola(conn('connected', { auth_status: 'authorized' }))], 3);
  win.popups[0].closed = true;
  win.runTimers(); await flush();
  assert.deepEqual(cmds(api), ['ai_mcp_save', 'ai_mcp_connect']);
  assert.deepEqual(D.byRole(root, 'mcp-preset-name').map((e) => e.textContent), ['Figma', 'Blender'], 'connected preset disappears');
});

test('Figma preset: a connection failure deletes the new server and toasts', async (t) => {
  const { root, api } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? { ok: true, connection: conn('unreachable', { message: SECRET }) } : { ok: true }) });
  await presetButton(root, 'Figma').click();
  await flush();
  assert.deepEqual(api.commands[0], { type: 'ai_mcp_save', name: 'Figma', server: { enabled: true, transport: { kind: 'streamable-http', url: 'http://127.0.0.1:3845/mcp', auth: { type: 'none' } } } });
  assert.deepEqual(cmds(api), ['ai_mcp_save', 'ai_mcp_connect', 'ai_mcp_delete']);
  assert.deepEqual(api.commands.at(-1), { type: 'ai_mcp_delete', name: 'Figma' });
  assert.equal(toasts(root).at(-1), 'Figma에 연결하지 못했습니다.');
  assertNoSecret(root);
  assert.equal(presetButton(root, 'Figma').disabled, false);
});

test('Blender preset: stdio settings and success without a popup', async (t) => {
  const { root, api, win } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? { ok: true, connection: conn('connected') } : { ok: true }) });
  await presetButton(root, 'Blender').click();
  assert.deepEqual(api.commands[0], { type: 'ai_mcp_save', name: 'Blender', server: { enabled: true, transport: { kind: 'stdio', command_line: 'uvx blender-mcp', env: {} } } });
  assert.equal(win.opened.length, 0);
  assert.deepEqual(cmds(api), ['ai_mcp_save', 'ai_mcp_connect']);
});

test('preset save failure toasts and does not connect or delete; a clashing name becomes Granola_2', async (t) => {
  const { root, api } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_save' ? { ok: false, error: 'x' } : { ok: true }) });
  await presetButton(root, 'Granola').click();
  assert.deepEqual(cmds(api), ['ai_mcp_save']);
  assert.deepEqual(toasts(root), ['Granola을(를) 준비하지 못했습니다.']);
  assert.equal(presetButton(root, 'Granola').disabled, false);

  const other = await mount(t, { servers: [stdioS('Granola')], reply: () => ({ ok: true, connection: conn('connected') }) });
  await presetButton(other.root, 'Granola').click();
  assert.equal(other.api.commands[0].name, 'Granola_2');
});

test('an existing disabled preset server is enabled and connected, and is not deleted when that fails', async (t) => {
  const existing = httpS('Mine', { enabled: false, transport: { kind: 'streamable-http', url: 'http://127.0.0.1:3845/mcp', auth: { type: 'none', client_id: null, has_client_secret: false } }, connection: conn('connect') });
  const { root, api } = await mount(t, { servers: [existing], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? { ok: true, connection: conn('unreachable') } : { ok: true }) });
  await presetButton(root, 'Figma').click();
  await flush();
  assert.deepEqual(cmds(api), ['ai_mcp_enable', 'ai_mcp_connect']);
  assert.deepEqual(api.commands[0], { type: 'ai_mcp_enable', name: 'Mine', enabled: true });
  assert.equal(toasts(root).at(-1), 'Mine에 연결하지 못했습니다.');
  assert.ok(rowOf(root, 'Mine'));
});

test('preset cleanup that fails is reported', async (t) => {
  const { root } = await mount(t, { reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? { ok: true, connection: conn('invalid_server') } : cmd.type === 'ai_mcp_delete' ? { ok: false } : { ok: true }) });
  await presetButton(root, 'Blender').click();
  await flush();
  assert.ok(toasts(root).includes('Blender을(를) 정리하지 못했습니다.'));
});

// ---- tools dialog ------------------------------------------------------------------------

test('도구 보기: lists tools with collapsible descriptions, count and last update', async (t) => {
  const tools = [{ name: 'read_file', title: 'Read', description: '파일을 읽습니다.' }, { name: 'ping', title: '', description: '' }];
  const { root, api } = await mount(t, { servers: [stdioS('a')], reply: (cmd) => (cmd.type === 'ai_mcp_tools' ? { ok: true, tools, refreshed_at_ms: Date.now() - 5 * 60 * 1000 } : { ok: true }) });
  await pick(root, 'a', 'tools');
  assert.deepEqual(api.commands.pop(), { type: 'ai_mcp_tools', name: 'a' });
  assert.equal(one(root, 'mcp-tools-dialog').hidden, false);
  assert.equal(one(root, 'mcp-tools-title').textContent, 'a 도구');
  assert.equal(one(root, 'mcp-tools-sub').textContent, '저장된 도구 2개 · 마지막 업데이트 5분 전');
  assert.deepEqual(D.byRole(root, 'mcp-tool-name').map((e) => e.textContent), ['read_file', 'ping']);
  assert.equal(one(root, 'mcp-tools-empty').hidden, true);
  const descriptions = D.byRole(root, 'mcp-tool-description');
  assert.ok(descriptions.every((e) => e.hidden), 'collapsed');
  await D.byRole(root, 'mcp-tool-toggle')[0].click();
  assert.equal(descriptions[0].hidden, false);
  assert.equal(descriptions[0].textContent, '파일을 읽습니다.');
  assert.equal(D.byRole(root, 'mcp-tool-toggle')[0].attributes['aria-expanded'], 'true');
  await D.byRole(root, 'mcp-tool-toggle')[1].click();
  assert.equal(descriptions[1].textContent, '설명이 없습니다.');
  await one(root, 'mcp-tools-close').click();
  assert.equal(one(root, 'mcp-tools-dialog').hidden, true);
});

test('도구 보기: empty states and time units', async (t) => {
  let reply = { ok: true, tools: [], refreshed_at_ms: null };
  const { root } = await mount(t, { servers: [stdioS('a')], reply: (cmd) => (cmd.type === 'ai_mcp_tools' ? reply : { ok: true }) });
  await pick(root, 'a', 'tools');
  assert.equal(one(root, 'mcp-tools-empty').hidden, false);
  assert.match(one(root, 'mcp-tools-empty').textContent, /저장된 도구가 없습니다.*도구를 새로 고치세요/);
  assert.match(one(root, 'mcp-tools-sub').textContent, /알 수 없음$/);
  reply = { ok: true, tools: [], refreshed_at_ms: Date.now() - 3 * 3600 * 1000 };
  await pick(root, 'a', 'tools');
  assert.equal(one(root, 'mcp-tools-empty').textContent, '도구가 0개입니다.');
  assert.match(one(root, 'mcp-tools-sub').textContent, /3시간 전$/);
  reply = { ok: false, error: SECRET };
  await one(root, 'mcp-tools-close').click();
  await pick(root, 'a', 'tools');
  assert.equal(one(root, 'mcp-tools-dialog').hidden, true);
  assert.equal(toasts(root).at(-1), '도구 목록을 불러오지 못했습니다.');
  assertNoSecret(root);
});

// ---- toasts and rendering safety ---------------------------------------------------------

test('toasts are plain text, can be dismissed, auto-dismiss, and at most four stay', async (t) => {
  const nasty = '<img src=x onerror=alert(1)>';
  const { root, win } = await mount(t, { servers: [stdioS(nasty)], reply: () => ({ ok: false, error: SECRET }) });
  for (let i = 0; i < 6; i += 1) await pick(root, nasty, 'refresh');
  assert.equal(D.byRole(root, 'mcp-toast').length, 4);
  assert.equal(toasts(root)[0], `${nasty} 도구를 새로 고치지 못했습니다.`);
  assertNoSecret(root);
  assert.equal(D.all(root, (e) => e.tagName === 'IMG').length, 0);
  await D.byRole(root, 'mcp-toast-close')[0].click();
  assert.equal(D.byRole(root, 'mcp-toast').length, 3);
  win.runTimers();
  assert.equal(D.byRole(root, 'mcp-toast').length, 0, 'auto-dismissed');
});

// Replaces "no secret value is rendered outside the dialog fields, and the secret fields are password inputs".
test('stored secrets stay out of the DOM and newly entered secrets are cleared on cancel', async (t) => {
  const full = httpFull({ type: 'headers', headers: { Authorization: `Bearer ${SECRET}` } });
  const { root } = await mount(t, {
    servers: [httpS('h'), httpS('oauth', { transport: httpFull({ type: 'auto', client_id: 'cid', has_client_secret: true }).transport })],
    reply: (cmd) => ({ ok: true, server: cmd.name === 'h' ? full : httpFull({ type: 'auto', client_id: 'cid' }) }),
  });
  assert.doesNotMatch(visibleText(root), /has_client_secret|클라이언트 시크릿.*설정됨/);
  await pick(root, 'h', 'edit');
  assertNoSecret(root);
  const header = one(root, 'mcp-form-headers-value');
  assert.equal(header.getAttribute('type'), 'password');
  await type(header, SECRET);
  assert.doesNotMatch(visibleText(root), new RegExp(SECRET));
  await one(root, 'mcp-form-cancel').click();
  assert.equal(header.value, '');
  assertNoSecret(root);

  await pick(root, 'oauth', 'edit');
  const clientSecret = one(root, 'mcp-form-client-secret');
  assert.equal(clientSecret.getAttribute('type'), 'password');
  assert.equal(clientSecret.value, '');
  await type(clientSecret, SECRET);
  assert.doesNotMatch(visibleText(root), new RegExp(SECRET));
  await one(root, 'mcp-form-cancel').click();
  assert.equal(clientSecret.value, '');
  assertNoSecret(root);
});

// Replaces "the old import UI and secret-row widgets are gone".
test('legacy import and transport controls are absent', async (t) => {
  const { root } = await mount(t);
  for (const role of ['mcp-import', 'mcp-import-open', 'mcp-import-text', 'mcp-env-add', 'mcp-header-add', 'mcp-form-cwd', 'mcp-form-args', 'mcp-check']) assert.equal(D.byRole(root, role).length, 0, role);
  assert.equal(V.parseMcpImport, undefined);
});

test('with no mcp state at all the section renders the add row and presets only', async (t) => {
  const { root } = await mount(t, { ai: D.sampleAi() });
  assert.equal(D.byRole(root, 'mcp-name').length, 0);
  assert.equal(D.byRole(root, 'mcp-preset-connect').length, 3);
});

test('a server that disappears closes its menu and stops its flow quietly', async (t) => {
  const { root, api, win } = await mount(t, { servers: [httpS('Acme', { connection: conn('connect') })], reply: (cmd) => (cmd.type === 'ai_mcp_connect' ? connecting() : { ok: true }) });
  await pick(root, 'Acme', 'connect');
  push(api, [httpS('Acme', { connection: conn('connecting', { authorization_url: AUTH_URL }) })], 2);
  await openMenu(root, 'Acme');
  push(api, [], 3);
  assert.equal(win.popups[0].closeCalled, true);
  assert.equal(D.byRole(root, 'mcp-menu').length, 0);
  win.runTimers(); await flush();
  assert.ok(!api.commands.some((c) => c.type === 'ai_mcp_cancel'));
});

test('MCP settings anchors, actions and OAuth save without a second command', async (t) => {
  const { root, api } = await mount(t, { servers: [httpS('h')] });
  const ids = D.all(root, (node) => node.attributes.id?.startsWith('settings-row-mcp-')).map((node) => node.attributes.id);
  assert.deepEqual(ids, ['settings-row-mcp-servers', 'settings-row-mcp-presets']);
  assert.deepEqual(D.byRole(root, 'mcp-info-box'), []);
  assert.deepEqual(D.byRole(root, 'mcp-preset-desc'), []);
  assert.deepEqual(menuLabels(await openMenu(root, 'h')), ['연결 테스트', '도구 보기', '도구 새로고침', '편집', '연결 해제', '삭제']);
  assert.deepEqual(cmds(api), []);
  await one(root, 'mcp-add').click();
  await type(one(root, 'mcp-form-name'), 'New');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  await one(root, 'mcp-form-save').click();
  assert.deepEqual(cmds(api), ['ai_mcp_save']);
});

test('MCP settings keeps existing env and header values out of the DOM', async (t) => {
  const scenarios = [
    [stdioS('s'), { kind: 'stdio', command_line: 'node a.js', env: { TOKEN: SECRET } }, 'mcp-form-env'],
    [httpS('h'), { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type: 'headers', headers: { Authorization: SECRET } } }, 'mcp-form-headers'],
  ];
  for (const [server, transport, field] of scenarios) {
    const { root, api } = await mount(t, { servers: [server], reply: (command) => command.type === 'ai_mcp_server_get'
      ? { ok: true, server: { enabled: true, transport } } : { ok: true } });
    await pick(root, server.name, 'edit');
    assert.equal(one(root, `${field}-value`).value, '');
    assert.equal(one(root, `${field}-value`).attributes.type, 'password');
    assertNoSecret(root);
    await one(root, 'mcp-form-save').click();
    assert.deepEqual(cmds(api), ['ai_mcp_server_get', 'ai_mcp_save']);
    assert.deepEqual(api.commands[1].server.transport, transport);
  }
});

test('MCP settings clears submitted inputs and suppresses credential-bearing errors', async (t) => {
  let resolveSave;
  const pending = new Promise((resolve) => { resolveSave = resolve; });
  const { root, api } = await mount(t, {
    reply: (command) => command.type === 'ai_mcp_save' ? pending : { ok: true },
  });
  await one(root, 'mcp-add').click();
  await type(one(root, 'mcp-form-name'), 'New');
  await type(one(root, 'mcp-form-url'), 'https://example.com/mcp');
  const auth = one(root, 'mcp-form-auth');
  auth.value = 'headers';
  await auth.fire('change');
  await type(one(root, 'mcp-form-headers-name'), 'Authorization');
  const headers = one(root, 'mcp-form-headers-value');
  const dialog = one(root, 'mcp-form-dialog');
  await type(headers, SECRET);
  const saving = one(root, 'mcp-form-save').click();
  assert.equal(headers.value, '');
  resolveSave({ ok: false, error: SECRET });
  await saving;
  assertNoSecret(root);
  await type(headers, SECRET);
  await openGeneral(root);
  assert.equal(headers.value, '');
  assert.equal(dialog.hidden, true);
  assert.equal(root.contains(dialog), false);
  assert.deepEqual(cmds(api), ['ai_mcp_save']);
});

test('MCP settings can replace multiple header values without forwarding a saved secret to a new endpoint', async (t) => {
  const transport = { kind: 'streamable-http', url: 'https://example.com/mcp', auth: { type: 'headers', headers: { Authorization: SECRET } } };
  const { root, api } = await mount(t, { servers: [httpS('h')], reply: (command) => command.type === 'ai_mcp_server_get'
    ? { ok: true, server: { enabled: true, transport } } : { ok: true } });
  await pick(root, 'h', 'edit');
  await type(one(root, 'mcp-form-url'), 'https://other.example.com/mcp');
  const add = D.all(root, (node) => node.attributes['aria-label'] === '요청 헤더 추가')[0];
  await add.click();
  const keys = D.byRole(root, 'mcp-form-headers-name');
  const values = D.byRole(root, 'mcp-form-headers-value');
  await type(keys[1], 'X-Workspace');
  await type(values[1], 'test-tenant');
  await one(root, 'mcp-form-save').click();
  assert.deepEqual(api.commands[1].server.transport.auth.headers, { Authorization: '', 'X-Workspace': 'test-tenant' });
});

test('MCP settings connection test, cached tools and refresh send distinct commands', async (t) => {
  const server = { enabled: true, transport: { kind: 'stdio', command_line: 'node a.js', env: { TOKEN: SECRET } } };
  const { root, api } = await mount(t, { servers: [stdioS('s')], reply: (command) => {
    if (command.type === 'ai_mcp_server_get') return { ok: true, server };
    if (command.type === 'ai_mcp_test') return { ok: false, error: SECRET };
    return { ok: true };
  } });
  await pick(root, 's', 'test');
  assert.deepEqual(api.commands[1], { type: 'ai_mcp_test', name: 's', server });
  assertNoSecret(root);
  await pick(root, 's', 'tools');
  await one(root, 'mcp-tools-close').click();
  await pick(root, 's', 'refresh');
  assert.deepEqual(cmds(api), ['ai_mcp_server_get', 'ai_mcp_test', 'ai_mcp_tools', 'ai_mcp_refresh']);
});

test('leaving MCP settings closes the popup and cancels an unfinished authorization', async (t) => {
  const { root, api, win } = await mount(t, {
    servers: [httpS('h', { connection: conn('connect') })],
    reply: (command) => command.type === 'ai_mcp_connect' ? connecting() : { ok: true, connection: conn('connect') },
  });
  await pick(root, 'h', 'connect');
  assert.equal(win.popups.length, 1);
  await openGeneral(root);
  await flush();
  assert.equal(win.location.hash, '#general');
  assert.equal(D.byRole(root, 'mcp-add').length, 0);
  assert.equal(api.subscribers.size, 0);
  assert.equal(win.popups[0].closeCalled, true);
  assert.equal(win.timers.length, 0);
  assert.deepEqual(api.commands, [
    { type: 'ai_mcp_connect', name: 'h' },
    { type: 'ai_mcp_cancel', name: 'h' },
  ]);
});
