'use strict';

// Account-free check of the `history_search` tool in the new agent runtime (docs/CEF_R12_TOOLS.md, 3).
// One run of the debug bundle on a throw-away profile, with the scripted model `history` (it searches
// the history for "나루기록시험" and says what came):
//   1. a tab visits a page of a server of this test whose title has that word, so the profile's history
//      has it (nothing of a real profile is read);
//   2. a message makes the model call the tool; with no rule the call waits for approval, and the card
//      names the tool and its query; after "허용" the core publishes the request, the extension answers
//      from `chrome.history`, the result row has the page (title, address, time, visits) and no page of
//      the extension itself, and the conversation shows "방문 기록 검색함";
//   3. with "거절" the tool is not run and nothing of the history reaches the model.
// Only DOM reads, clicks and typing sent to the page targets over CDP; never real input, never a window
// brought to the front. A JSON report and a screenshot go to cef-host/r12-evidence/.
//
//   node tests/cef-history-live.cjs [--keep]
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 500;
const EVIDENCE = 'r12-evidence';
const WORD = '나루기록시험';
const TITLE = WORD + ' 페이지';
const ANSWER = '방문 기록을 찾았습니다.';

const q = selector => JSON.stringify(selector);

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const full = { ...process.env, TEMP: temp, TMP: temp, ...env };
  for (const name of ENV_NAMES) if (!(name in env)) delete full[name];
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env: full });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

async function stopApp(record) {
  if (!record.exited) await H.browserClose(record.port).catch(() => {});
  try { await until('Browser exit', () => record.exited, 50_000); } catch { record.child.kill(); return false; }
  return record.exitCode === 0;
}

