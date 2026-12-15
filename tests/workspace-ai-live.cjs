'use strict';
// Explicit --run sends two real requests through the already-started Naru shell.
// The runner checks process ownership and uses only DOM observations and UI input.
const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { Cdp, until } = require('./native-smoke.cjs');

const PROJECT = '나루 0.3 연결 시험';
const TITLE = '프로젝트 지침 확인';
const INSTRUCTIONS = '사용자가 연결 시험 답변을 요청하면 정확히 나루 프로젝트 지침 확인 이라고만 답하세요.';
const PROMPT = '프로젝트 지침에 지정된 연결 시험 답변을 작성해 주세요.';
const MARKER = '나루 프로젝트 지침 확인';
const OPENAI = 'openai-codex';
const CLAUDE = 'claude-code';
const PREFERRED_MODEL = 'gpt-6.1-sol';
const PROVIDER_LABELS = { [OPENAI]: 'ChatGPT', [CLAUDE]: 'Claude' };
const SHELL_URL = 'https://naru.localhost/shell';
const RESPONSE_TIMEOUT = 200000;
const LIMITATIONS = [
  'Each provider receives the project instructions in a fresh conversation; browser tools and remote execution are not exercised.',
  'Restart persistence is checked separately.',
];

class CheckFailure extends Error {
  constructor(message, status = 'failed') {
    super(message);
    this.status = status;
  }
}

function check(condition, message, status) {
  if (!condition) throw new CheckFailure(message, status);
}

async function wait(label, predicate, timeout = 15000) {
  try {
    return await until(label, predicate, timeout);
  } catch {
    throw new CheckFailure(label + ' did not complete within the test timeout');
  }
}

function readOwnership(project) {
  const filename = path.join(project, '.tools', 'ai-live-check.json');
  const expectedApp = path.join(project, 'target', 'debug', 'naru-browser.exe');
  const expectedProfile = path.join(project, 'profile');
  let record;
  try { record = JSON.parse(fs.readFileSync(filename, 'utf8')); }
  catch { throw new CheckFailure('Start the owned debug app with ai-live-check.cjs start first', 'blocked'); }
  check(record && typeof record.app === 'string' && typeof record.profile === 'string'
    && Number.isSafeInteger(record.pid) && record.pid > 0 && record.pid <= 0x7fffffff
    && typeof record.ticks === 'string' && /^\d{17,19}$/.test(record.ticks)
    && Array.isArray(record.ports) && record.ports.length === 2
    && Number.isInteger(record.ports[0]) && record.ports[0] >= 1 && record.ports[0] <= 65534
    && record.ports[1] === record.ports[0] + 1, 'The debug ownership record is invalid', 'blocked');
  let matchingPaths = false;
  try {
    matchingPaths = fs.realpathSync(record.app).toLowerCase() === fs.realpathSync(expectedApp).toLowerCase()
      && fs.realpathSync(record.profile).toLowerCase() === fs.realpathSync(expectedProfile).toLowerCase();
  } catch { /* The recorded target is missing. */ }
  check(matchingPaths, 'The ownership record points outside the expected debug executable or profile', 'blocked');
  return record;
}

function verifyProcess(record) {
  // Keep the PowerShell command fixed. Process data is passed as environment values.
  const script = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_QA_OWNER_PID); if($p.Path -ine $env:NARU_QA_OWNER_EXE){exit 2}; if($p.StartTime.ToUniversalTime().Ticks.ToString() -cne $env:NARU_QA_OWNER_TICKS){exit 3}";
  const result = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
    encoding: 'utf8', windowsHide: true, timeout: 5000,
    env: {
      ...process.env,
      NARU_QA_OWNER_PID: String(record.pid),
      NARU_QA_OWNER_EXE: fs.realpathSync(record.app),
      NARU_QA_OWNER_TICKS: record.ticks,
    },
  });
  check(result.status === 0, 'The recorded debug process identity could not be verified', 'blocked');
}

