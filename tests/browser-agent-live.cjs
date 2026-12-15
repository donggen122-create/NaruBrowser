'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');
// OpenAI uses the debug app owned by ai-live-check.cjs. Claude launches an isolated debug app.
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const net = require('node:net');
const { randomBytes } = require('node:crypto');
const { once } = require('node:events');
const { spawn, spawnSync } = require('node:child_process');
const { setTimeout: delay } = require('node:timers/promises');
const { Cdp, until } = require('./native-smoke.cjs');

const CLAUDE = process.argv.slice(2).includes('--claude');
const PROVIDER = CLAUDE ? 'claude-code' : 'openai-codex';
const PROVIDER_NAME = CLAUDE ? 'Claude' : 'ChatGPT';
const MODEL = CLAUDE ? 'sonnet' : 'gpt-6.1-sol';
const SHELL_URL = 'https://naru.localhost/shell';
const TITLE = 'Naru browser agent test fixture';
const PROMPT = '먼저 list_tabs로 현재 탭을 확인한 다음 inspect_tab으로 그 탭의 페이지 내용을 읽어 주세요. 본문에 표시된 “Verification code” 값을 글자 그대로 답변에 포함해 주세요.';
const REPORTS = CLAUDE ? {
  success: 'evidence/claude-browser-agent-live-v05.json',
  cancel: 'evidence/claude-browser-agent-cancel-v05.json',
  close: 'evidence/claude-browser-agent-close-v05.json',
} : {
  success: 'evidence/browser-agent-live-v04.json',
  cancel: 'evidence/browser-agent-cancel-v04.json',
  close: 'evidence/browser-agent-close-v04.json',
};
const RESPONSE_TIMEOUT = 610_000;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const FIXED_ERROR_KINDS = {
  '나루 브라우저 도구만 활성화': 'init_permissions',
  '개인 구독을 확인': 'personal_subscription',
  '관리 정책': 'managed_policy',
  'Claude 브라우저 연결의 실행 권한': 'bridge_permissions',
  'Claude 브라우저 연결 시작 기한': 'bridge_startup_timeout',
  'Claude 브라우저 연결이 응답을 완료하기 전에 종료': 'bridge_closed',
  'Claude 브라우저 조사 종료 후 프로세스 또는 인증 파일 정리': 'agent_cleanup',
  'Claude 실행 프로세스의 종료를 확인': 'bridge_cleanup',
  'Claude 실행 종료와 임시 인증 파일 제거': 'bridge_cleanup_credential',
  'Claude 브라우저 연결을 유지': 'bridge_pipe',
  'Claude 브라우저 연결의 입출력이 멈췄': 'bridge_io_timeout',
  'Claude가 브라우저 도구 호출을 취소': 'bridge_peer_cancelled',
  '브라우저 도구 실행 결과를 기한 내 받지': 'bridge_host_reply',
  '브라우저 조사 실행 기한': 'run_deadline',
  '격리된 Claude 실행을 시작': 'cli_spawn',
  '공식 Claude CLI를 시작': 'cli_preflight_spawn',
  'Claude가 브라우저 조사 응답을 완료': 'cli_terminal',
  'Claude 실행 상태를 확인': 'cli_process_status',
  'Claude 출력이 허용 크기나 문자 형식': 'cli_preflight_output',
  'Claude에 브라우저 조사 메시지를 전달': 'cli_input',
  'Claude 브라우저 조사 입출력 처리를 시작': 'cli_pumps',
  'Claude 브라우저 조사 출력이 허용 크기': 'cli_output_limit',
  '공식 Claude Code CLI 실행 경로를 확인': 'cli_path',
  '공식 Claude Code CLI를 찾지': 'cli_missing',
  '나루 실행 경로를 확인': 'app_path',
  '나루 브라우저 연결 실행 파일': 'bridge_helper_missing',
  '브라우저 조사 요청이 취소': 'bridge_cancelled',
  'Claude 브라우저 조사 전용 경로를 확인': 'fixture_path',
  'Claude 브라우저 조사 전용 폴더를 만들지': 'fixture_directory',
  '나루 전용 인증 경로를 사용하지': 'auth_path',
  'Claude 로그인 상태를 확인': 'auth_status',
  'Claude 인증 경로 오류': 'auth_path',
  'Claude 구독 계정에 먼저 연결': 'auth_disconnected',
  'Claude 인증 잠금': 'auth_lock',
  'Claude 인증을 복원하지': 'auth_restore',
  'Claude 인증 복원 오류': 'auth_restore_format',
  'Claude 인증 파일을 읽지': 'auth_plain_read',
  'Claude 인증 파일 크기': 'auth_plain_size',
  'Claude 인증 파일 형식': 'auth_plain_format',
  'Claude 인증 파일을 지우지': 'auth_plain_remove',
  'Claude 인증 기록을 지우지': 'auth_sealed_remove',
  '나루 인증 파일을 읽지': 'auth_sealed_read',
  '나루 인증 파일 읽기': 'auth_sealed_read',
  '나루 인증 파일 크기': 'auth_sealed_size',
  '나루 인증 파일이 손상': 'auth_sealed_format',
  '인증 기록을 변환': 'auth_seal_format',
  'Windows 사용자 인증 저장소': 'auth_dpapi',
  '임시 인증 파일을 만들지': 'auth_seal_create',
  '인증 파일을 기록하지': 'auth_seal_write',
  '인증 파일 교체에 실패': 'auth_seal_replace',
  'AI 상태 잠금 오류': 'manager_lock',
  'AI 작업 잠금 오류': 'manager_worker_lock',
  'AI 작업 스레드를 시작': 'manager_worker_spawn',
  '진행 중인 AI 요청이나 로그인': 'manager_busy',
  '조사 기록을 저장하지 못했': 'journal_storage',
  'Claude 브라우저 조사 출력 형식': 'response_format',
  '응답 형식': 'response_format',
  '완료 확인 전': 'incomplete_response',
  '시간': 'timeout',
};

