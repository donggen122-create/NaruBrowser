'use strict';

// Account-free check of the `webfetch` tool in the new agent runtime (docs/CEF_R12_TOOLS.md, 2). The
// scripted model `fetch` calls `webfetch` with a page of a server this test runs on 127.0.0.1. Two runs
// of the debug bundle on one throw-away profile:
//   1. with NARU_TEST_WEBFETCH_LOOPBACK=1 (debug builds only): the page comes back as Markdown with its
//      title, `Source` and `Source id`; the result row has the details; the request carried no cookie
//      and names Naru; the conversation shows "<title> 가져옴";
//   2. without it, as the installed application runs: the same address is refused ("이 컴퓨터나 내부
//      네트워크의 주소는 …"), nothing reaches the server, and the conversation shows "가져오기 실패".
// Only DOM reads, clicks and typing sent to the page targets over CDP; never real input, never a window
// brought to the front. A JSON report and screenshots go to cef-host/r12-evidence/.
//
//   node tests/cef-webfetch-live.cjs [--keep]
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
const TITLE = '나루 가져오기 시험';
const PAGE_HTML = '<!doctype html><html><head><meta charset="utf-8"><title>' + TITLE + '</title><script>window.bad = 1</script></head>'
  + '<body><h1>가져오기 시험</h1><p>본문 <a href="/next">다음 글</a>입니다.</p><ul><li>하나</li><li>둘</li></ul></body></html>';
const FETCH_ANSWER = '페이지를 가져왔습니다.';
const REFUSED = '이 컴퓨터나 내부 네트워크의 주소는 webfetch로 읽지 않습니다.';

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

// One run of the app: a new conversation, one message, the rows after it.
async function oneRun(project, profile, env, evidence, shotName, prompt) {
  const port = await A.reservePort();
  const linesBefore = hostLog(profile).length;
  const record = startApp(project, profile, port, env);
  let page;
  let result;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const command = body => A.commandOf(page, body);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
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
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
    await page.typeInto('[data-role="prompt"]', prompt);
    await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
    await page.click('[data-role="send"]');
    const done = await until('Answer', async () => {
      const s = await ai();
      if (!s.session || s.session.status !== 'idle' || s.session.suspension) return null;
      const rows = await rowsOf(s.session.id);
      const at = rows.map(r => r.role === 'user' && textOf(r).includes(prompt)).lastIndexOf(true);
      const tail = at >= 0 ? rows.slice(at + 1) : [];
      return tail.some(r => r.role === 'toolResult') && tail.some(r => r.role === 'assistant' && textOf(r).length > 0) ? { tail, id: s.session.id } : null;
    }, 60_000, STATE_MS);
    const onPage = text => page.evaluate('document.querySelector("#app").textContent.includes(' + q(text) + ')');
    // The line of the tool, whichever way the call went.
    await until('Tool line on the page', async () => await onPage(TITLE + ' 가져옴') || await onPage('가져오기 실패'), 15_000, 300);
    result = { ...done, shown: { fetched: await onPage(TITLE + ' 가져옴'), failed: await onPage('가져오기 실패') } };
    await delay(300);
    fs.writeFileSync(path.join(evidence, shotName + '.png'), await H.screenshot(page));
  } finally {
    page?.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
  const added = hostLog(profile).slice(linesBefore);
  check(added.length && /clean shutdown/.test(added[added.length - 1]), 'naru-host.log does not end with "clean shutdown": ' + added.slice(-3).join(' | '));
  return result;
}

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'webfetch-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-webfetch-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const seen = [];
  const server = http.createServer((request, response) => {
    seen.push({ url: request.url, headers: request.headers });
    if (request.url === '/webfetch-page') {
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      response.end(PAGE_HTML);
    } else {
      response.writeHead(404, { 'Content-Type': 'text/plain' });
      response.end('none');
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const origin = 'http://127.0.0.1:' + server.address().port;
  const base = { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'fetch', NARU_TEST_CHAT_FIXTURE: 'echo', NARU_TEST_RT_FIXTURE_ORIGIN: origin };
  let stage = 'fetch';
  try {
    // ---- 1. the page is read ----
    const first = await oneRun(project, profile, { ...base, NARU_TEST_WEBFETCH_LOOPBACK: '1' }, evidence, 'r12-webfetch-fetched', '시험 페이지를 가져와 줘');
    let result = first.tail.find(r => r.role === 'toolResult');
    check(result.toolName === 'webfetch' && !result.isError, 'The fetch: ' + JSON.stringify({ tool: result.toolName, isError: result.isError, text: textOf(result).slice(0, 300) }));
    const details = result.details || {};
    check(details.title === TITLE && details.status === 200 && details.finalUrl === origin + '/webfetch-page' && details.contentType === 'text/html'
      && details.truncated === false && Array.isArray(details.sources) && /^web/.test(details.sources[0].id), 'Details: ' + JSON.stringify(details));
    const text = textOf(result);
    check(text.includes('# ' + TITLE) && text.includes('Source: ' + origin + '/webfetch-page') && text.includes('Source id: ' + details.sources[0].id), 'The head of the result: ' + text.slice(0, 400));
    check(text.includes('# 가져오기 시험') && text.includes('[다음 글](' + origin + '/next)') && text.includes('- 하나') && !text.includes('window.bad'), 'The Markdown: ' + text.slice(0, 600));
    check(first.tail.filter(r => r.role === 'assistant').map(textOf).join('\n').includes(FETCH_ANSWER), 'The answer is not the one of the fixture');
    check(seen.length === 1 && seen[0].url === '/webfetch-page', 'Requests at the server: ' + JSON.stringify(seen.map(r => r.url)));
    check(seen[0].headers.cookie === undefined && seen[0].headers.authorization === undefined && seen[0].headers.referer === undefined
      && /^NaruBrowser-WebFetch\//.test(seen[0].headers['user-agent'] || ''), 'Request headers: ' + JSON.stringify(seen[0].headers));
    check(first.shown.fetched === true && first.shown.failed === false, 'The conversation does not show "' + TITLE + ' 가져옴": ' + JSON.stringify(first.shown));
    report.details = details;
    report.checks.fetched = true;

    // ---- 2. as the installed application runs: this computer is not read ----
    stage = 'refusal';
    const second = await oneRun(project, profile, base, evidence, 'r12-webfetch-refused', '한 번 더 가져와 줘');
    result = second.tail.find(r => r.role === 'toolResult');
    check(result.toolName === 'webfetch' && result.isError === true && textOf(result).includes(REFUSED), 'The refusal: ' + JSON.stringify({ isError: result.isError, text: textOf(result).slice(0, 300) }));
    check(seen.length === 1, 'A request reached the server although the address is refused: ' + JSON.stringify(seen.map(r => r.url)));
    check(second.shown.failed === true && second.shown.fetched === false, 'The conversation does not show "가져오기 실패": ' + JSON.stringify(second.shown));
    report.checks.refusedWithoutTheTestSwitch = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    report.hostLogTail = hostLog(profile).slice(-15);
  } finally {
    server.close();
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^webfetch-live-[A-Za-z0-9]+$/);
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
  const file = path.join(dir, 'webfetch-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' webfetch' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