const hostLog = profile => {
  const file = path.join(profile, 'naru-host.log');
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').trim().split('\n') : [];
};

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'history-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-history-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const server = http.createServer((request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    response.end('<!doctype html><html><head><meta charset="utf-8"><title>' + TITLE + '</title></head><body><h1>방문 기록 시험</h1></body></html>');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const visited = 'http://127.0.0.1:' + server.address().port + '/history-page';
  const port = await A.reservePort();
  const record = startApp(project, profile, port, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'history', NARU_TEST_CHAT_FIXTURE: 'echo' });
  let page;
  let stage = 'start';
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);

    // ---- 1. a visit, so the history of this profile has the page ----
    stage = 'visit';
    await H.openTab(port, visited);
    const tab = (await H.attach(port, t => t.url === visited, 'Visited page')).cdp;
    await until('Page title', () => tab.evaluate('document.title === ' + q(TITLE) + ' && document.readyState === "complete"'), 20_000, 200);
    tab.close();

    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const command = body => A.commandOf(page, body);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const domClick = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); if (!e) return false; e.click(); return true; })()');
    const onPage = words => page.evaluate('document.querySelector("#app").textContent.includes(' + q(words) + ')');
    const rowsOf = async id => {
      const rows = [];
      let after = null;
      for (;;) {
        const reply = await command({ type: 'ai_session_rows', conversation_id: id, after, limit: 500 });
        check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
        rows.push(...reply.rows);
        if (!reply.more || !reply.rows.length) return rows;
        after = reply.rows[reply.rows.length - 1].id;
      }
    };
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(state.agent_settings, 'The new runtime is not on: no ai.agent_settings');
    // The visit is in the history as the extension sees it (the page has the permission, like the tool's bridge).
    await until('History has the visit', () => page.evaluate('chrome.history.search({ text: ' + q(WORD) + ', startTime: 0, maxResults: 5 }).then(items => items.some(item => item.url === ' + q(visited) + '))'), 20_000, 500);
    report.checks.visited = true;

    // One message, the approval card answered with `verdict`, and the rows after the message.
    const ask = async (prompt, verdict) => {
      const fresh = await command({ type: 'ai_new_conversation', project_id: null });
      check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
      const waiting = await until('Approval', async () => { const s = (await ai()).session; return s && s.status === 'suspended' && s.suspension && s.suspension.kind === 'approval' ? s : null; }, 30_000, STATE_MS);
      await until('Card laid out', async () => await visible('[data-role="approval-card"]') === 1, 10_000, 200);
      const requestLine = await text('[data-role="approval-request"]');
      await delay(700); // the card takes an answer only after its guard time
      check(await domClick('[data-role="approval-option"][data-verdict="' + verdict + '"]'), 'No "' + verdict + '" row on the card');
      await until('Card gone', async () => await visible('[data-role="approval-card"]') === 0, 10_000, 200);
      const tail = await until('Answer', async () => {
        const s = await ai();
        if (!s.session || s.session.id !== waiting.id || s.session.status !== 'idle' || s.session.suspension) return null;
        const rows = await rowsOf(s.session.id);
        const at = rows.map(r => r.role === 'user' && textOf(r).includes(prompt)).lastIndexOf(true);
        const after = at >= 0 ? rows.slice(at + 1) : [];
        return after.some(r => r.role === 'toolResult') && after.some(r => r.role === 'assistant' && textOf(r).length > 0) ? after : null;
      }, 90_000, STATE_MS);
      return { tail, requestLine, suspension: waiting.suspension };
    };

    // ---- 2. allowed: the history is searched ----
    stage = 'allowed';
    const allowed = await ask('방문 기록에서 찾아 줘', 'allow');
    report.requestLine = allowed.requestLine;
    check((allowed.requestLine || '').includes('방문 기록 검색') && (allowed.requestLine || '').includes(WORD), 'The request line of the card: ' + allowed.requestLine);
    let result = allowed.tail.find(r => r.role === 'toolResult');
    check(result.toolName === 'history_search' && !result.isError, 'The search: ' + JSON.stringify({ tool: result.toolName, isError: result.isError, text: textOf(result).slice(0, 300) }));
    const results = (result.details || {}).results || [];
    const hit = results.find(item => item.url === visited);
    check(hit && hit.title === TITLE && hit.visitCount >= 1 && Math.abs(Date.now() - hit.lastVisitMs) < 10 * 60_000, 'The visit in the results: ' + JSON.stringify(results).slice(0, 500));
    check(results.every(item => /^https?:/.test(item.url)), 'A result that is no web address: ' + JSON.stringify(results.map(item => item.url)));
    check(textOf(result).includes('- ' + TITLE + ' — ' + visited + ' (last visit '), 'The line of the result: ' + textOf(result).slice(0, 400));
    check(allowed.tail.filter(r => r.role === 'assistant').map(textOf).join('\n').includes(ANSWER), 'The answer is not the one of the fixture');
    check((await ai()).history_request === undefined, 'A request still waits in the state');
    await until('"방문 기록 검색함" in the conversation', () => onPage('방문 기록 검색함'), 15_000, 300);
    report.results = results;
    report.checks.searched = true;
    await delay(300);
    fs.writeFileSync(path.join(evidence, 'r12-history-searched.png'), await H.screenshot(page));

    // ---- 3. refused: nothing of the history reaches the model ----
    stage = 'refused';
    const refused = await ask('한 번 더 찾아 줘', 'deny');
    result = refused.tail.find(r => r.role === 'toolResult');
    check(result.toolName === 'history_search' && result.isError === true && !textOf(result).includes(visited) && !textOf(result).includes(TITLE),
      'The refused call: ' + JSON.stringify({ isError: result.isError, text: textOf(result).slice(0, 300) }));
    check(!(result.details && Array.isArray(result.details.results)), 'A refused call has results');
    report.checks.refused = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'r12-history-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    server.close();
    const clean = await stopApp(record);
    const lines = hostLog(profile);
    if (report.status === 'passed' && !(clean && lines.length && /clean shutdown/.test(lines[lines.length - 1]))) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit cleanly: ' + lines.slice(-3).join(' | ') };
    }
    if (report.status !== 'passed') report.hostLogTail = lines.slice(-15);
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^history-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'history-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' history' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