function debugExecutable(project) {
  return path.join(project, 'target', 'debug', 'naru-browser.exe');
}

class CheckFailure extends Error {
  constructor(message, status = 'failed') {
    super(message);
    this.status = status;
  }
}

function check(condition, message, status) {
  if (!condition) throw new CheckFailure(message, status);
}

async function wait(label, predicate, timeout = 15_000, status) {
  try { return await until(label, predicate, timeout); }
  catch { throw new CheckFailure(label + ' did not complete within the test timeout', status); }
}

function readOwnership(project) {
  let record;
  try { record = JSON.parse(fs.readFileSync(path.join(project, '.tools', 'ai-live-check.json'), 'utf8')); }
  catch { throw new CheckFailure('Start the owned debug app with ai-live-check.cjs start first', 'blocked'); }
  check(record && typeof record.app === 'string' && typeof record.profile === 'string'
    && Number.isSafeInteger(record.pid) && record.pid > 0 && record.pid <= 0x7fffffff
    && typeof record.ticks === 'string' && /^\d{17,19}$/.test(record.ticks)
    && Array.isArray(record.ports) && record.ports.length === 2
    && Number.isInteger(record.ports[0]) && record.ports[0] >= 1 && record.ports[0] <= 65534
    && record.ports[1] === record.ports[0] + 1, 'The debug ownership record is invalid', 'blocked');
  let pathsMatch = false;
  try {
    pathsMatch = fs.realpathSync(record.app).toLowerCase() === fs.realpathSync(debugExecutable(project)).toLowerCase()
      && fs.realpathSync(record.profile).toLowerCase() === fs.realpathSync(path.join(project, 'profile')).toLowerCase();
  } catch { /* A recorded path is unavailable. */ }
  check(pathsMatch, 'The debug ownership record points outside the expected executable or profile', 'blocked');
  return record;
}

function ownedProcessCommand(record, operation = '', timeout = 5000) {
  const script = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_AGENT_QA_PID); $null=$p.Handle; if($p.Path -ine $env:NARU_AGENT_QA_EXE){exit 2}; $ticks=$p.StartTime.ToUniversalTime().Ticks.ToString(); if($env:NARU_AGENT_QA_TICKS -and $ticks -cne $env:NARU_AGENT_QA_TICKS){exit 3}";
  return spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script + operation], {
    encoding: 'utf8', windowsHide: true, timeout,
    env: {
      ...process.env,
      NARU_AGENT_QA_PID: String(record.pid),
      NARU_AGENT_QA_EXE: fs.realpathSync(record.app),
      NARU_AGENT_QA_TICKS: record.ticks || '',
    },
  });
}

function verifyProcess(record) {
  const result = ownedProcessCommand(record);
  check(/^\d{17,19}$/.test(record.ticks) && result.status === 0,
    'The recorded debug process identity could not be verified', 'blocked');
}

function closeOwnedWindow(record) {
  verifyProcess(record);
  const result = ownedProcessCommand(record,
    '; if(!$p.CloseMainWindow()){exit 4}; if(!$p.WaitForExit(50000)){exit 5}; $p.ExitCode', 55_000);
  check(result.status === 0, 'The owned debug app did not accept a normal window close and exit');
  check(result.stdout.trim() === '0', 'The owned debug app exited with a nonzero code');
}

async function reserveTestPorts() {
  for (let attempt = 0; attempt < 24; attempt++) {
    const first = 20_000 + randomBytes(2).readUInt16BE() % 30_000;
    const listeners = [];
    try {
      for (const port of [first, first + 1]) {
        const server = net.createServer();
        server.listen(port, '127.0.0.1');
        await once(server, 'listening');
        listeners.push(server);
      }
      return [first, first + 1];
    } catch { /* Try the next loopback port pair. */ }
    finally { await Promise.all(listeners.map(server => new Promise(resolve => server.close(resolve)))); }
  }
  throw new CheckFailure('No loopback port pair was available for the owned debug app', 'blocked');
}