async function attach(record) {
  verifyProcess(record);
  const port = record.ports[0];
  const shell = await wait('Owned WebView2 shell', async () => {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(1000) });
    if (!response.ok) return false;
    const targets = await response.json();
    const target = targets.find(item => item.type === 'page' && item.url === SHELL_URL && item.webSocketDebuggerUrl);
    if (!target) return false;
    const candidate = await Cdp.connect(target, [port]);
    try {
      if (await candidate.evaluate("location.href === 'https://naru.localhost/shell' && !!document.querySelector('#feature-ai:enabled')")) return candidate;
    } catch { /* Retry while the shell initializes. */ }
    candidate.close();
    return false;
  });
  try {
    verifyProcess(record);
    return shell;
  } catch (error) {
    shell.close();
    throw error;
  }
}

async function key(shell, name, windowsVirtualKeyCode) {
  const event = { key: name, code: name, windowsVirtualKeyCode };
  await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', ...event });
  await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', ...event });
}

function element(id) {
  return 'document.getElementById(' + JSON.stringify(id) + ')';
}

async function openDetails(shell, id) {
  if (!(await shell.evaluate(element(id) + '.open'))) await shell.click('#' + id + ' > summary');
  await wait('Open ' + id, () => shell.evaluate(element(id) + '.open'));
}

