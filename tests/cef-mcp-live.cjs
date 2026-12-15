'use strict';

// Account-free checks of MCP server connection the Aside way
// (docs/CEF_C13R_MCP_ASIDE.md "시험", 실제 실행):
//   - an OAuth server (tests/helpers/fake-oauth-mcp.cjs on 127.0.0.1) is
//     added, connected from the settings page (popup -> loopback callback ->
//     token exchange -> inspection) and its tools are cached; tokens never
//     reach plain files, the state or the page;
//   - an expired access token is refreshed once and the request retried;
//   - a waiting authorization is cancelled and the callback listener closes;
//   - a denied authorization does not connect;
//   - a stdio server (target\debug\examples\fake_mcp_server.exe) is inspected
//     when it is saved, and a broken one is saved switched off;
//   - the Figma preset with no local server leaves no server behind.
// No server process outlives a check or the app.
//
//   node tests/cef-mcp-live.cjs [--keep]
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { spawn, execFileSync } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');
const FakeOAuth = require('./helpers/fake-oauth-mcp.cjs');

const { CheckFailure, check, until } = H;
const SECRET = 'naru-live-secret-' + Date.now();
const EXTENSION = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/';
const CALLBACK_PORT = 21421;
const CALLBACK = 'http://127.0.0.1:' + CALLBACK_PORT + '/mcp/oauth/callback';
const FIGMA_PORT = 3845;

function startApp(project, profile, port) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo' };
  delete env.NARU_TEST_AGENT_FIXTURE;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

const fakeProcesses = () => {
  const out = execFileSync('tasklist', ['/FI', 'IMAGENAME eq fake_mcp_server.exe', '/FO', 'CSV', '/NH'], { encoding: 'utf8' });
  return out.split('\n').filter(line => line.includes('fake_mcp_server')).length;
};

// Whether something accepts connections on a loopback port.
const listening = port => new Promise(resolve => {
  const socket = net.connect({ host: '127.0.0.1', port });
  const done = value => { socket.destroy(); resolve(value); };
  socket.setTimeout(1000, () => done(false));
  socket.once('connect', () => done(true));
  socket.once('error', () => done(false));
});