async function prepareClaudeProfile(project) {
  const app = fs.realpathSync(debugExecutable(project));
  const helper = path.join(path.dirname(app), 'naru-browser-mcp.exe');
  check(fs.existsSync(helper) && fs.lstatSync(helper).isFile(),
    'The debug Claude MCP companion is unavailable', 'blocked');
  const source = path.join(project, 'profile', 'ai', 'claude', 'credentials.dpapi');
  check(fs.existsSync(source) && fs.lstatSync(source).isFile()
    && fs.realpathSync(source).toLowerCase() === source.toLowerCase(),
  'The original Claude DPAPI credential blob is unavailable', 'blocked');
  const ports = await reserveTestPorts();
  const artifacts = path.join(project, 'artifacts');
  fs.mkdirSync(artifacts, { recursive: true });
  check(fs.realpathSync(artifacts).toLowerCase() === artifacts.toLowerCase(),
    'The fixture profile root resolves outside the project', 'blocked');
  const profile = fs.mkdtempSync(path.join(artifacts, 'qa-claude-agent-profile-'));
  const authDir = path.join(profile, 'ai', 'claude');
  fs.mkdirSync(authDir, { recursive: true });
  return { app, profile, ports, source, sealed: path.join(authDir, 'credentials.dpapi') };
}

async function startClaudeApp(record, project) {
  fs.copyFileSync(record.source, record.sealed, fs.constants.COPYFILE_EXCL);
  const temp = path.join(project, '.tools', 'temp');
  const child = spawn(record.app, ['--profile', record.profile], {
    cwd: project,
    windowsHide: true,
    stdio: 'ignore',
    env: {
      ...process.env,
      TEMP: temp,
      TMP: temp,
      NARU_TEST_CDP_PORT: String(record.ports[0]),
    },
  });
  record.child = child;
  await once(child, 'spawn');
  record.pid = child.pid;
  const result = ownedProcessCommand(record, '; $ticks');
  record.ticks = result.stdout?.trim() || '';
  check(result.status === 0, 'The Claude debug process identity could not be recorded', 'blocked');
  verifyProcess(record);
  fs.writeFileSync(path.join(record.profile, 'owned-process.json'), JSON.stringify({
    app: record.app, profile: record.profile, ports: record.ports, pid: record.pid, ticks: record.ticks,
  }, null, 2) + '\n', { flag: 'wx' });
}

function removeFixtureCredential(record) {
  if (!fs.existsSync(record.sealed)) return;
  check(fs.lstatSync(record.sealed).isFile()
    && fs.realpathSync(record.sealed).toLowerCase() === record.sealed.toLowerCase(),
  'The copied credential file identity could not be verified');
  fs.unlinkSync(record.sealed);
}

async function attach(record) {
  verifyProcess(record);
  const [port] = record.ports;
  const shell = await wait('Owned WebView2 shell with the agent controls', async () => {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(1000) });
    if (!response.ok) return null;
    const targets = await response.json();
    const target = Array.isArray(targets) && targets.find(item => item.type === 'page' && item.url === SHELL_URL && item.webSocketDebuggerUrl);
    if (!target) return null;
    const candidate = await Cdp.connect(target, [port]);
    try {
      if (await candidate.evaluate("location.href === 'https://naru.localhost/shell' && !!document.querySelector('#feature-ai:enabled') && !!document.querySelector('#ai-agent-mode')")) return candidate;
    } catch { /* The shell may still be initializing. */ }
    candidate.close();
    return null;
  }, 15_000, 'blocked');
  try {
    verifyProcess(record);
    return shell;
  } catch (error) {
    shell.close();
    throw error;
  }
}

function fixture() {
  const marker = 'NARU-' + randomBytes(12).toString('hex');
  const body = '<!doctype html><html lang="en"><meta charset="utf-8"><title>' + TITLE
    + '</title><main><h1>Browser agent fixture</h1><p>Verification code: <strong>'
    + marker + '</strong></p></main></html>';
  let served = false;
  const server = http.createServer((request, response) => {
    if (request.url !== '/browser-agent-test') { response.writeHead(404).end(); return; }
    if (request.method !== 'GET') { response.writeHead(405).end(); return; }
    response.writeHead(200, {
      'Content-Type': 'text/html; charset=utf-8',
      'Cache-Control': 'no-store',
      'Content-Security-Policy': "default-src 'none'",
      'X-Content-Type-Options': 'nosniff',
    });
    response.end(body, () => { served = true; });
  });
  return { marker, server, wasServed: () => served };
}

const dom = id => 'document.getElementById(' + JSON.stringify(id) + ')';
const activeConversation = 'document.querySelector("#ai-conversation-list .ai-conversation-row[aria-current=true]")?.closest("li").dataset.id';

async function key(shell, name, windowsVirtualKeyCode) {
  const event = { key: name, code: name, windowsVirtualKeyCode };
  await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', ...event });
  await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
}

async function openDetails(shell, id) {
  if (!(await shell.evaluate(dom(id) + '.open'))) await shell.click('#' + id + ' > summary');
  await wait('Open ' + id, () => shell.evaluate(dom(id) + '.open'));
}