async function selectOption(shell, id, target) {
  const select = element(id);
  const state = () => shell.evaluate('(() => { const e=' + select + '; return { disabled:e.disabled, value:e.value, options:[...e.options].filter(o=>!o.disabled).map(o=>o.value) }; })()');
  const before = await wait('Enabled ' + id, async () => {
    const info = await state();
    return !info.disabled && info.options.includes(target) && info;
  });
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

async function modelOptions(shell, provider) {
  // The native provider select changes before the host renders the corresponding model list.
  // The composer hint is derived from the host's current provider in that same render.
  return wait('Available model options for ' + provider, () => shell.evaluate('(() => {'
    + 'const selected=document.getElementById("ai-provider").value;'
    + 'const hint=document.getElementById("ai-send-hint").textContent;'
    + 'if(selected!==' + JSON.stringify(provider) + ' || !hint.startsWith(' + JSON.stringify(PROVIDER_LABELS[provider] + '로 메시지') + ')) return null;'
    + 'const e=document.getElementById("ai-model");'
    + 'const values=[...e.options].filter(o=>!o.disabled && o.value).map(o=>o.value);'
    + 'return !e.disabled && values.includes(e.value) ? { selected:e.value, values } : null;'
    + '})()'));
}

function existingProjectId(shell) {
  return shell.evaluate('(() => {'
    + 'const select=document.getElementById("ai-project-select");'
    + 'const matches=[...select.options].filter(o=>o.textContent===' + JSON.stringify(PROJECT) + ');'
    + 'return matches.length===1 && select.value===matches[0].value'
    + ' && document.getElementById("ai-project-instructions").value===' + JSON.stringify(INSTRUCTIONS)
    + ' ? matches[0].value : null;'
    + '})()');
}

function resumeEvidence(reportFile) {
  let previous;
  try { previous = JSON.parse(fs.readFileSync(reportFile, 'utf8')); }
  catch { throw new CheckFailure('A previous live-check report is required for Claude resume', 'blocked'); }
  const first = previous?.turns?.[0];
  check(['failed', 'blocked'].includes(previous?.status)
    && previous.project === PROJECT && previous.title === TITLE && previous.instructions === INSTRUCTIONS
    && previous.prompt === PROMPT && previous.expectedReply === MARKER
    && previous.historyPreservedOnProviderChange === true
    && first?.provider === OPENAI && typeof first.model === 'string' && /^[a-zA-Z0-9_.:-]{1,120}$/.test(first.model)
    && first.terminal === true && first.markerMatched === true
    && !previous.turns.some(turn => turn?.provider === CLAUDE && turn.terminal && turn.markerMatched),
  'The previous report does not contain a completed ChatGPT turn and provider-change history check awaiting Claude', 'blocked');
  return {
    started: typeof previous.started === 'string' && /^\d{4}-\d{2}-\d{2}T[\d:.]+Z$/.test(previous.started) ? previous.started : undefined,
    turns: [{ provider: OPENAI, model: first.model, terminal: true, markerMatched: true }],
    historyPreservedOnProviderChange: true,
    attemptErrors: [...(Array.isArray(previous.attemptErrors) ? previous.attemptErrors : []), previous.failure].filter(Boolean),
  };
}

function activeConversationMatches(conversationId) {
  return 'document.querySelector("#ai-conversation-list .ai-conversation-row[aria-current=true]")?.closest("li").dataset.id==='
    + JSON.stringify(conversationId);
}

async function firstTurnRetained(shell, conversationId) {
  return shell.evaluate('(() => {'
    + 'if(!(' + activeConversationMatches(conversationId) + ')) return false;'
    + 'const [user,answer]=document.querySelectorAll("#ai-messages .ai-message");'
    + 'return !!answer && user.classList.contains("is-user") && !answer.classList.contains("is-user")'
    + ' && user.querySelector(".message-text").textContent===' + JSON.stringify(PROMPT)
    + ' && answer.querySelector(".message-text").textContent.trim()===' + JSON.stringify(MARKER)
    + ' && user.querySelector(".message-status").hidden && answer.querySelector(".message-status").hidden;'
    + '})()');
}

async function ensureTestConversation(shell, projectId, conversationId, expectedCount) {
  const actual = await shell.evaluate("(() => { const row=document.querySelector('#ai-conversation-list .ai-conversation-row[aria-current=true]'); return { id:row?.closest('li').dataset.id, project:document.getElementById('ai-assign-project').value, context:!document.getElementById('ai-context').hidden, count:document.querySelectorAll('#ai-messages .ai-message').length }; })()");
  check(actual.id === conversationId && actual.project === projectId, 'The test conversation is no longer active');
  check(!actual.context && actual.count === expectedCount, 'The test conversation contains unexpected messages or an attached page');
}

async function sendTurn(shell, report, projectId, conversationId, provider, model, expectedCount) {
  await ensureTestConversation(shell, projectId, conversationId, expectedCount);
  const selected = await shell.evaluate("({provider:document.getElementById('ai-provider').value,model:document.getElementById('ai-model').value})");
  check(selected.provider === provider && selected.model === model, 'The requested provider and model are not selected');
  const turn = { provider, model, terminal: false, markerMatched: false };
  report.turns.push(turn);
  await shell.fill('#ai-prompt', PROMPT);
  check(await shell.evaluate(element('ai-prompt') + '.value === ' + JSON.stringify(PROMPT)), 'The test prompt was not entered exactly');
  await shell.click('#ai-send');
  const result = await wait(provider + ' terminal response', () => shell.evaluate('(() => {'
    + 'if(!(' + activeConversationMatches(conversationId) + ')) return {terminal:false,failed:true};'
    + "if(!document.getElementById('ai-cancel').hidden) return null;"
    + "const items=document.querySelectorAll('#ai-messages .ai-message');"
    + "const failed=!document.getElementById('ai-error').hidden || !document.getElementById('ai-workspace-error').hidden;"
    + 'if(items.length !== ' + (expectedCount + 2) + ') return failed ? {terminal:false,failed:true} : null;'
    + 'const user=items[' + expectedCount + '], answer=items[' + (expectedCount + 1) + '];'
    + "const userMatches=user.classList.contains('is-user') && user.querySelector('.message-text').textContent===" + JSON.stringify(PROMPT) + ';'
    + "const markerMatched=!answer.classList.contains('is-user') && answer.querySelector('.message-text').textContent.trim()===" + JSON.stringify(MARKER) + ';'
    + "return {terminal:true,failed:failed || !answer.querySelector('.message-status').hidden,userMatches,markerMatched};"
    + '})()'), RESPONSE_TIMEOUT);
  turn.terminal = result.terminal;
  turn.markerMatched = result.markerMatched === true;
  check(result.terminal && !result.failed && result.userMatches, provider + ' did not complete the test request successfully');
  check(turn.markerMatched, provider + ' completed without the expected marker');
}

async function main() {
  const args = process.argv.slice(2);
  if (args.length === 0 || (args.length === 1 && args[0] === '--list')) {
    console.log(JSON.stringify({
      run: 'node tests/workspace-ai-live.cjs --run',
      resumeClaude: 'node tests/workspace-ai-live.cjs --resume-claude',
      prerequisites: 'Owned Naru debug app and two existing subscription connections',
      project: PROJECT, title: TITLE, providers: [OPENAI, CLAUDE], expectedReply: MARKER,
      report: 'evidence/workspace-ai-live-v03.json', limitations: LIMITATIONS,
    }, null, 2));
    return;
  }
  check(args.length === 1 && ['--run', '--resume-claude'].includes(args[0]), 'Usage: node tests/workspace-ai-live.cjs [--list | --run | --resume-claude]');
  const resume = args[0] === '--resume-claude';
  check(process.platform === 'win32' && Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function', 'Windows and Node.js 22+ are required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const reportFile = path.join(project, 'evidence', 'workspace-ai-live-v03.json');
  const report = {
    started: new Date().toISOString(), project: PROJECT, title: TITLE,
    instructions: INSTRUCTIONS, prompt: PROMPT, expectedReply: MARKER,
    turns: [], status: 'failed', limitations: LIMITATIONS,
  };
  let shell, stage = 'ownership', preserveReport = resume && fs.existsSync(reportFile);
  try {
    if (resume) {
      stage = 'Claude resume evidence';
      Object.assign(report, resumeEvidence(reportFile), { resumed: new Date().toISOString() });
      preserveReport = false;
    }
    stage = 'ownership';
    shell = await attach(readOwnership(project));
    stage = 'account preflight';
    if (await shell.evaluate(element('ai-panel') + '.hidden')) await shell.click('#feature-ai');
    await wait('Visible AI workspace', () => shell.evaluate("!document.getElementById('ai-panel').hidden && !document.getElementById('ai-workspace').hidden"));
    check(await shell.evaluate("document.getElementById('ai-cancel').hidden && document.getElementById('ai-login').hidden && document.getElementById('ai-workspace-error').hidden"), 'The AI workspace is busy or has a storage error', 'blocked');
    await wait('Ready AI workspace', () => shell.evaluate("!document.getElementById('ai-workspace').hidden && !document.getElementById('ai-new-conversation').disabled"));
    try {
      await wait('Both existing account connections', () => shell.evaluate("!document.getElementById('ai-disconnect-openai').hidden && !document.getElementById('ai-disconnect-claude').hidden"), 25000);
    } catch {
      const connected = await shell.evaluate("({openai:!document.getElementById('ai-disconnect-openai').hidden,claude:!document.getElementById('ai-disconnect-claude').hidden})");
      const missing = [connected.openai ? null : OPENAI, connected.claude ? null : CLAUDE].filter(Boolean);
      throw new CheckFailure('Existing subscription connection unavailable for ' + missing.join(', '), 'blocked');
    }

    let projectId, conversationId, claudeConversation;
    if (resume) {
      stage = 'Claude resume conversation preflight';
      projectId = await existingProjectId(shell);
      check(projectId, 'The test project and its exact instructions must already be selected', 'blocked');
      const conversations = await shell.evaluate('(() => {'
        + 'const list=[...document.querySelectorAll("#ai-conversation-list button.ai-conversation-row")];'
        + 'const first=list.filter(e=>e.title===' + JSON.stringify(TITLE + ' ChatGPT') + ');'
        + 'const active=list.find(e=>e.getAttribute("aria-current")==="true" && e.title==="새 대화");'
        + 'return {first:first.length===1 ? first[0].closest("li").dataset.id : null, active:active?.closest("li").dataset.id};'
        + '})()');
      conversationId = conversations.first;
      claudeConversation = conversations.active;
      check(conversationId && claudeConversation && conversationId !== claudeConversation,
        'The renamed ChatGPT conversation and a distinct empty active test conversation are required', 'blocked');
      await ensureTestConversation(shell, projectId, claudeConversation, 0);
      check(await shell.evaluate(element('ai-provider') + '.value === ' + JSON.stringify(CLAUDE)), 'The empty active test conversation must already use Claude', 'blocked');
    } else {
      stage = 'duplicate check';
      const matchesProject = '[...document.getElementById("ai-project-select").options].some(o=>o.textContent===' + JSON.stringify(PROJECT) + ')';
      if (await shell.evaluate(matchesProject)) {
        preserveReport = fs.existsSync(reportFile);
        throw new CheckFailure('The named test project already exists; no duplicate project or conversation was created', 'blocked');
      }

      stage = 'project and conversation creation';
      await openDetails(shell, 'ai-projects');
      await shell.click('#ai-create-project');
      await shell.fill('#ai-project-name', PROJECT);
      await shell.fill('#ai-project-instructions', INSTRUCTIONS);
      await shell.click('#ai-project-save');
      projectId = await wait('Named project and instructions saved', () => existingProjectId(shell));
      await openDetails(shell, 'ai-conversations');
      if (await shell.evaluate(element('ai-search') + ".value !== ''")) {
        check(await shell.evaluate("(() => { const e=document.getElementById('ai-search'); e.focus(); e.select(); return document.activeElement===e; })()"), 'Could not focus conversation search');
        await key(shell, 'Backspace', 8);
      }
      await shell.click('#ai-new-conversation');
      conversationId = await wait('New test conversation selected', () => shell.evaluate('(() => {'
        + 'const row=document.querySelector("#ai-conversation-list .ai-conversation-row[aria-current=true]");'
        + 'return row && document.getElementById("ai-assign-project").value===' + JSON.stringify(projectId) + ' && row.closest("li").dataset.id;'
        + '})()'));
      await ensureTestConversation(shell, projectId, conversationId, 0);

      stage = 'ChatGPT live turn';
      await openDetails(shell, 'ai-service-settings');
      await selectOption(shell, 'ai-provider', OPENAI);
      const openaiOptions = await modelOptions(shell, OPENAI);
      const openaiModel = openaiOptions.values.includes(PREFERRED_MODEL) ? PREFERRED_MODEL : openaiOptions.values[0];
      await selectOption(shell, 'ai-model', openaiModel);
      await sendTurn(shell, report, projectId, conversationId, OPENAI, openaiModel, 0);

      stage = 'Claude live turn and history retention';
      await selectOption(shell, 'ai-provider', CLAUDE);
      await modelOptions(shell, CLAUDE);
      await ensureTestConversation(shell, projectId, conversationId, 2);
      check(await firstTurnRetained(shell, conversationId), 'Changing provider altered the first two messages');
      report.historyPreservedOnProviderChange = true;
      await openDetails(shell, 'ai-conversation-actions');
      await shell.fill('#ai-title-input', TITLE + ' ChatGPT');
      await shell.click('#ai-rename-conversation');
      await wait('Renamed first conversation', () => shell.evaluate(element('ai-conversation-title') + '.textContent === ' + JSON.stringify(TITLE + ' ChatGPT')));
      await shell.click('#ai-new-conversation');
      claudeConversation = await wait('Fresh Claude conversation selected', () => shell.evaluate('(() => {'
        + 'const row=document.querySelector("#ai-conversation-list .ai-conversation-row[aria-current=true]");'
        + 'const id=row?.closest("li").dataset.id;'
        + 'return id && id!==' + JSON.stringify(conversationId) + ' ? id : null; })()'));
    }
    stage = 'Claude live turn';
    await openDetails(shell, 'ai-service-settings');
    const { selected: claudeModel } = await modelOptions(shell, CLAUDE);
    await sendTurn(shell, report, projectId, claudeConversation, CLAUDE, claudeModel, 0);
    report.conversationIds = [conversationId, claudeConversation];
    report.independentProjectInstructions = true;

    stage = 'conversation rename';
    await openDetails(shell, 'ai-conversation-actions');
    await shell.fill('#ai-title-input', TITLE + ' Claude');
    await shell.click('#ai-rename-conversation');
    await wait('Renamed test conversation', () => shell.evaluate(element('ai-conversation-title') + '.textContent === ' + JSON.stringify(TITLE + ' Claude')));
    report.status = 'passed';
  } catch (error) {
    report.status = error instanceof CheckFailure ? error.status : 'failed';
    report.failure = { stage, reason: error instanceof CheckFailure ? error.message : 'Unexpected UI or runtime error' };
    process.exitCode = report.status === 'blocked' ? 2 : 1;
  } finally {
    shell?.close();
    report.finished = new Date().toISOString();
    if (!preserveReport) fs.writeFileSync(reportFile, JSON.stringify(report, null, 2) + '\n');
    console.log(JSON.stringify({ status: report.status, report: reportFile, preservedPreviousReport: preserveReport, failure: report.failure }, null, 2));
  }
}

main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : 'Live check failed before a report could be written.');
  process.exitCode = 1;
});
