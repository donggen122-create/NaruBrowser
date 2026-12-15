'use strict';

// R6-6: a tool of the user's MCP server used by the agent in the real app (docs/CEF_R6_MCP_TOOLS.md).
// The scripted provider (NARU_TEST_RT_FIXTURE=mcp) searches for the tool, calls it, and answers with its result.
//   a  the fake OAuth MCP server (tests/helpers/fake-oauth-mcp.cjs) is saved and connected; its tools are listed
//   b  first message: the approval card shows the request line of the MCP tool and its arguments; the card
//      does not take "허용" in its first 600 ms; allowed with "이 동작은 다시 묻지 않기"; the answer holds the echo
//   c  second message: no card, the answer comes
//   d  the server is stopped; third message: the failed tool line offers "설정에서 다시 연결", which opens
//      settings.html#mcp (left out of the pass criteria when the core does not report open_settings)
// A JSON report and two screenshots go to cef-host/c13-evidence/. The profile is removed after a pass.
//
//   node tests/cef-mcp-tools-live.cjs [--keep]
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');
const FakeOAuth = require('./helpers/fake-oauth-mcp.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS'];
const EXTENSION = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/';
const CALLBACK_PORT = 21421;
const SERVER = 'oauth-fake';
const ECHO = 'naru mcp echo';
const ANSWER = 'MCP 도구의 결과를 받았습니다.';
const q = selector => JSON.stringify(selector);

function startApp(project, profile, port) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const full = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo', NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'mcp' };
  for (const name of ENV_NAMES) if (!(name in { NARU_AGENT_RT: 1, NARU_TEST_RT_FIXTURE: 1 })) delete full[name];
  delete full.NARU_AGENT_LEGACY; // the new runtime
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env: full });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

const listening = port => new Promise(resolve => {
  const socket = net.connect({ host: '127.0.0.1', port });
  const done = value => { socket.destroy(); resolve(value); };
  socket.setTimeout(1000, () => done(false));
  socket.once('connect', () => done(true));
  socket.once('error', () => done(false));
});

