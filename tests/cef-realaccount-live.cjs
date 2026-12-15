'use strict';

// The first run of the new agent runtime against a real ChatGPT account
// (docs/CEF_CUTOVER.md T1). NOT part of any automatic run: it sends requests with the owner's
// subscription and needs the owner's approval each time it is used.
//
// What it does
//   - makes a fresh profile under .tools/smoke/t1-*, and puts a COPY of one sealed credential
//     file (account.dpapi, named with --source) into it. Nothing else of the source profile is
//     read. The copy is deleted when the script ends, whatever happened.
//   - starts the debug bundle with NARU_AGENT_RT=1 and NARU_TEST_NO_TOKEN_REFRESH=1. With the
//     second switch the app never refreshes the token: a refresh by the copy would replace the
//     refresh token and could disconnect the installed app. An expired access token therefore
//     ends the run with a message, and nothing is sent.
//   - sends three short prompts, each in a new conversation: text only / one read_file / one
//     repl call on a local test page. Nothing about the owner or the project is in them.
//   - writes what came back (statuses, tool results, answers, the number of model calls) to
//     cef-host/t1-evidence/.
// No window is brought to the front and no real input is used.
//
//   node tests/cef-realaccount-live.cjs --source <path to account.dpapi> [--keep] [--model <id>] [--bundle <dir>]
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const PROVIDER = 'openai-codex';
const NOTE_FIRST_LINE = 'naru real account check 4721';
const PAGE_TITLE = 'T1 page 9035';
// What the app answers instead of refreshing the token (src/ai/openai.rs).
const NO_REFRESH = '시험 실행에서는 ChatGPT 연결을 갱신하지 않습니다';
// The state is asked for twice a second: asking ten times a second for minutes starves the
// state requests of the pages of the app itself.
const POLL_MS = 500;
// Every test switch that would put a fixture in place of the provider.
const FIXTURE_ENV = ['NARU_TEST_AGENT_FIXTURE', 'NARU_TEST_CHAT_FIXTURE', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_PICK_FOLDER'];

function argument(name) {
  const index = process.argv.indexOf(name);
  return index >= 0 ? process.argv[index + 1] : undefined;
}

async function startPages() {
  const hits = [];
  const server = http.createServer((request, response) => {
    hits.push(request.url);
    if (request.url === '/t1') {
      response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
        .end('<!doctype html><meta charset="utf-8"><title>' + PAGE_TITLE + '</title><h1>T1</h1><p>A local test page.</p>');
    } else response.writeHead(404).end();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return { origin: 'http://127.0.0.1:' + server.address().port, hits, close: () => new Promise(resolve => server.close(resolve)) };
}

// `bundle` names another copy of the debug bundle (a frozen one, while somebody is rebuilding
// the usual one).
function startApp(project, profile, port, bundle) {
  const app = fs.realpathSync(path.join(bundle || path.join(project, 'target', 'cef', 'bundle', 'naru-cef'), 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_AGENT_RT: '1', NARU_TEST_NO_TOKEN_REFRESH: '1' };
  for (const name of FIXTURE_ENV) delete env[name];
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

async function stopApp(record) {
  if (!record) return true;
  if (!record.exited) await H.browserClose(record.port).catch(() => {});
  try { await until('Browser exit', () => record.exited, 50_000); } catch { record.child.kill(); return false; }
  return record.exitCode === 0;
}

const hostLog = profile => {
  const file = path.join(profile, 'naru-host.log');
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').trim().split('\n') : [];
};

const textOf = row => (row.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n');

async function rowsOf(command, id) {
  const rows = [];
  let after = null;
  for (;;) {
    const reply = await command({ type: 'ai_session_rows', conversation_id: id, after, limit: 500 });
    check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
    rows.push(...reply.rows);
    if (!reply.more || !reply.rows.length) break;
    after = reply.rows[reply.rows.length - 1].id;
  }
  for (let index = 0; index < rows.length; index++) {
    if (rows[index].role === 'toolResult' && rows[index].truncated) {
      const full = await command({ type: 'ai_session_row', conversation_id: id, id: rows[index].id });
      if (full.ok && full.row) rows[index] = full.row;
    }
  }
  return rows;
}

// One prompt in a new conversation. Never throws for what the model did: the outcome is data.
async function ask({ ai, command, session, shot }, send, name, prompt) {
  const outcome = { name, prompt };
  const started = Date.now();
  try {
    let reply = await command({ type: 'ai_new_conversation', project_id: null });
    check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
    const before = ((await session()) || {}).last_row_id ?? null;
    reply = await command({ ...send, prompt });
    check(reply.ok, 'Send: ' + JSON.stringify(reply));
    let running = false;
    const done = await until('Run finished', async () => {
      const s = await session();
      if (!s) return null;
      if (s.status === 'running') running = true;
      // A card that waits for the user ends this check as well: nobody answers it here.
      if (s.status === 'suspended') return s;
      // A run that fails at once is over before it is ever seen running: rows were written.
      return s.status !== 'running' && (running || (s.last_row_id ?? null) !== before) ? s : null;
    }, 180_000, POLL_MS);
    outcome.status = done.status;
    outcome.error = done.error;
    outcome.retry = done.retry || null;
    outcome.suspension = done.suspension ? { kind: done.suspension.kind, request: done.suspension.request } : null;
    const conversation = (await ai()).workspace.active_id;
    if (done.status === 'suspended') await command({ type: 'ai_cancel' }).catch(() => {});
    const rows = await rowsOf(command, conversation);
    const assistants = rows.filter(row => row.role === 'assistant');
    outcome.errorMessages = assistants.map(row => row.errorMessage || null).filter(Boolean);
    // A call that ended before anything was sent is not a call to the model.
    outcome.modelCalls = assistants.filter(row => !(row.errorMessage || '').startsWith(NO_REFRESH)).length;
    outcome.stopReasons = assistants.map(row => row.stopReason || row.stop_reason || null);
    outcome.usage = assistants.map(row => row.usage || null);
    outcome.thinkingParts = assistants.reduce((count, row) => count + (row.content || []).filter(part => part.type === 'thinking').length, 0);
    outcome.toolCalls = assistants.flatMap(row => (row.content || []).filter(part => part.type === 'toolCall').map(part => ({ name: part.name, arguments: part.arguments })));
    outcome.toolResults = rows.filter(row => row.role === 'toolResult').map(row => ({ tool: row.toolName, isError: row.isError, text: textOf(row).slice(0, 600) }));
    const last = assistants[assistants.length - 1];
    outcome.answer = last ? textOf(last).slice(0, 600) : '';
    outcome.answerPhase = last ? (last.content || []).filter(part => part.type === 'text').map(part => part.phase || null) : [];
    outcome.roles = rows.map(row => row.role + (row.event ? ':' + row.event : ''));
    await shot('t1-' + name).catch(() => {});
  } catch (error) {
    outcome.failure = error instanceof CheckFailure ? error.message : String(error && error.stack || error);
  }
  outcome.elapsedMs = Date.now() - started;
  return outcome;
}

async function run(project, source, keep, wantedModel, bundle) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, prompts: [] };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 't1-'));
  const credentialDir = path.join(profile, 'naru', 'ai', 'openai');
  const credential = path.join(credentialDir, 'account.dpapi');
  const pages = await startPages();
  let record;
  let page;
  try {
    // The one file that is copied. Its bytes are never read into this script's output.
    const stat = fs.statSync(source);
    check(stat.isFile() && path.basename(source).toLowerCase() === 'account.dpapi', 'The source is not an account.dpapi file');
    fs.mkdirSync(credentialDir, { recursive: true });
    fs.copyFileSync(source, credential);
    report.sourceModified = stat.mtime.toISOString();
    // The file of the read_file prompt, in the working directory of a conversation without a project.
    const home = path.join(profile, 'naru', 'ai', 'home');
    fs.mkdirSync(home, { recursive: true });
    fs.writeFileSync(path.join(home, 't1-note.txt'), NOTE_FIRST_LINE + '\nsecond line\n');

    const port = await A.reservePort();
    record = startApp(project, profile, port, bundle);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    const ai = async () => (await A.stateOf(page)).ai;
    const command = body => A.commandOf(page, body);
    const session = async () => (await ai()).session || null;
    const shot = async name => {
      const dir = path.join(project, 'cef-host', 't1-evidence');
      fs.mkdirSync(dir, { recursive: true });
      const png = await page.send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(path.join(dir, name + '.png'), Buffer.from(png.data, 'base64'));
    };

    // The account: connected, without a refresh.
    await command({ type: 'ai_status' }).catch(() => {});
    const info = await until('Account state', async () => {
      const s = await ai();
      const item = (s.providers || []).find(entry => entry.provider === PROVIDER);
      return item && (item.connected === true || item.detail || item.available === false) ? item : null;
    }, 60_000, POLL_MS).catch(() => null);
    report.account = info ? { connected: info.connected === true, available: info.available === true, detail: info.detail || null } : null;
    check(info && info.connected === true, 'The ChatGPT account is not connected in the test profile: ' + JSON.stringify(report.account));
    report.checks.connected = true;

    let state = await ai();
    if (state.provider !== PROVIDER) {
      const reply = await command({ type: 'ai_select', provider: PROVIDER, model: '' });
      check(reply.ok, 'Select provider: ' + JSON.stringify(reply));
    }
    state = await until('Models', async () => {
      const s = await ai();
      return s.provider === PROVIDER && Array.isArray(s.models) && s.models.length && s.model ? s : null;
    }, 60_000, POLL_MS);
    report.models = state.models.map(item => item.id);
    if (wantedModel && wantedModel !== state.model) {
      check(report.models.includes(wantedModel), 'The model is not offered: ' + wantedModel);
      const reply = await command({ type: 'ai_select', provider: PROVIDER, model: wantedModel });
      check(reply.ok, 'Select model: ' + JSON.stringify(reply));
      state = await until('Model selected', async () => { const s = await ai(); return s.model === wantedModel ? s : null; }, 20_000, 200);
    }
    report.model = state.model;
    report.agentSettings = state.agent_settings || null;
    check(state.agent_settings, 'The new runtime is not on (no ai.agent_settings in the state)');
    const send = { type: 'ai_send', provider: PROVIDER, model: state.model };
    const app = { ai, command, session, shot };

    report.prompts.push(await ask(app, send, 'text', 'Reply with the single word pong and nothing else.'));
    // The access token of the copy has expired: nothing was sent, and nothing more is tried.
    report.tokenExpired = (report.prompts[0].errorMessages || []).some(message => message.startsWith(NO_REFRESH));
    check(!report.tokenExpired, 'The access token of the copied credential has expired. Nothing was sent. '
      + 'Use ChatGPT once in the installed app (it refreshes the token), then run this again.');
    report.prompts.push(await ask(app, send, 'read-file',
      'Read the file t1-note.txt in your working directory with the read_file tool, then reply with its first line only.'));
    report.prompts.push(await ask(app, send, 'repl',
      'Use the repl tool once: open ' + pages.origin + '/t1 with openTab and print the page title with console.log. Then reply with the title only.'));

    const [text, readFile, repl] = report.prompts;
    report.checks.text = text.status === 'idle' && !text.error && /pong/i.test(text.answer || '');
    report.checks.readFile = readFile.status === 'idle' && !readFile.error
      && (readFile.toolResults || []).some(r => r.tool === 'read_file' && r.isError === false)
      && (readFile.answer || '').includes(NOTE_FIRST_LINE);
    report.checks.repl = repl.status === 'idle' && !repl.error
      && (repl.toolResults || []).some(r => r.tool === 'repl' && r.isError === false)
      && (repl.answer || '').includes(PAGE_TITLE) && pages.hits.includes('/t1');
    report.modelCalls = report.prompts.reduce((sum, item) => sum + (item.modelCalls || 0), 0);
    report.pageHits = pages.hits;
    report.status = report.checks.text && report.checks.readFile && report.checks.repl ? 'passed' : 'failed';
  } catch (error) {
    report.failure = error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error);
  } finally {
    page?.close();
    const clean = await stopApp(record);
    report.cleanExit = clean;
    const lines = hostLog(profile);
    report.cleanShutdown = lines.length > 0 && /clean shutdown/.test(lines[lines.length - 1]);
    if (report.status !== 'passed') report.hostLogTail = lines.slice(-30);
    await pages.close();
    // The copy of the credential goes first and always.
    fs.rmSync(credentialDir, { recursive: true, force: true });
    report.credentialCopyRemoved = !fs.existsSync(credential);
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^t1-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    } else report.profile = profile;
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const source = argument('--source');
  if (!source) {
    console.error('usage: node tests/cef-realaccount-live.cjs --source <path to account.dpapi> [--keep] [--model <id>] [--bundle <dir>]');
    process.exitCode = 2;
    return;
  }
  const dir = path.join(project, 'cef-host', 't1-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const bundle = argument('--bundle');
  const report = await run(project, path.resolve(source), process.argv.includes('--keep'), argument('--model'), bundle && path.resolve(bundle));
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' real-account' + (report.failure ? ' ' + report.failure : '')
    + ' checks=' + JSON.stringify(report.checks) + ' modelCalls=' + (report.modelCalls ?? 0) + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = report.tokenExpired ? 3 : 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