async function selectOption(shell, id, target) {
  const select = dom(id);
  const state = () => shell.evaluate('(() => { const e=' + select
    + '; return { disabled:e.disabled, value:e.value, options:[...e.options].filter(o=>!o.disabled).map(o=>o.value) }; })()');
  const before = await wait('Enabled ' + id + ' with the requested option', async () => {
    const info = await state();
    return !info.disabled && info.options.includes(target) && info;
  }, 25_000, 'blocked');
  if (before.value === target) return;
  check(await shell.evaluate('(() => { const e=' + select + '; e.focus(); return document.activeElement === e; })()'), 'Could not focus ' + id);
  const index = before.options.indexOf(target);
  if (index === before.options.length - 1) {
    await key(shell, 'End', 35);
  } else {
    await key(shell, 'Home', 36);
    for (let next = 1; next <= index; next++) {
      await wait(id + ' keyboard selection', async () => (await state()).value === before.options[next - 1]);
      await key(shell, 'ArrowDown', 40);
    }
  }
  await wait(id + ' selection', async () => (await state()).value === target);
}

function fixtureIsActive(shell, url) {
  return shell.evaluate('document.querySelector("#tabs .tab-row.is-active .tab-select")?.title==='
    + JSON.stringify(TITLE + '\n' + url) + ' && document.querySelector(".toolbar").dataset.loading==="false"');
}

async function createConversation(shell) {
  await openDetails(shell, 'ai-conversations');
  await selectOption(shell, 'ai-project-select', '');
  await selectOption(shell, 'ai-conversation-filter', 'normal');
  if (await shell.evaluate(dom('ai-search') + ".value !== ''")) {
    check(await shell.evaluate("(() => { const e=document.getElementById('ai-search'); e.focus(); e.select(); return document.activeElement===e; })()"), 'Could not focus conversation search');
    await key(shell, 'Backspace', 8);
    await wait('Empty conversation search', () => shell.evaluate(dom('ai-search') + ".value === ''"));
  }
  const previous = await shell.evaluate(activeConversation);
  await shell.click('#ai-new-conversation');
  return wait('Fresh conversation without a project', async () => {
    const state = await shell.evaluate('({id:' + activeConversation + ', project:' + dom('ai-assign-project')
      + '.value, ready:!' + dom('ai-new-conversation') + '.disabled, empty:!document.querySelector("#ai-messages .ai-message")})');
    return UUID.test(state.id || '') && state.id !== previous && state.project === '' && state.ready && state.empty && state.id;
  });
}

function readProfileText(profile, segments, maxBytes) {
  const root = fs.realpathSync(profile);
  const resolved = fs.realpathSync(path.join(root, ...segments));
  const relative = path.relative(root, resolved);
  check(relative !== '..' && !relative.startsWith('..' + path.sep) && !path.isAbsolute(relative),
    'An expected metadata file resolves outside the owned profile');
  const info = fs.statSync(resolved);
  check(info.isFile() && info.size > 0 && info.size <= maxBytes, 'An expected metadata file has an invalid size');
  return fs.readFileSync(resolved, 'utf8');
}

function storedConversation(profile, id) {
  const workspace = readWorkspace(path.join(profile, 'ai', 'workspace.json'));
  return workspace.active_id === id && workspace.conversations.find(conversation => conversation.id === id);
}

async function terminalState(shell, conversationId, marker) {
  return shell.evaluate(`(() => {
    const e = id => document.getElementById(id);
    if ((${activeConversation}) !== ${JSON.stringify(conversationId)}) return { conversationChanged: true };
    if (!e('ai-cancel').hidden) return null;
    const messages = e('ai-messages').querySelectorAll('.ai-message');
    const [user, answer] = messages;
    const panelError = !e('ai-error').hidden;
    const workspaceError = !e('ai-workspace-error').hidden;
    const shellError = !e('feature-error').hidden;
    if (!answer && !panelError && !workspaceError && !shellError) return null;
    const errorText = e('ai-error').textContent;
    const httpCode = /HTTP ([1-5]\\d{2})/.exec(errorText)?.[1];
    const fixedError = Object.entries(${JSON.stringify(FIXED_ERROR_KINDS)})
      .find(([message]) => errorText.includes(message))?.[1];
    const errorKind = !panelError ? null : httpCode ? 'http_' + httpCode : fixedError ?? 'other';
    const tools = [...e('ai-agent-tools').children].map(row => row.textContent);
    return {
      finished: !!answer && answer.querySelector('.message-status').hidden
        && !e('ai-agent-status').hidden && e('ai-agent-status').textContent === '현재 탭 조사를 마쳤습니다.',
      cancelled: !!answer && !answer.querySelector('.message-status').hidden
        && answer.querySelector('.message-status').textContent === '응답이 중지되었습니다.'
        && !e('ai-agent-status').hidden && e('ai-agent-status').textContent === '현재 탭 조사를 중지했습니다.',
      controlsIdle: !e('ai-agent-mode').disabled && !e('ai-prompt').disabled && !e('ai-new-conversation').disabled,
      noAnswerText: messages.length === 2 && answer.querySelector('.message-text').textContent === '',
      toolCount: tools.length,
      panelError, workspaceError, shellError, errorKind,
      promptMatches: !!user && user.classList.contains('is-user')
        && user.querySelector('.message-text').textContent === ${JSON.stringify(PROMPT)},
      markerMatches: !!answer && answer.querySelector('.message-text').textContent.includes(${JSON.stringify(marker)}),
      authorMatches: !!answer && !answer.classList.contains('is-user')
        && answer.querySelector('strong').textContent === ${JSON.stringify(PROVIDER_NAME)}
        && answer.querySelector('strong').title === ${JSON.stringify(MODEL)},
      listTabsOk: tools.includes('선택된 탭 확인 · 완료'),
      inspectTabOk: tools.includes('페이지 내용 읽기 · 완료'),
    };
  })()`);
}