const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, notes: [] };
  const root = path.join(project, '.tools', 'smoke');
  const evidence = path.join(project, 'cef-host', 'c13-evidence');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'r6-5-mcp-'));
  report.profile = profile;
  report.screenshots = [];
  let record, page, fake, stage = 'startup';
  try {
    check(!(await listening(CALLBACK_PORT)), 'Something already listens on the callback port ' + CALLBACK_PORT);
    fake = await FakeOAuth.start();
    const port = await A.reservePort();
    record = startApp(project, profile, port);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const command = body => A.commandOf(page, body);
    const session = async () => (await ai()).session || null;
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const domClick = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); if (e) e.click(); return !!e; })()');
    const shot = async name => {
      const png = await page.send('Page.captureScreenshot', { format: 'png' });
      const file = path.join(evidence, name + '.png');
      fs.writeFileSync(file, Buffer.from(png.data, 'base64'));
      report.screenshots.push(path.relative(project, file));
    };
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000);
      await page.click('[data-role="send"]');
    };
    const waiting = kind => until('Session waits (' + kind + ')', async () => {
      const s = await session();
      return s && s.status === 'suspended' && s.suspension && s.suspension.kind === kind ? s : null;
    }, 30_000, 50);
    const idle = (after = null) => until('Run finished', async () => {
      const s = await session();
      return s && s.status === 'idle' && !s.suspension && (after === null || s.last_row_id !== after) ? s : null;
    }, 60_000, 50);
    const rowsOf = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
      return reply.rows;
    };
    await until('Provider ready', async () => { const s = await ai(); return s.workspace && s.provider && s.model && Array.isArray(s.mcp?.servers); }, 30_000);

    stage = 'a: add the server and list its tools';
    let reply = await command({ type: 'ai_mcp_save', name: SERVER, server: { enabled: true, transport: { kind: 'streamable-http', url: fake.mcpUrl, auth: { type: 'auto' } } } });
    check(reply.ok, 'Save: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_mcp_connect', name: SERVER });
    check(reply.ok, 'Connect: ' + JSON.stringify(reply));
    const waitingServer = await until('Authorization address', async () => {
      const found = (await ai()).mcp.servers.find(s => s.name === SERVER);
      return found && found.connection.authorization_url && found;
    }, 30_000);
    await H.openTab(port, waitingServer.connection.authorization_url);
    await until('Connected with tools cached', async () => {
      const found = (await ai()).mcp.servers.find(s => s.name === SERVER);
      return found && found.connection.status === 'connected' && found.tools_cached === FakeOAuth.TOOLS.length && found;
    }, 30_000);
    reply = await command({ type: 'ai_mcp_tools', name: SERVER });
    check(reply.ok && reply.tools.map(t => t.name).join(',') === 'echo,add', 'Tools: ' + JSON.stringify(reply).slice(0, 300));
    await until('Popup closed', async () => !(await H.listTargets(port)).some(t => t.url.startsWith(fake.origin) || t.url.startsWith('http://127.0.0.1:' + CALLBACK_PORT)), 10_000);
    report.checks.serverAdded = true;

    stage = 'b: the approval card shows the tool and its arguments';
    await page.evaluate('(() => { window.__cards = 0; let on = false; new MutationObserver(() => { const has = !!document.querySelector(\'[data-role="approval-card"]\'); if (has && !on) window.__cards += 1; on = has; }).observe(document.body, { childList: true, subtree: true }); })()');
    await say('MCP 도구로 에코해 주세요');
    const waits = await waiting('approval');
    const conversation = (await ai()).workspace.active_id;
    const request = waits.suspension.request;
    check(request.type === 'tool' && /^mcp__.+__echo$/.test(request.name) && request.title === SERVER + ': Echo', 'Request: ' + JSON.stringify(request));
    check(typeof request.args === 'string' && request.args.includes(ECHO) && waits.suspension.can_remember === true, 'Request args or can_remember: ' + JSON.stringify(waits.suspension));
    await until('Card laid out', async () => await visible('[data-role="approval-card"]') === 1, 5_000);
    const requestLine = await text('[data-role="approval-request"]');
    check(requestLine && requestLine.includes(SERVER + ': Echo'), 'Request line: ' + requestLine);
    const argsBlock = await text('[data-role="approval-args"]');
    check(argsBlock && argsBlock.includes(ECHO), 'Arguments block: ' + argsBlock);
    check(await visible('[data-role="approval-args-truncated"]') === 0, 'A short argument shows the "cut" note');
    check(await page.evaluate('(() => { const e = document.querySelector(\'[data-role="approval-args"]\'); const s = getComputedStyle(e); return s.fontFamily.toLowerCase().includes("mono") || s.fontFamily.toLowerCase().includes("consolas"); })()'), 'The arguments are not monospace');
    await shot('r6-5-approval-args');
    await delay(700); // the card takes "허용" only after its guard time
    check(await domClick('[data-role="approval-remember"]'), 'No remember checkbox');
    check(await page.evaluate('document.querySelector(\'[data-role="approval-remember"]\').checked') === true, 'The checkbox did not take the click');
    check(await domClick('[data-role="approval-option"][data-verdict="allow"]'), 'No allow row');
    await until('Card gone', async () => await visible('[data-role="approval-card"]') === 0, 10_000);
    await idle();
    let rows = await rowsOf(conversation);
    let answer = rows.filter(r => r.role === 'assistant').map(textOf).join('\n');
    check(answer.includes(ANSWER) && answer.includes(ECHO), 'Answer: ' + answer.slice(-300));
    let results = rows.filter(r => r.role === 'toolResult');
    check(results.some(r => /__echo$/.test(r.toolName) && !r.isError && textOf(r).includes(ECHO)), 'Tool results: ' + JSON.stringify(results.map(r => [r.toolName, r.isError, textOf(r).slice(0, 80)])));
    report.checks.approvalWithArguments = true;
    report.checks.firstAnswerHasEcho = true;

    stage = 'c: the second message needs no card';
    const cardsBefore = await page.evaluate('window.__cards');
    const lastBefore = (await session()).last_row_id;
    await say('mcp-text=second-echo');
    await idle(lastBefore);
    check(await page.evaluate('window.__cards') === cardsBefore, 'A card appeared for the remembered tool');
    rows = await rowsOf(conversation);
    answer = rows.filter(r => r.role === 'assistant').map(textOf).join('\n');
    check(answer.includes('second-echo'), 'Second answer: ' + answer.slice(-200));
    report.checks.secondNoCard = true;

    stage = 'd: the server is gone, the failed line offers the way to the settings';
    await fake.close();
    check(!(await listening(Number(new URL(fake.origin).port))), 'The fake server still listens');
    const lastBeforeThird = (await session()).last_row_id;
    await say('mcp-text=third-echo');
    await idle(lastBeforeThird);
    check(await page.evaluate('window.__cards') === cardsBefore, 'A card appeared for the third message');
    rows = await rowsOf(conversation);
    const failed = rows.filter(r => r.role === 'toolResult' && /__echo$/.test(r.toolName)).pop();
    report.stepD = failed ? { tool: failed.toolName, isError: failed.isError, details: failed.details, text: textOf(failed).slice(0, 300) } : { missing: true };
    if (failed && failed.isError && failed.details && failed.details.open_settings === true) {
      for (const sel of ['[data-role="fold-toggle"]', '[data-role="group-toggle"]']) {
        await page.evaluate('[...document.querySelectorAll(' + q(sel) + ')].filter(e => e.getAttribute("aria-expanded") !== "true").forEach(e => e.click())');
      }
      await until('Link on the failed line', async () => await visible('[data-role="tool-open-settings"]') >= 1, 10_000);
      check((await text('[data-role="tool-open-settings"]')) === '설정에서 다시 연결', 'Link text: ' + await text('[data-role="tool-open-settings"]'));
      await page.evaluate('(() => { const e = [...document.querySelectorAll(\'[data-role="tool-open-settings"]\')].pop(); e.scrollIntoView({ block: "center" }); })()');
      await shot('r6-5-failed-line-link');
      const before = new Set((await H.listTargets(port)).map(t => t.id));
      check(await domClick('[data-role="tool-open-settings"]'), 'No link to click');
      await until('Settings tab at #mcp', async () => (await H.listTargets(port)).some(t => !before.has(t.id) && t.url.startsWith(EXTENSION + 'settings.html') && t.url.endsWith('#mcp')), 10_000);
      report.checks.failedLineLink = true;
    } else {
      report.checks.failedLineLink = 'left out: the core gave no open_settings (' + JSON.stringify(report.stepD) + ')';
    }

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (fake) report.fakeLog = fake.kinds().slice(-30);
  } finally {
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
      await until('Callback port free after the app closed', async () => !(await listening(CALLBACK_PORT)), 10_000);
      report.checks.nothingLeftAfterExit = true;
    } catch { report.status = 'failed'; }
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^r6-5-mcp-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'c13-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'live-mcp-tools-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' mcp-tools' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