// Every file under the profile's AI folder that is not DPAPI-sealed, as text.
function plainFiles(dir) {
  let text = '';
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) text += plainFiles(file);
    else if (!entry.name.endsWith('.dpapi')) text += fs.readFileSync(file, 'latin1') + '\n';
  }
  return text;
}

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const fakeStdio = path.join(project, 'target', 'debug', 'examples', 'fake_mcp_server.exe');
  const root = path.join(project, '.tools', 'smoke');
  const profile = fs.mkdtempSync(path.join(root, 'c13-mcp-'));
  report.profile = profile;
  let record, page, settings, fake, stage = 'startup';
  try {
    check(fs.existsSync(fakeStdio), 'Build the fake server first: cargo build --example fake_mcp_server');
    check(fakeProcesses() === 0, 'A fake MCP server is already running');
    check(!(await listening(CALLBACK_PORT)), 'Something already listens on the callback port ' + CALLBACK_PORT);
    fake = await FakeOAuth.start();
    const port = await A.reservePort();
    record = startApp(project, profile, port);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    const ai = async () => (await A.stateOf(page)).ai;
    const serverOf = async name => (await ai()).mcp.servers.find(item => item.name === name);
    const command = body => A.commandOf(page, body);
    const http = (url, auth) => ({ enabled: true, transport: { kind: 'streamable-http', url, auth } });
    await until('MCP state', async () => Array.isArray((await ai()).mcp?.servers), 30_000);

    stage = 'save an OAuth server';
    let reply = await command({ type: 'ai_mcp_save', name: 'oauth-fake', server: http(fake.mcpUrl, { type: 'auto' }) });
    check(reply.ok, 'Save: ' + JSON.stringify(reply));
    let server = await serverOf('oauth-fake');
    check(server && server.transport.auth.type === 'auto' && server.tools_cached === 0, 'Saved server: ' + JSON.stringify(server));
    check(server.connection.status === 'connect', 'An OAuth server starts as "connect": ' + JSON.stringify(server.connection));
    check(!fake.kinds().includes('authorize'), 'Saving alone started an authorization');
    report.checks.oauthSaved = true;

    stage = 'connect from the settings page';
    const before = new Set((await H.listTargets(port)).map(t => t.id));
    await H.openTab(port, EXTENSION + 'settings.html#mcp');
    settings = (await H.attach(port, t => t.url.startsWith(EXTENSION + 'settings.html') && !before.has(t.id), 'Settings page')).cdp;
    const row = '[data-role="mcp-list"] li[data-name="oauth-fake"]';
    await until('Server row', () => settings.evaluate('!!document.querySelector(' + JSON.stringify(row) + ')'), 10_000);
    await settings.click(row + ' [data-role="mcp-menu-button"]');
    await until('Connect item', () => settings.evaluate('!!document.querySelector(' + JSON.stringify(row + ' [data-action="connect"]') + ')'), 5_000);
    await settings.click(row + ' [data-action="connect"]');
    server = await until('Connected with tools cached', async () => {
      const found = await serverOf('oauth-fake');
      return found && found.connection.status === 'connected' && found.tools_cached === FakeOAuth.TOOLS.length && found;
    }, 30_000);
    check(server.connection.auth_status === 'authorized', 'Auth status: ' + JSON.stringify(server.connection));
    check(server.connection.authorization_url === null, 'The authorization address stayed in the state');
    const registration = fake.log.find(entry => entry.kind === 'register');
    check(registration, 'No dynamic registration: ' + fake.kinds().join(','));
    const body = registration.body;
    check(body.client_name === 'Naru Browser' && JSON.stringify(body.redirect_uris) === JSON.stringify([CALLBACK])
      && body.grant_types.includes('authorization_code') && body.grant_types.includes('refresh_token')
      && JSON.stringify(body.response_types) === '["code"]' && body.application_type === 'native',
    'Registration: ' + JSON.stringify(body));
    const authorize = fake.log.find(entry => entry.kind === 'authorize').query;
    check(authorize.code_challenge_method === 'S256' && authorize.code_challenge && authorize.state
      && authorize.redirect_uri === CALLBACK && authorize.resource === fake.mcpUrl, 'Authorization request: ' + JSON.stringify(authorize));
    const exchange = fake.log.find(entry => entry.kind === 'token');
    check(exchange && exchange.grant === 'authorization_code' && exchange.has_verifier, 'Token exchange: ' + JSON.stringify(exchange));
    await until('Popup closed', async () => !(await H.listTargets(port)).some(t => t.url.startsWith(fake.origin) || t.url.startsWith('http://127.0.0.1:' + CALLBACK_PORT)), 10_000);
    await until('Callback listener closed', async () => !(await listening(CALLBACK_PORT)), 10_000);
    await until('Status dot on the page', () => settings.evaluate('document.querySelector(' + JSON.stringify(row) + ').getAttribute("data-status") === "connected"'), 10_000);
    report.checks.oauthConnected = true;

    stage = 'tools';
    reply = await command({ type: 'ai_mcp_tools', name: 'oauth-fake' });
    check(reply.ok && reply.tools.map(t => t.name).join(',') === 'echo,add', 'Tools: ' + JSON.stringify(reply).slice(0, 300));
    report.checks.toolsListed = true;

    stage = 'tokens stay sealed';
    const dir = path.join(profile, 'naru', 'ai');
    check(fs.existsSync(path.join(dir, 'mcp-credentials.dpapi')), 'No credentials file');
    const everything = plainFiles(dir) + fs.readFileSync(path.join(dir, 'mcp-credentials.dpapi'), 'latin1')
      + JSON.stringify(await A.stateOf(page)) + await settings.evaluate('document.documentElement.outerHTML');
    check(!/\b(at|rt)-[A-Za-z0-9_-]{20,}/.test(everything) && !/code-[A-Za-z0-9_-]{20,}/.test(everything), 'A token or code is readable somewhere');
    report.checks.tokensSealed = true;

    stage = 'refresh after an expired access token';
    fake.expireAccess();
    const mark = fake.log.length;
    reply = await command({ type: 'ai_mcp_refresh', name: 'oauth-fake' });
    check(reply.ok, 'Refresh tools: ' + JSON.stringify(reply));
    await until('Refreshed', async () => {
      const kinds = fake.log.slice(mark).map(entry => entry.kind + (entry.grant ? ':' + entry.grant : '') + (entry.method ? ':' + entry.method : ''));
      return kinds.includes('mcp-unauthorized:POST') && kinds.includes('token:refresh_token') && kinds.includes('mcp:tools/list');
    }, 30_000);
    server = await until('Still connected', async () => {
      const found = await serverOf('oauth-fake');
      return found && found.connection.status === 'connected' && found;
    }, 10_000);
    check(server.tools_cached === FakeOAuth.TOOLS.length, 'Tools after refresh: ' + server.tools_cached);
    check(!fake.log.slice(mark).some(entry => entry.kind === 'authorize'), 'A refresh opened a new authorization');
    report.checks.refreshed = true;

    stage = 'cancel a waiting authorization';
    fake.setMode('wait');
    reply = await command({ type: 'ai_mcp_save', name: 'oauth-wait', server: http(fake.origin + '/mcp?wait=1', { type: 'auto' }) });
    check(reply.ok, 'Save second: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_mcp_connect', name: 'oauth-wait' });
    check(reply.ok, 'Connect second: ' + JSON.stringify(reply));
    server = await until('Connecting with an authorization address', async () => {
      const found = await serverOf('oauth-wait');
      return found && found.connection.status === 'connecting' && found.connection.authorization_url && found;
    }, 30_000);
    check(server.connection.authorization_url.startsWith(fake.origin + '/authorize?'), 'Authorization address: ' + server.connection.authorization_url);
    check(await listening(CALLBACK_PORT), 'The callback listener is not open during a flow');
    reply = await command({ type: 'ai_mcp_cancel', name: 'oauth-wait' });
    check(reply.ok, 'Cancel: ' + JSON.stringify(reply));
    await until('Back to "connect"', async () => (await serverOf('oauth-wait')).connection.status === 'connect', 10_000);
    await until('Callback listener closed after cancel', async () => !(await listening(CALLBACK_PORT)), 10_000);
    report.checks.cancelled = true;

    stage = 'denied authorization';
    fake.setMode('deny');
    reply = await command({ type: 'ai_mcp_connect', name: 'oauth-wait' });
    check(reply.ok, 'Connect for denial: ' + JSON.stringify(reply));
    server = await until('Authorization address for denial', async () => {
      const found = await serverOf('oauth-wait');
      return found && found.connection.authorization_url && found;
    }, 30_000);
    await H.openTab(port, server.connection.authorization_url);
    server = await until('Denied flow ended', async () => {
      const found = await serverOf('oauth-wait');
      return found && found.connection.status !== 'connecting' && found;
    }, 30_000);
    check(server.connection.status !== 'connected' && server.tools_cached === 0, 'Denied flow connected: ' + JSON.stringify(server.connection));
    reply = await command({ type: 'ai_mcp_delete', name: 'oauth-wait' });
    check(reply.ok && !(await serverOf('oauth-wait')), 'Delete: ' + JSON.stringify(reply));
    fake.setMode('approve');
    report.checks.denied = true;

    stage = 'stdio server is inspected when saved';
    reply = await command({ type: 'ai_mcp_save', name: 'fake-stdio',
      server: { enabled: true, transport: { kind: 'stdio', command_line: '"' + fakeStdio + '"', env: { API_KEY: SECRET } } } });
    check(reply.ok, 'Save stdio: ' + JSON.stringify(reply));
    server = await until('Stdio server inspected', async () => {
      const found = await serverOf('fake-stdio');
      return found && found.tools_cached > 0 && found;
    }, 30_000);
    check(server.enabled && server.tools_cached === 3 && server.transport.env_names.includes('API_KEY'), 'Stdio server: ' + JSON.stringify(server));
    await until('No server process left after the inspection', () => fakeProcesses() === 0, 10_000);
    check(!(plainFiles(dir) + JSON.stringify(await A.stateOf(page))).includes(SECRET), 'The env value is readable in a plain file or the state');
    reply = await command({ type: 'ai_mcp_server_get', name: 'fake-stdio' });
    check(reply.ok && reply.server.transport.env.API_KEY === SECRET, 'The edit dialog cannot read the env value back');
    report.checks.stdioInspected = true;

    stage = 'broken stdio server is saved switched off';
    reply = await command({ type: 'ai_mcp_save', name: 'broken',
      server: { enabled: true, transport: { kind: 'stdio', command_line: 'D:\\no\\such\\server.exe', env: {} } } });
    server = await until('Broken server saved', () => serverOf('broken'), 30_000);
    check(server.enabled === false && server.tools_cached === 0, 'Broken server: ' + JSON.stringify(server) + ' reply ' + JSON.stringify(reply));
    report.checks.brokenOff = true;

    stage = 'address rules';
    reply = await command({ type: 'ai_mcp_save', name: 'plain', server: http('http://example.com/mcp', { type: 'none' }) });
    check(!reply.ok && !(await serverOf('plain')), 'A plain http address was accepted');
    reply = await command({ type: 'ai_mcp_save', name: 'bad name!', server: http('https://example.com/mcp', { type: 'none' }) });
    check(!reply.ok, 'A name outside [A-Za-z0-9_-] was accepted');
    report.checks.rules = true;

    stage = 'Figma preset with no local server';
    if (await listening(FIGMA_PORT)) report.checks.figmaPreset = 'skipped: something listens on ' + FIGMA_PORT;
    else {
      const preset = '[data-preset="figma"] [data-role="mcp-preset-connect"]';
      await until('Preset row', () => settings.evaluate('!!document.querySelector(' + JSON.stringify(preset) + ')'), 10_000);
      await settings.click(preset);
      await until('Failure told', () => settings.evaluate('!!document.querySelector(\'[data-role="mcp-toast"][data-tone="error"]\')'), 30_000);
      await until('No Figma server left', async () => !(await ai()).mcp.servers.some(item => /^figma/i.test(item.name)), 10_000);
      report.checks.figmaPreset = true;
    }

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (fake) report.fakeLog = fake.kinds();
  } finally {
    settings?.close();
    page?.close();
    if (record) {
      try {
        if (!record.exited) await H.browserClose(record.port).catch(() => {});
        await until('Browser exit', () => record.exited, 50_000);
        report.checks.normalExit = record.exitCode === 0;
      } catch { if (!record.exited) record.child.kill(); report.status = 'failed'; }
    }
    if (fake) await fake.close();
    try {
      await until('No server process after the app closed', () => fakeProcesses() === 0, 10_000);
      await until('Callback port free after the app closed', async () => !(await listening(CALLBACK_PORT)), 10_000);
      report.checks.nothingLeftAfterExit = true;
    } catch { report.status = 'failed'; report.leftover = fakeProcesses(); }
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^c13-mcp-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'c13-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' mcp' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