function readTurn(profile, conversationId) {
  const conversation = storedConversation(profile, conversationId);
  check(conversation && conversation.project_id === null && conversation.messages.length === 2, 'The saved conversation does not contain one isolated turn');
  const [user, answer] = conversation.messages;
  check(user.role === 'user' && user.status === 'complete' && user.author === null && user.text === PROMPT
    && answer.role === 'assistant' && typeof answer.text === 'string'
    && answer.author?.provider === PROVIDER && answer.author?.model === MODEL,
  'The saved turn does not contain the expected prompt and author');
  check(UUID.test(user.id) && UUID.test(answer.id) && user.id !== answer.id
    && UUID.test(answer.run_id) && user.run_id === answer.run_id && user.turn_id === user.id && answer.turn_id === user.id,
  'The saved turn does not have matching message and run metadata');
  return { userId: user.id, answerId: answer.id, runId: answer.run_id, status: answer.status, text: answer.text };
}

function verifyStoredTurn(profile, conversationId, marker, allowed = ['complete']) {
  const turn = readTurn(profile, conversationId);
  check(allowed.includes(turn.status), 'The saved turn has an unexpected terminal status');
  check(turn.status !== 'complete' || turn.text.includes(marker), 'The saved complete answer lacks the fixture marker');
  return turn;
}

function hasOnlyFields(object, fields) {
  return object && typeof object === 'object' && Object.keys(object).length === fields.length
    && fields.every(field => Object.hasOwn(object, field));
}

function verifyJournal(profile, conversationId, turn, marker, requireList = false) {
  const raw = readProfileText(profile, ['ai', 'runs', turn.runId + '.jsonl'], 256 * 1024);
  check(!raw.includes(marker) && !raw.includes(PROMPT) && raw.endsWith('\n'),
    'The run journal contains turn content or is incomplete');
  const [header, ...records] = raw.trimEnd().split('\n').map(line => JSON.parse(line));
  check(hasOnlyFields(header, ['version', 'run', 'conversation_id', 'user_message_id', 'assistant_message_id',
    'provider', 'model', 'scope', 'started_at_unix_ms'])
    && hasOnlyFields(header.run, ['run_id', 'run_epoch']) && hasOnlyFields(header.scope, ['tab_ids'])
    && header.version === 1 && header.run.run_id === turn.runId && Number.isSafeInteger(header.run.run_epoch)
    && header.run.run_epoch > 0 && header.conversation_id === conversationId
    && header.user_message_id === turn.userId && header.assistant_message_id === turn.answerId
    && header.provider === PROVIDER && header.model === MODEL && Array.isArray(header.scope.tab_ids)
    && header.scope.tab_ids.length === 1 && Number.isSafeInteger(header.scope.tab_ids[0])
    && Number.isSafeInteger(header.started_at_unix_ms),
  'The run journal header does not match the saved turn and selected tab scope');
  check(records.every((record, index) => hasOnlyFields(record, ['seq', 'event_id', 'event'])
    && record.seq === index + 1 && UUID.test(record.event_id) && record.event),
    'The run journal event metadata is invalid');
  const events = records.map(record => record.event);
  const terminals = events.filter(event => event.event === 'run_finished');
  const expected = turn.status === 'complete' ? 'completed' : 'cancelled';
  check(terminals.length === 1 && events.at(-1) === terminals[0] && terminals[0].status === expected,
    'The run journal does not end in one terminal event matching the saved turn');
  const successful = [];
  const calls = new Map();
  for (const event of events) {
    const call = calls.get(event.call_id);
    if (event.event === 'tool_proposed') {
      check(hasOnlyFields(event, ['event', 'call_id', 'tool', 'args_digest', 'fill_chars'])
        && UUID.test(event.call_id) && !call && ['list_tabs', 'inspect_tab'].includes(event.tool)
        && /^[a-f0-9]{64}$/.test(event.args_digest) && event.fill_chars === null, 'Invalid read tool proposal metadata');
      calls.set(event.call_id, { tool: event.tool, phase: 'proposed' });
    } else if (event.event === 'tool_dispatch_started') {
      check(hasOnlyFields(event, ['event', 'call_id']) && call?.phase === 'proposed', 'Invalid read tool dispatch metadata');
      call.phase = 'dispatched';
    } else if (event.event === 'tool_finished') {
      check(hasOnlyFields(event, ['event', 'call_id', 'summary']) && call?.phase === 'dispatched'
        && hasOnlyFields(event.summary, ['status', 'effect', 'error_code'])
        && event.summary.effect === 'none', 'A read tool result does not match a dispatch');
      call.phase = 'finished';
      if (event.summary.status === 'ok' && event.summary.error_code === null) successful.push(call.tool);
    } else if (event.event === 'model_step_completed') {
      check(hasOnlyFields(event, ['event', 'step']) && Number.isInteger(event.step), 'Invalid model step metadata');
    } else {
      check(event.event === 'run_finished' && hasOnlyFields(event, ['event', 'status']),
        'Unexpected event in the read-only run journal');
    }
  }
  check([...calls.values()].every(call => call.phase === 'finished'), 'The journal contains an unfinished tool call');
  if (requireList || expected === 'completed') {
    check(successful.includes('list_tabs'), 'The journal does not contain a successful list_tabs result');
  }
  if (expected === 'completed') {
    check(successful.indexOf('inspect_tab') > successful.indexOf('list_tabs'),
      'The journal does not contain successful read results in the requested order');
  }
  return { status: expected, records: records.length };
}

