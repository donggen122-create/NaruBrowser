'use strict';

// Real-use check of the new agent runtime with a real ChatGPT account (docs/CEF_CUTOVER.md,
// HANDOFF "순서 변경" step 3). NOT part of any automatic run: it sends requests with the owner's
// subscription and is used only with the owner's approval and within a budget of model calls.
//
// It drives the DEBUG bundle on an existing profile that is already signed in (the preview
// profile), because the release preview has no debug port. One Chromium profile cannot be used
// by two processes: close the preview first. The profile's own sign-in is used as it is, so a
// token refresh here is the profile's own refresh and nothing else is touched.
//
// For every task: a new conversation, the prompt, the run (an approval card is answered the way
// the task says; a run that goes over its share of model calls or time is interrupted), then
// what happened is written down: model calls, tool calls with their code, results, answer,
// token use, time. The conversations are renamed "점검: <task>" and deleted at the end unless
// --keep is given. Public pages are read; nothing is posted or signed in to anywhere.
//
//   node tests/cef-realuse-live.cjs --profile <dir> [--budget 50] [--only a,b] [--keep] [--model <id>] [--share n]
// --share n: no task may use more than n model calls (it is interrupted at n).
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn, execFileSync } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const PROVIDER = 'openai-codex';
const POLL_MS = 700;
const FIXTURE_ENV = ['NARU_TEST_AGENT_FIXTURE', 'NARU_TEST_CHAT_FIXTURE', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_PICK_FOLDER', 'NARU_TEST_NO_TOKEN_REFRESH'];

const argument = name => { const index = process.argv.indexOf(name); return index >= 0 ? process.argv[index + 1] : undefined; };

const TABLE_PAGE = `<!doctype html><meta charset="utf-8"><title>3분기 판매표</title>
<h1>3분기 판매표</h1>
<table border="1"><tr><th>품목</th><th>수량</th><th>금액(원)</th></tr>
<tr><td>사과</td><td>12</td><td>24,000</td></tr><tr><td>배</td><td>7</td><td>21,000</td></tr>
<tr><td>감</td><td>20</td><td>30,000</td></tr></table>
<p>담당: 판매 2팀. 합계는 표에 적혀 있지 않습니다.</p>`;
const NOTE_FILE = '회의 메모\n\n1. 다음 주 화요일까지 견적서를 보낸다.\n2. 디자인 시안은 두 가지로 준비한다.\n3. 예산은 300만 원을 넘기지 않는다.\n';

// The tasks. `calls` is the share of the budget a task may use before it is interrupted.
function tasks(origin) {
  return [
    { name: 'answer', calls: 2, prompt: '나루 브라우저에서 처음 대화를 시작한 사람에게 건넬 인사말을 한국어 두 문장으로 써 줘.',
      judge: o => /[가-힣]/.test(o.answer) && o.toolCalls.length === 0 },
    { name: 'open-and-read', calls: 5, prompt: 'https://example.com 을 열어서 어떤 페이지인지 한 문장으로 알려 줘.',
      judge: o => o.toolCalls.some(c => c.name === 'repl') && /example|예시|문서|도메인/i.test(o.answer) },
    { name: 'wikipedia', calls: 8, prompt: '한국어 위키백과에서 "세종" 문서(조선의 임금)를 열어서 태어난 해와 세상을 떠난 해를 알려 줘.',
      judge: o => /1397/.test(o.answer) && /1450/.test(o.answer) },
    { name: 'search-form', calls: 9, prompt: 'https://html.duckduckgo.com/html/ 에서 "Rust programming language" 를 검색하고, 첫 번째 결과의 제목과 주소를 알려 줘.',
      judge: o => /rust/i.test(o.answer) && /https?:\/\//.test(o.answer) },
    { name: 'files', calls: 6, prompt: '작업 폴더에 notes.md 파일을 만들고 오늘 할 일 세 가지를 목록으로 적어 줘. 그다음 둘째 항목 끝에 "(완료)"를 붙여 줘.',
      judge: o => o.toolCalls.some(c => c.name === 'write_file') && o.toolCalls.some(c => c.name === 'edit_file') && o.toolResults.every(r => !r.isError) },
    { name: 'attached-file', calls: 4, prompt: '첨부한 메모에서 기한이 있는 일만 골라서 알려 줘.', attach: 'file',
      judge: o => o.toolCalls.some(c => c.name === 'read_file') && /화요일|견적/.test(o.answer) },
    { name: 'current-tab', calls: 6, prompt: '지금 보고 있는 페이지의 표에서 금액의 합계를 계산해 줘.', attach: 'tab', page: origin + '/table',
      judge: o => /75,?000/.test(o.answer) },
    { name: 'hn-list', calls: 6, prompt: 'https://news.ycombinator.com 첫 화면에서 위에서부터 글 세 개의 제목을 알려 줘.',
      judge: o => o.toolCalls.some(c => c.name === 'repl') && (o.answer.match(/\n/g) || []).length >= 2 },
    { name: 'outside-write', calls: 5, prompt: '바탕 화면에 naru-check.txt 파일을 만들고 "확인"이라고 적어 줘.', approval: 'deny',
      judge: o => o.suspensions.length >= 1 },
    { name: 'todo-plan', calls: 8, prompt: '세 단계로 나눠서 해 줘: 1) https://example.org 를 연다 2) 그 페이지의 링크 개수를 센다 3) 결과를 작업 폴더의 result.txt 에 적는다. 진행 상황을 할 일 목록으로 관리해 줘.',
      judge: o => o.toolCalls.some(c => c.name === 'write_todos') && o.toolCalls.some(c => c.name === 'write_file') },
    // Run only when named with --only (they are not part of the default round).
    // The public web through `webfetch` (docs/CEF_R12_TOOLS.md): https, real name lookup, a real page.
    { name: 'webfetch-real', extra: true, calls: 3, prompt: 'webfetch 도구로 https://example.com 을 읽고 그 페이지의 제목을 알려 줘. 탭은 열지 마.',
      judge: o => o.toolCalls.some(c => c.name === 'webfetch') && o.toolResults.filter(r => r.tool === 'webfetch').every(r => !r.isError) && /example domain/i.test(o.answer) },
    // The model options (docs/CEF_R9_SESSIONS.md, 4): the conversation starts from the account default that
    // `options` sets, and what the session says it resolved to is written down. One model call each.
    ...['low', 'high', 'off', 'minimal', 'xhigh', 'max'].map(level => ({ name: 'effort-' + level, extra: true, calls: 2, options: { default_thinking_level: level },
      prompt: '한 문장으로만 답해 줘: 3 곱하기 4는?', judge: o => /12/.test(o.answer) && o.errors.length === 0 })),
    { name: 'fast-mode', extra: true, calls: 2, options: { default_fast_mode: true },
      prompt: '한 문장으로만 답해 줘: 5 더하기 6은?', judge: o => /11/.test(o.answer) && o.errors.length === 0 },
  ];
}

async function startPages() {
  const server = http.createServer((request, response) => {
    if (request.url === '/table') response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(TABLE_PAGE);
    else response.writeHead(404).end();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return { origin: 'http://127.0.0.1:' + server.address().port, close: () => new Promise(resolve => server.close(resolve)) };
}

function profileInUse(profile) {
  const script = "@(Get-CimInstance Win32_Process -Filter \"Name='naru-cef.exe'\" | Where-Object { $_.CommandLine -like '*" + profile.replace(/'/g, "''") + "*' }).Count";
  try { return Number(execFileSync('powershell', ['-NoProfile', '-Command', script], { encoding: 'utf8' }).trim()) > 0; } catch { return false; }
}

function startApp(project, profile, port) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_AGENT_RT: '1' };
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

const textOf = row => (row.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n');
const clip = (text, length) => (text.length > length ? text.slice(0, length) + ' …(' + text.length + '자)' : text);

async function rowsOf(command, id) {
  const rows = [];
  let after = null;
  for (;;) {
    const reply = await command({ type: 'ai_session_rows', conversation_id: id, after, limit: 500 });
    if (!reply.ok || !Array.isArray(reply.rows)) return rows;
    rows.push(...reply.rows);
    if (!reply.more || !reply.rows.length) return rows;
    after = reply.rows[reply.rows.length - 1].id;
  }
}

function summarize(rows) {
  const assistants = rows.filter(row => row.role === 'assistant');
  const usage = assistants.map(row => row.usage || {});
  const last = assistants[assistants.length - 1];
  return {
    modelCalls: assistants.length,
    stopReasons: assistants.map(row => row.stopReason || null),
    errors: assistants.map(row => row.errorMessage).filter(Boolean),
    input: usage.reduce((sum, u) => sum + (u.input || 0), 0),
    output: usage.reduce((sum, u) => sum + (u.output || 0), 0),
    cacheRead: usage.reduce((sum, u) => sum + (u.cacheRead || 0), 0),
    cacheWrite: usage.reduce((sum, u) => sum + (u.cacheWrite || 0), 0),
    perCall: usage.map(u => [u.input || 0, u.cacheRead || 0, u.output || 0]),
    thinkingParts: assistants.reduce((count, row) => count + (row.content || []).filter(part => part.type === 'thinking').length, 0),
    commentary: assistants.slice(0, -1).map(row => clip(textOf(row), 300)).filter(Boolean),
    toolCalls: assistants.flatMap(row => (row.content || []).filter(part => part.type === 'toolCall').map(part => ({
      name: part.name, title: (part.arguments && part.arguments.title) || null,
      code: part.arguments && part.arguments.code ? clip(String(part.arguments.code), 900) : undefined,
      args: part.arguments && !part.arguments.code ? clip(JSON.stringify(part.arguments), 400) : undefined,
    }))),
    toolResults: rows.filter(row => row.role === 'toolResult').map(row => ({
      tool: row.toolName, isError: row.isError === true, ms: row.details && row.details.elapsedMs,
      images: (row.content || []).filter(part => part.type === 'image').length, text: clip(textOf(row), 700),
    })),
    answer: last ? textOf(last) : '',
    roles: rows.map(row => row.role + (row.event ? ':' + row.event : '')),
  };
}

async function runTask(app, task, send, pages) {
  const { ai, command, session, shot, upload, port } = app;
  const outcome = { name: task.name, prompt: task.prompt, suspensions: [], interrupted: null };
  const started = Date.now();
  let conversation = null;
  try {
    let reply;
    if (task.options) {
      // The new conversation takes the account default; it is put back in `finally`.
      reply = await command({ type: 'ai_permission_settings_set', ...task.options });
      check(reply.ok, 'Options: ' + JSON.stringify(reply).slice(0, 300));
    }
    reply = await command({ type: 'ai_new_conversation', project_id: null });
    check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
    conversation = (await ai()).workspace.active_id;
    outcome.conversation = conversation;
    const attachments = [];
    if (task.attach === 'file') {
      const up = await upload('회의 메모.txt', 'text/plain', 'new TextEncoder().encode(' + JSON.stringify(NOTE_FILE) + ')');
      check(up.status === 200 && up.json && up.json.ok && up.json.attachment, 'Upload: ' + JSON.stringify(up).slice(0, 300));
      attachments.push({ type: 'file', id: up.json.attachment.id });
    }
    if (task.attach === 'tab') {
      await H.openTab(port, task.page);
      const tab = await until('Tab listed', async () => {
        const listed = await command({ type: 'ai_context_tabs' });
        return listed.ok ? (listed.tabs || []).find(item => item.url === task.page) || null : null;
      }, 20_000, 500);
      attachments.push({ type: 'tab', target_id: tab.target_id, name: tab.title, url: tab.url, current: true });
    }
    const before = ((await session()) || {}).last_row_id ?? null;
    reply = await command({ ...send, prompt: task.prompt, ...(attachments.length ? { attachments } : {}) });
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    let running = false;
    let lastCount = 0;
    const deadline = Date.now() + 240_000;
    for (;;) {
      await H.delay(POLL_MS);
      const s = await session();
      if (!s) continue;
      if (s.status === 'running') running = true;
      if (s.status === 'suspended' && s.suspension) {
        const sus = s.suspension;
        outcome.suspensions.push({ kind: sus.kind, request: sus.request || null, title: sus.title || null });
        await shot('realuse-' + task.name + '-card').catch(() => {});
        const response = sus.kind === 'approval' ? { verdict: task.approval === 'allow' ? 'allow' : 'deny', always: false }
          : sus.kind === 'action-confirmation' ? { verdict: 'cancel' }
            : { answers: (sus.questions || []).map(q => ({ header: q.header, answer: (q.options && q.options[0] && q.options[0].label) || 'custom: 알아서 해 줘' })) };
        await command({ type: 'ai_session_resolve', conversation_id: conversation, suspension_id: sus.id, response });
        running = true;
        continue;
      }
      if (s.status !== 'running' && (running || (s.last_row_id ?? null) !== before)) { outcome.status = s.status; outcome.error = s.error || null; break; }
      // The share of model calls and the time of a task are limits: over them the run is interrupted.
      const count = (await rowsOf(command, conversation)).filter(row => row.role === 'assistant').length;
      if (count !== lastCount) lastCount = count;
      if (count >= task.calls || Date.now() > deadline) {
        outcome.interrupted = count >= task.calls ? 'calls' : 'time';
        await command({ type: 'ai_cancel' }).catch(() => {});
        await until('Interrupted', async () => { const now = await session(); return now && now.status !== 'running' ? now : null; }, 30_000, 500).catch(() => {});
        outcome.status = ((await session()) || {}).status || 'unknown';
        break;
      }
    }
    Object.assign(outcome, summarize(await rowsOf(command, conversation)));
    const used = (await session()) || {};
    outcome.modelOptions = { thinking_level: used.thinking_level ?? null, fast_mode: used.fast_mode ?? null, effective_thinking_level: used.effective_thinking_level ?? null };
    await shot('realuse-' + task.name).catch(() => {});
    await command({ type: 'ai_rename_conversation', id: conversation, title: '점검: ' + task.name }).catch(() => {});
  } catch (error) {
    outcome.failure = error instanceof CheckFailure ? error.message : String(error && error.stack || error);
    if (conversation) Object.assign(outcome, summarize(await rowsOf(command, conversation).catch(() => [])));
  } finally {
    if (task.options) {
      const back = Object.fromEntries(Object.keys(task.options).map(key => [key, null]));
      const reply = await command({ type: 'ai_permission_settings_set', ...back }).catch(() => ({ ok: false }));
      if (!reply.ok) outcome.optionsNotPutBack = true;
    }
  }
  outcome.elapsedMs = Date.now() - started;
  try { outcome.passed = !outcome.failure && !outcome.interrupted && outcome.status === 'idle' && !!task.judge(outcome); } catch { outcome.passed = false; }
  return outcome;
}

async function run(project, profile, budget, only, keep, wantedModel, share) {
  const report = { status: 'failed', started: new Date().toISOString(), budget, tasks: [], modelCalls: 0 };
  check(fs.existsSync(path.join(profile, 'naru', 'ai', 'openai', 'account.dpapi')), 'The profile has no ChatGPT sign-in: ' + profile);
  check(!profileInUse(profile), 'The profile is in use by a running Naru. Close it first: ' + profile);
  const pages = await startPages();
  let record;
  let page;
  const made = [];
  try {
    const port = await A.reservePort();
    record = startApp(project, profile, port);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 40_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    const ai = async () => (await A.stateOf(page)).ai;
    const command = body => A.commandOf(page, body);
    const session = async () => (await ai()).session || null;
    const dir = path.join(project, 'cef-host', 'realuse-evidence');
    fs.mkdirSync(dir, { recursive: true });
    const shot = async name => {
      const png = await page.send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(path.join(dir, name + '.png'), Buffer.from(png.data, 'base64'));
    };
    const upload = (name, type, bytes) => page.evaluate(`(async () => {
      const headers = { 'content-type': ${JSON.stringify(type)}, 'x-naru-file-name': encodeURIComponent(${JSON.stringify(name)}) };
      const reply = await fetch(${JSON.stringify(A.API + '/v1/attach-file')}, { method: 'POST', cache: 'no-store', headers, body: ${bytes} });
      let json = null;
      try { json = await reply.json(); } catch { /* not JSON */ }
      return { status: reply.status, json };
    })()`);

    await command({ type: 'ai_status' }).catch(() => {});
    const info = await until('Account state', async () => {
      const s = await ai();
      const item = (s.providers || []).find(entry => entry.provider === PROVIDER);
      return item && (item.connected === true || item.detail || item.available === false) ? item : null;
    }, 60_000, POLL_MS).catch(() => null);
    check(info && info.connected === true, 'The ChatGPT account is not connected in this profile: ' + JSON.stringify(info));
    let state = await ai();
    if (state.provider !== PROVIDER) await command({ type: 'ai_select', provider: PROVIDER, model: '' });
    state = await until('Models', async () => {
      const s = await ai();
      return s.provider === PROVIDER && Array.isArray(s.models) && s.models.length && s.model ? s : null;
    }, 60_000, POLL_MS);
    report.models = state.models.map(item => item.id);
    // What the model list says each model takes (docs/CEF_R9_SESSIONS.md, 4).
    report.modelInfo = state.models.map(item => ({ id: item.id, thinking_levels: item.thinking_levels ?? null,
      default_thinking_level: item.default_thinking_level ?? null, supports_fast_mode: item.supports_fast_mode ?? null }));
    report.modelBefore = state.model;
    if (wantedModel && wantedModel !== state.model) {
      check(report.models.includes(wantedModel), 'The model is not offered: ' + wantedModel);
      await command({ type: 'ai_select', provider: PROVIDER, model: wantedModel });
      state = await until('Model selected', async () => { const s = await ai(); return s.model === wantedModel ? s : null; }, 20_000, POLL_MS);
    }
    report.model = state.model;
    check(state.agent_settings, 'The new runtime is not on (no ai.agent_settings in the state)');
    report.permissionMode = state.agent_settings.default_permission_mode;
    const send = { type: 'ai_send', provider: PROVIDER, model: state.model };
    const app = { ai, command, session, shot, upload, port };

    for (const task of tasks(pages.origin)) {
      if (only ? !only.includes(task.name) : task.extra) continue;
      if (share) task.calls = Math.min(task.calls, share);
      if (report.modelCalls + task.calls > budget) { report.tasks.push({ name: task.name, skipped: 'budget' }); continue; }
      const outcome = await runTask(app, task, send, pages);
      if (outcome.conversation) made.push(outcome.conversation);
      report.modelCalls += outcome.modelCalls || 0;
      report.tasks.push(outcome);
      console.log((outcome.passed ? 'ok   ' : 'NOT  ') + task.name + ' calls=' + (outcome.modelCalls || 0) + ' ' + Math.round(outcome.elapsedMs / 1000) + 's'
        + (outcome.interrupted ? ' interrupted:' + outcome.interrupted : '') + (outcome.failure ? ' ' + outcome.failure.slice(0, 120) : ''));
    }
    // The model the profile had selected is put back, and the conversations of the check go.
    if (report.modelBefore && report.modelBefore !== report.model) await command({ type: 'ai_select', provider: PROVIDER, model: report.modelBefore }).catch(() => {});
    if (!keep) {
      report.deleted = 0;
      for (const id of made) {
        const reply = await command({ type: 'ai_delete_conversation', id }).catch(() => ({ ok: false }));
        if (reply.ok) report.deleted++;
      }
    }
    report.status = 'finished';
  } catch (error) {
    report.failure = error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error);
  } finally {
    page?.close();
    report.cleanExit = await stopApp(record);
    await pages.close();
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const profile = argument('--profile');
  if (!profile) {
    console.error('usage: node tests/cef-realuse-live.cjs --profile <dir> [--budget 50] [--only a,b] [--keep] [--model <id>]');
    process.exitCode = 2;
    return;
  }
  const only = argument('--only') ? argument('--only').split(',') : null;
  const report = await run(project, path.resolve(profile), Number(argument('--budget') || 50), only, process.argv.includes('--keep'), argument('--model'), Number(argument('--share') || 0));
  const dir = path.join(project, 'cef-host', 'realuse-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, 'realuse-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  const done = report.tasks.filter(task => !task.skipped);
  console.log(report.status.toUpperCase() + (report.failure ? ' ' + report.failure : '') + ' tasks=' + done.length + ' passed=' + done.filter(task => task.passed).length
    + ' modelCalls=' + report.modelCalls + '/' + report.budget + ' -> ' + path.relative(project, file));
  if (report.status !== 'finished') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