async function activeRunForControl(shell, profile, conversationId, requireList) {
  const observed = await wait(requireList ? 'Successful list_tabs during an active run' : 'Active run with its journal started', async () => {
    const state = await shell.evaluate(`(() => {
      if ((${activeConversation}) !== ${JSON.stringify(conversationId)}) return 'changed';
      const e = id => document.getElementById(id);
      if (e('ai-cancel').hidden || e('ai-cancel').disabled) {
        return e('ai-messages').querySelector('.ai-message') || !e('ai-error').hidden ? 'ended' : null;
      }
      if (e('ai-cancel').textContent !== '조사 중지') return 'changed';
      return ${requireList} && ![...e('ai-agent-tools').children].some(row => row.textContent === '선택된 탭 확인 · 완료')
        ? null : 'running';
    })()`);
    if (state !== 'running') return state && { state };
    const turn = readTurn(profile, conversationId);
    const raw = readProfileText(profile, ['ai', 'runs', turn.runId + '.jsonl'], 256 * 1024);
    const header = JSON.parse(raw.slice(0, raw.indexOf('\n')));
    return turn.status === 'streaming' && header.run?.run_id === turn.runId
      && header.conversation_id === conversationId && header.assistant_message_id === turn.answerId
      && { state, turn };
  }, requireList ? RESPONSE_TIMEOUT : 30_000);
  check(observed.state === 'running', 'The isolated agent run ended or changed before the requested action');
  return observed.turn;
}

async function cancelActiveRun(shell, record, conversationId, marker, report) {
  const active = await activeRunForControl(shell, record.profile, conversationId, CLAUDE);
  report.checks.activeRunAndJournalObserved = true;
  if (CLAUDE) report.checks.listTabsSucceededWhileRunning = true;
  await shell.click('#ai-cancel');
  report.checks.cancelClicked = true;
  const result = await wait('Cancelled agent terminal response', () => terminalState(shell, conversationId, marker), 60_000);
  check(result.cancelled && result.controlsIdle && result.promptMatches && result.authorMatches
    && !result.panelError && !result.workspaceError && !result.shellError, 'The cancelled run did not return the composer to idle');
  report.checks.cancelledUiAndIdleControls = true;
  const turn = verifyStoredTurn(record.profile, conversationId, marker, ['cancelled']);
  check(turn.runId === active.runId && turn.text === active.text && result.noAnswerText, 'The cancelled run published additional answer text');
  report.checks.savedTurnAndRunIdsMatch = true;
  if (CLAUDE) report.runId = turn.runId;
  const journal = verifyJournal(record.profile, conversationId, turn, marker, CLAUDE);
  report.checks.metadataJournalCancelled = true;

  await delay(1000);
  const settled = await terminalState(shell, conversationId, marker);
  const settledTurn = verifyStoredTurn(record.profile, conversationId, marker, ['cancelled']);
  const settledJournal = verifyJournal(record.profile, conversationId, settledTurn, marker);
  check(settled?.cancelled && settled.controlsIdle && settled.noAnswerText && settled.toolCount === result.toolCount
    && !settled.panelError && !settled.workspaceError && !settled.shellError
    && settledTurn.runId === turn.runId && settledTurn.text === turn.text && settledJournal.records === journal.records,
  'The cancelled run did not remain terminal without new output');
  report.checks.noNewOutputAfterCancellation = true;
  report.actualOutcome = journal.status;
}

async function closeDuringActiveRun(shell, record, conversationId, marker, report) {
  const active = await activeRunForControl(shell, record.profile, conversationId, true);
  report.checks.listTabsSucceededWhileRunning = true;
  closeOwnedWindow(record);
  report.checks.normalExit = true;
  const turn = verifyStoredTurn(record.profile, conversationId, marker, ['cancelled', 'complete']);
  check(turn.runId === active.runId, 'The turn on disk does not match the run observed before close');
  report.checks.savedTurnAndRunIdsMatch = true;
  if (CLAUDE) report.runId = turn.runId;
  const journal = verifyJournal(record.profile, conversationId, turn, marker, true);
  report.checks.metadataJournalTerminalMatchesWorkspace = true;
  report.actualOutcome = journal.status === 'completed' ? 'completion_won_close_race' : 'cancelled_during_close';
}

async function main() {
  const args = process.argv.slice(2);
  if (CLAUDE) args.splice(args.indexOf('--claude'), 1);
  const command = 'node tests/browser-agent-live.cjs' + (CLAUDE ? ' --claude' : '');
  if (!args.length || (args.length === 1 && args[0] === '--list')) {
    console.log(JSON.stringify({
      run: command + ' --run',
      cancel: command + ' --run --cancel',
      close: command + ' --run --close',
      prerequisites: CLAUDE ? 'Built debug app and MCP companion, connected Claude subscription DPAPI blob'
        : 'Owned Naru debug app with ChatGPT subscription connected and ' + MODEL + ' available',
      reports: REPORTS,
    }, null, 2));
    return;
  }
  check(args[0] === '--run' && (args.length === 1 || (args.length === 2 && ['--cancel', '--close'].includes(args[1]))),
    'Usage: node tests/browser-agent-live.cjs [--claude] [--list | --run [--cancel | --close]]');
  const variant = args[1]?.slice(2) || 'success';
  const reportName = REPORTS[variant];
  check(process.platform === 'win32' && Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function',
    'Windows and Node.js 22+ are required', 'blocked');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const report = { started: new Date().toISOString(), provider: PROVIDER, model: MODEL, status: 'failed', checks: {} };
  let record, shell, page, stage = 'ownership';
  try {
    record = CLAUDE ? await prepareClaudeProfile(project) : readOwnership(project);
    if (CLAUDE) await startClaudeApp(record, project);
    shell = await attach(record);
    report.checks.ownedDebugShell = true;
    if (CLAUDE) {
      const version = await shell.evaluate('navigator.userAgent.split("Chrome/")[1]?.split(" ")[0]');
      if (/^\d+\.\d+\.\d+\.\d+$/.test(version)) report.webview2ChromiumVersion = version;
    }

    stage = PROVIDER_NAME + ' preflight';
    if (await shell.evaluate(dom('ai-panel') + '.hidden')) await shell.click('#feature-ai');
    await wait('Ready AI workspace', () => shell.evaluate("!document.getElementById('ai-panel').hidden && !document.getElementById('ai-workspace').hidden && !document.getElementById('ai-new-conversation').disabled"), 15_000, 'blocked');
    check(await shell.evaluate("document.getElementById('ai-cancel').hidden && document.getElementById('ai-login').hidden && document.getElementById('ai-workspace-error').hidden"),
      'The AI workspace is busy or unavailable', 'blocked');
    const disconnect = dom('ai-disconnect-' + (CLAUDE ? 'claude' : 'openai'));
    await wait('Existing ' + PROVIDER_NAME + ' subscription connection', () => shell.evaluate('!' + disconnect + '.hidden'), 25_000, 'blocked');

    stage = 'fixture navigation';
    page = fixture();
    page.server.listen(0, '127.0.0.1');
    await once(page.server, 'listening');
    const url = 'http://127.0.0.1:' + page.server.address().port + '/browser-agent-test';
    const tabCount = await shell.evaluate("document.querySelectorAll('#tabs .tab-row').length");
    await shell.click('#new-tab');
    await wait('New tab selected', () => shell.evaluate("document.querySelectorAll('#tabs .tab-row').length===" + (tabCount + 1)
      + " && !!document.querySelector('#tabs .tab-row.is-active') && !document.getElementById('address').disabled"));
    await shell.address(url);
    await wait('Fixture loaded in the active tab', async () => page.wasServed() && await fixtureIsActive(shell, url));
    report.checks.syntheticFixtureLoaded = true;

    stage = 'new conversation and model';
    if (await shell.evaluate(dom('ai-panel') + '.hidden')) await shell.click('#feature-ai');
    const conversationId = await createConversation(shell);
    report.checks.freshConversation = true;
    await openDetails(shell, 'ai-service-settings');
    if (await shell.evaluate(dom('ai-agent-mode') + '.checked')) {
      await shell.click('#ai-agent-mode');
      await wait('Agent mode off for provider selection', () => shell.evaluate('!' + dom('ai-agent-mode') + '.checked && !' + dom('ai-agent-mode') + '.disabled'));
    }
    await selectOption(shell, 'ai-provider', PROVIDER);
    await wait('Host ' + PROVIDER_NAME + ' composer hint and available model', () => shell.evaluate(
      dom('ai-provider') + '.value===' + JSON.stringify(PROVIDER)
      + ' && ' + dom('ai-send-hint') + '.textContent.startsWith(' + JSON.stringify(PROVIDER_NAME + '로 메시지') + ') && !' + dom('ai-model') + '.disabled'
      + ' && [...' + dom('ai-model') + '.options].some(o=>!o.disabled && o.value===' + JSON.stringify(MODEL) + ')'),
    25_000, 'blocked');
    await selectOption(shell, 'ai-model', MODEL);
    await wait('Persisted ' + PROVIDER_NAME + ' model on the empty conversation', () => {
      const saved = storedConversation(record.profile, conversationId);
      return saved && saved.provider === PROVIDER && saved.model === MODEL && saved.project_id === null && saved.messages.length === 0;
    });
    report.checks.hostModelSelected = true;

    stage = 'agent mode and send';
    await shell.click('#ai-agent-mode');
    await wait('Host-confirmed current-tab agent mode', () => shell.evaluate(dom('ai-agent-mode') + '.checked && !'
      + dom('ai-agent-mode') + '.disabled && ' + dom('ai-context') + '.hidden && '
      + dom('ai-send') + '.textContent==="조사 시작" && '
      + dom('ai-send-hint') + '.textContent===' + JSON.stringify(PROVIDER_NAME + '로 질문을 보내 현재 탭을 조사합니다.')));
    report.checks.agentModeNoAttachment = true;
    await shell.fill('#ai-prompt', PROMPT);
    verifyProcess(record);
    check(await fixtureIsActive(shell, url), 'The synthetic fixture is no longer the active tab');
    check(await shell.evaluate('(' + activeConversation + ')===' + JSON.stringify(conversationId)
      + ' && ' + dom('ai-assign-project') + '.value==="" && !document.querySelector("#ai-messages .ai-message")'
      + ' && ' + dom('ai-agent-mode') + '.checked && ' + dom('ai-context') + '.hidden'
      + ' && ' + dom('ai-provider') + '.value===' + JSON.stringify(PROVIDER)
      + ' && ' + dom('ai-model') + '.value===' + JSON.stringify(MODEL)
      + ' && ' + dom('ai-prompt') + '.value===' + JSON.stringify(PROMPT) + ' && !' + dom('ai-send') + '.disabled'),
    'The isolated fixture conversation is no longer ready for submission');
    await shell.click('#ai-send');
    report.checks.submitted = true;

    if (variant === 'cancel') {
      stage = 'cancel active run and verify terminal';
      await cancelActiveRun(shell, record, conversationId, page.marker, report);
      report.status = 'passed';
      return;
    }
    if (variant === 'close') {
      stage = 'normal window close during active run';
      await closeDuringActiveRun(shell, record, conversationId, page.marker, report);
      report.status = 'passed';
      return;
    }

    stage = 'terminal response and tool statuses';
    const result = await wait(PROVIDER_NAME + ' agent terminal response', () => terminalState(shell, conversationId, page.marker), RESPONSE_TIMEOUT);
    Object.assign(report.checks, {
      completed: result.finished === true, unchangedPrompt: result.promptMatches === true,
      answerContainsFixtureMarker: result.markerMatches === true,
      [CLAUDE ? 'claudeAuthor' : 'chatGptAuthor']: result.authorMatches === true,
      listTabsSucceeded: result.listTabsOk === true, inspectTabSucceeded: result.inspectTabOk === true,
    });
    if (result.errorKind) report.providerErrorKind = result.errorKind;
    check(!result.conversationChanged && !result.panelError && !result.workspaceError && !result.shellError
      && result.finished && result.promptMatches, 'The agent did not complete the isolated test turn');
    check(result.markerMatches && result.authorMatches && result.listTabsOk && result.inspectTabOk,
      'The terminal turn is missing the fixture marker, author, or successful tool statuses');

    stage = 'stored turn and run journal';
    verifyProcess(record);
    const turn = verifyStoredTurn(record.profile, conversationId, page.marker);
    report.checks.savedTurnAndRunIdsMatch = true;
    if (CLAUDE) report.runId = turn.runId;
    verifyJournal(record.profile, conversationId, turn, page.marker);
    report.checks.metadataJournalCompleted = true;
    report.status = 'passed';
  } catch (error) {
    report.status = error instanceof CheckFailure ? error.status : 'failed';
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'The test stage raised an unexpected error' };
    process.exitCode = 1;
  } finally {
    shell?.close();
    if (CLAUDE && record) {
      try {
        if (record.pid && !report.checks.normalExit && record.child.exitCode === null) {
          closeOwnedWindow(record);
          report.checks.normalExit = true;
        }
        check(!fs.existsSync(path.join(record.profile, 'ai', 'claude', '.credentials.json')),
          'The fixture left a materialized Claude credential file');
        removeFixtureCredential(record);
        report.checks.fixtureCredentialRemoved = true;
      } catch {
        report.status = 'failed';
        report.cleanupFailure = 'Owned app exit or isolated credential cleanup could not be confirmed';
        process.exitCode = 1;
      }
    }
    if (page?.server.listening) {
      const closing = new Promise(resolve => page.server.close(resolve));
      page.server.closeAllConnections();
      await closing;
    }
    report.finished = new Date().toISOString();
    fs.mkdirSync(path.dirname(path.join(project, reportName)), { recursive: true });
    fs.writeFileSync(path.join(project, reportName), JSON.stringify(report, null, 2) + '\n');
    console.log(JSON.stringify(report, null, 2));
  }
}

if (require.main === module) {
  main().catch(error => {
    console.error(error instanceof CheckFailure ? error.message : 'Could not run or save the live browser agent check');
    process.exitCode = 1;
  });
}
