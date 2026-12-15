'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');
// Native WebView2 QA. With no arguments, this file only prints the test plan.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const { execFile, spawn } = require('node:child_process');
const { promisify } = require('node:util');
const { Cdp, until } = require('./native-smoke.cjs');

const SHELL_URL = 'https://naru.localhost/shell';
const CHECKS = [
  'Fixture restoration of historical messages, an unavailable model and interrupted output',
  'Service/model selection changes preserve the fixture conversation',
  'Project creation and editing, conversation creation, naming and assignment',
  'Conversation search by title and fixture message body',
  'Archive and restore through the conversation list',
  'Project deletion detaches conversations and preserves messages',
  'Graceful close and restart restore the active conversation',
  'Conversation deletion requires confirmation and updates storage',
  'Malformed workspace disables editing and preserves exact source bytes',
];
const LIMITS = [
  'Fixture messages are synthetic; no account login, AI send or network response is tested.',
  'The offline service selector changes the saved model selection. Changing models within one connected service requires a separate live check.',
];
const PROJECT_NAME = '작업공간 QA';
const UPDATED_PROJECT_NAME = '작업공간 QA 편집';
const PROJECT_INSTRUCTIONS = '한국어로 요약합니다.';
const UPDATED_INSTRUCTIONS = '한국어로 세 문장 이내로 요약합니다.';
const FIXTURE_TITLE = '복원용 대화';
const FIXTURE_MODEL = 'workspace-fixture-model';
const FIXTURE_PROMPT = '본문검색 표식이 있는 테스트 질문';
const FIXTURE_REPLY = '재시작 시험용 부분 응답';
const CREATED_TITLE = '편집한 작업계획';
const exec = promisify(execFile);

async function reservePorts() {
  for (let attempt = 0; attempt < 40; attempt++) {
    const base = 20000 + Math.floor(Math.random() * 30000);
    const servers = [];
    try {
      for (const port of [base, base + 1]) {
        const server = net.createServer();
        servers.push(server);
        await new Promise((resolve, reject) => {
          server.once('error', reject);
          server.listen(port, '127.0.0.1', resolve);
        });
      }
      return [base, base + 1];
    } catch { /* Try another adjacent pair. */ }
    finally { await Promise.all(servers.map(server => new Promise(resolve => server.close(resolve)))); }
  }
  throw new Error('Could not reserve two loopback debug ports');
}

async function targets(port) {
  try {
    const response = await fetch('http://127.0.0.1:' + port + '/json/list', { signal: AbortSignal.timeout(1000) });
    if (!response.ok) return [];
    const items = await response.json();
    return Array.isArray(items) ? items : [];
  } catch { return []; }
}

function workspaceFile(profile) {
  return path.join(profile, 'ai', 'workspace.json');
}

function writeFixture(profile, bytes) {
  fs.mkdirSync(profile);
  fs.mkdirSync(path.join(profile, 'ai'));
  fs.writeFileSync(workspaceFile(profile), bytes, { flag: 'wx' });
}

function restoredFixture(id) {
  const now = Date.now();
  return {
    version: 1,
    projects: [],
    active_id: id,
    conversations: [{
      id, title: FIXTURE_TITLE, project_id: null,
      provider: 'openai-codex', model: FIXTURE_MODEL,
      messages: [
        { role: 'user', text: FIXTURE_PROMPT, status: 'complete' },
        { role: 'assistant', text: FIXTURE_REPLY, status: 'streaming' },
      ],
      archived: false, created_at: now, updated_at: now,
    }],
  };
}

async function main() {
  const args = process.argv.slice(2);
  if (!args.length || (args.length === 1 && args[0] === '--list')) {
    console.log(JSON.stringify({ checks: CHECKS, limitations: LIMITS, run: 'node tests/workspace-smoke.cjs --run' }, null, 2));
    return;
  }
  assert.equal(args.shift(), '--run', 'Usage: node tests/workspace-smoke.cjs [--list | --run [--app PATH] [--timeout-ms NUMBER]]');
  assert(process.platform === 'win32', 'Workspace smoke requires Windows');
  assert(Number(process.versions.node.split('.')[0]) >= 22 && typeof WebSocket === 'function', 'Node.js 22+ is required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  let app = path.join(project, 'target', 'debug', 'naru-browser.exe');
  let timeout = 30000;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--app' && args[i + 1]) app = path.resolve(args[++i]);
    else if (args[i] === '--timeout-ms' && args[i + 1]) timeout = Number(args[++i]);
    else throw new Error('Unknown or incomplete argument: ' + args[i]);
  }
  assert(Number.isInteger(timeout) && timeout >= 5000 && timeout <= 120000, 'timeout-ms must be 5000..120000');
  app = fs.realpathSync(app);
  assert(path.basename(path.dirname(app)).toLowerCase() === 'debug' && fs.statSync(app).isFile(), 'A debug/ executable is required');
  const artifactParent = path.join(project, 'artifacts');
  fs.mkdirSync(artifactParent, { recursive: true });
  assert.equal(fs.realpathSync(artifactParent), artifactParent, 'Artifacts must stay in the project');
  const artifacts = fs.mkdtempSync(path.join(artifactParent, 'workspace-smoke-'));
  const normal = path.join(artifacts, 'profile-normal');
  const malformed = path.join(artifacts, 'profile-malformed');
  const temp = path.join(artifacts, 'temp');
  fs.mkdirSync(temp);
  const fixtureId = randomUUID();
  const fixture = restoredFixture(fixtureId);
  const malformedBytes = Buffer.from('{"version":1,"projects":[\n');
  const report = { started: new Date().toISOString(), app, artifacts, profiles: { normal, malformed }, limitations: LIMITS, checks: [], launches: [], passed: false };
  const read = profile => readWorkspace(workspaceFile(profile));
  let child, shell, interrupted = false;
  const interrupt = () => { interrupted = true; };
  process.once('SIGINT', interrupt);
  process.once('SIGTERM', interrupt);

  const assertActive = () => {
    if (interrupted || child?.finished) {
      throw Object.assign(new Error(interrupted ? 'Workspace smoke interrupted' : 'Owned debug app exited early'), { fatal: true });
    }
  };
  const wait = (label, predicate) => until(label, () => { assertActive(); return predicate(); }, timeout);
  const observe = (label, expression) => wait(label, () => shell.evaluate(expression));
  const content = id => shell.evaluate('document.getElementById(' + JSON.stringify(id) + ').textContent');
  const rows = () => shell.evaluate("[...document.querySelectorAll('#ai-conversation-list .ai-row-title')].map(item => item.textContent)");
  const row = title => '#ai-conversation-list .ai-conversation-row[title=' + JSON.stringify(title) + ']';
  const click = selector => shell.click(selector);
  const fill = (selector, value) => shell.fill(selector, value);
  const messages = () => shell.evaluate("[...document.querySelectorAll('#ai-messages .message-text')].map(item => item.textContent)");
  const title = expected => wait('active title ' + expected, async () => (await content('ai-conversation-title')) === expected);

  async function step(index, action) {
    const name = CHECKS[index];
    const started = Date.now();
    try {
      await action();
      assertActive();
      report.checks.push({ name, passed: true, durationMs: Date.now() - started });
      console.log('PASS ' + name);
    } catch (error) {
      report.checks.push({ name, passed: false, durationMs: Date.now() - started, error: error.stack });
      throw error;
    }
  }

  async function key(keyName, windowsVirtualKeyCode) {
    const params = { key: keyName, code: keyName, windowsVirtualKeyCode };
    await shell.send('Input.dispatchKeyEvent', { type: 'keyDown', ...params });
    await shell.send('Input.dispatchKeyEvent', { type: 'keyUp', ...params });
  }

  async function selectEdge(selector, expected, last) {
    const target = 'document.querySelector(' + JSON.stringify(selector) + ')';
    await observe('enabled select ' + selector, target + ' && !' + target + '.disabled');
    assert(await shell.evaluate('(() => { const select = ' + target + '; select.focus(); return document.activeElement === select; })()'));
    await key(last ? 'End' : 'Home', last ? 35 : 36);
    await observe(selector + ' selection ' + expected, target + '.value === ' + JSON.stringify(expected));
  }

  async function openWorkspaceSection(id) {
    const sections = { 'ai-projects': 'projects', 'ai-conversations': 'conversations', 'ai-conversation-actions': 'conversations' };
    await shell.openSettings(sections[id]);
    await observe('open ' + id, 'document.getElementById(' + JSON.stringify(id) + ').getClientRects().length>0');
  }

  async function start(profile) {
    const ports = await reservePorts();
    const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CDP_PORT: String(ports[0]) };
    const launched = spawn(app, ['--profile', profile], { cwd: project, env, windowsHide: true, stdio: 'ignore' });
    child = launched;
    const entry = { pid: launched.pid, profile, ports };
    report.launches.push(entry);
    launched.once('error', error => { launched.finished = true; entry.spawnError = error.message; });
    launched.once('exit', (code, signal) => { launched.finished = true; entry.exitCode = code; entry.signal = signal; });
    shell = await wait('live native shell', async () => {
      const target = (await targets(ports[0])).find(item => item.type === 'page' && item.url === SHELL_URL && item.webSocketDebuggerUrl);
      if (!target) return false;
      const candidate = await Cdp.connect(target, [ports[0]]);
      try {
        if (await candidate.evaluate("!!document.querySelector('#feature-ai:enabled')")) return candidate;
      } catch { /* The shell may still be loading. */ }
      candidate.close();
      return false;
    });
    await click('#feature-ai');
    await observe('visible chat panel', "document.getElementById('ai-panel').getClientRects().length>0");
  }

  async function stop() {
    shell?.close();
    shell = null;
    if (!child) return;
    const owned = child;
    const entry = report.launches.at(-1);
    if (owned.finished && entry.exitCode === 0) { child = null; return; }
    if (owned.finished) throw new Error('Owned debug app did not exit normally');
    if (report.remainingOwnedPid) throw new Error('Owned app is already pending manual closure');
    try {
      const script = "$ErrorActionPreference='Stop'; $p=Get-Process -Id ([int]$env:NARU_WORKSPACE_QA_PID) -ErrorAction SilentlyContinue; if(!$p){exit 0}; if($p.Path -ine $env:NARU_WORKSPACE_QA_EXE){throw 'Owned executable path mismatch'}; if(!$p.CloseMainWindow()){throw 'CloseMainWindow returned false'}";
      await exec('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', script], {
        timeout: 8000, windowsHide: true,
        env: { ...process.env, TEMP: temp, TMP: temp, NARU_WORKSPACE_QA_PID: String(owned.pid), NARU_WORKSPACE_QA_EXE: app },
      });
      await until('owned app exit', () => owned.finished, 10000);
      assert.equal(entry.exitCode, 0);
      child = null;
      await until('owned shell debug target released', async () => (await targets(entry.ports[0])).length === 0, 10000);
    } catch (error) {
      if (!owned.finished) {
        report.remainingOwnedPid = owned.pid;
        owned.unref();
      }
      throw error;
    }
  }

  try {
    writeFixture(normal, JSON.stringify(fixture));
    writeFixture(malformed, malformedBytes);
    let projectId, createdId;
    await step(0, async () => {
      await start(normal);
      await title(FIXTURE_TITLE);
      assert.deepEqual(await messages(), [FIXTURE_PROMPT, FIXTURE_REPLY]);
      assert.match(await content('ai-messages'), /응답이 중지되었습니다/);
      assert.equal(await shell.evaluate("document.getElementById('ai-model').value"), FIXTURE_MODEL);
      assert.equal(await shell.evaluate("document.getElementById('ai-model').selectedOptions[0].disabled"), true);
      assert.equal(read(normal).conversations[0].messages[1].status, 'streaming', 'Loading must not rewrite the fixture by itself');
    });
    await step(1, async () => {
      await click('#ai-model-toggle');
      await click('#model-provider-claude');
      await wait('saved service and model selection', () => {
        const item = read(normal).conversations.find(conversation => conversation.id === fixtureId);
        return item.provider === 'claude-code' && item.model === '';
      });
      await observe('new service model selection shown', "document.getElementById('ai-model').value === ''");
      assert.deepEqual(await messages(), [FIXTURE_PROMPT, FIXTURE_REPLY]);
      assert.equal(read(normal).conversations[0].messages[1].status, 'cancelled');
    });
    await step(2, async () => {
      await openWorkspaceSection('ai-projects');
      await click('#ai-create-project');
      await fill('#ai-project-name', PROJECT_NAME);
      await fill('#ai-project-instructions', PROJECT_INSTRUCTIONS);
      await click('#ai-project-save');
      const created = await wait('persisted project', () => read(normal).projects.find(project => project.name === PROJECT_NAME));
      assert.equal(created.instructions, PROJECT_INSTRUCTIONS);
      projectId = created.id;
      await selectEdge('#ai-project-select', projectId, true);
      await fill('#ai-project-name', UPDATED_PROJECT_NAME);
      await fill('#ai-project-instructions', UPDATED_INSTRUCTIONS);
      await click('#ai-project-save');
      await wait('persisted project edit', () => read(normal).projects.some(project => project.id === projectId && project.name === UPDATED_PROJECT_NAME && project.instructions === UPDATED_INSTRUCTIONS));
      await openWorkspaceSection('ai-conversation-actions');
      await selectEdge('#ai-assign-project', projectId, true);
      await wait('saved fixture conversation project assignment', () => read(normal).conversations.find(item => item.id === fixtureId)?.project_id === projectId);
      await click('#sidebar-new-chat');
      await title('새 대화');
      createdId = read(normal).active_id;
      assert.notEqual(createdId, fixtureId);
      assert.equal(read(normal).conversations.find(item => item.id === createdId).project_id, projectId);
      await openWorkspaceSection('ai-conversation-actions');
      await fill('#ai-title-input', CREATED_TITLE);
      await click('#ai-rename-conversation');
      await title(CREATED_TITLE);
      assert.equal(read(normal).conversations.find(item => item.id === createdId).title, CREATED_TITLE);
    });
    await step(3, async () => {
      await openWorkspaceSection('ai-conversations');
      await fill('#ai-search', '작업계획');
      await wait('title search result', async () => (await rows()).join() === CREATED_TITLE);
      await fill('#ai-search', '본문검색');
      await wait('message search result', async () => (await rows()).join() === FIXTURE_TITLE);
      assert(await shell.evaluate("(() => { const field = document.getElementById('ai-search'); field.focus(); field.select(); return document.activeElement === field; })()"));
      await key('Backspace', 8);
      await wait('all conversation results', async () => (await rows()).length === 2);
    });
    await step(4, async () => {
      await openWorkspaceSection('ai-conversation-actions');
      await click('#ai-archive-conversation');
      await wait('archived conversation persisted', () => {
        const saved = read(normal);
        return saved.active_id === null && saved.conversations.some(item => item.id === createdId && item.archived);
      });
      await wait('normal list excludes archived conversation', async () => (await rows()).join() === FIXTURE_TITLE);
      await selectEdge('#ai-conversation-filter', 'archived', true);
      await wait('archive list contains saved title', async () => (await rows()).join() === CREATED_TITLE);
      await click('#ai-conversation-list [data-action="restore"]');
      await wait('restored conversation persisted', () => read(normal).conversations.some(item => item.id === createdId && !item.archived));
      await selectEdge('#ai-conversation-filter', 'normal', false);
      await wait('restored row in normal list', async () => (await rows()).includes(CREATED_TITLE));
    });
    await step(5, async () => {
      await openWorkspaceSection('ai-projects');
      await click('#ai-delete-project');
      await observe('project deletion confirmation', "!document.getElementById('ai-project-confirm').hidden");
      assert.equal(read(normal).projects.length, 1);
      await click('#ai-project-confirm-yes');
      await wait('project removed without deleting conversations', () => {
        const saved = read(normal);
        return saved.projects.length === 0 && saved.conversations.length === 2 && saved.conversations.every(item => item.project_id === null);
      });
      await observe('deleted project removed from picker', "document.getElementById('ai-project-select').options.length === 1");
      await openWorkspaceSection('ai-conversations');
      await click(row(FIXTURE_TITLE));
      await title(FIXTURE_TITLE);
      assert.deepEqual(await messages(), [FIXTURE_PROMPT, FIXTURE_REPLY]);
    });
    await step(6, async () => {
      await stop();
      assert.equal(read(normal).active_id, fixtureId);
      await start(normal);
      await title(FIXTURE_TITLE);
      assert.deepEqual(await messages(), [FIXTURE_PROMPT, FIXTURE_REPLY]);
      assert.match(await content('ai-messages'), /응답이 중지되었습니다/);
      await observe('restored service selection', "document.getElementById('ai-provider').value === 'claude-code'");
      await openWorkspaceSection('ai-conversations');
      assert((await rows()).includes(CREATED_TITLE), 'The UI-created conversation must survive restart');
    });
    await step(7, async () => {
      await click(row(CREATED_TITLE));
      await title(CREATED_TITLE);
      await openWorkspaceSection('ai-conversation-actions');
      await click('#ai-delete-conversation');
      await observe('conversation deletion confirmation', "!document.getElementById('ai-conversation-confirm').hidden");
      assert(read(normal).conversations.some(item => item.id === createdId));
      await click('#ai-conversation-confirm-yes');
      await wait('conversation removed from workspace', () => !read(normal).conversations.some(item => item.id === createdId));
      await wait('conversation removed from UI', async () => (await rows()).join() === FIXTURE_TITLE);
      assert(read(normal).conversations.some(item => item.id === fixtureId));
    });
    await step(8, async () => {
      await stop();
      await start(malformed);
      await openWorkspaceSection('ai-projects');
      await observe('visible malformed workspace error', "!document.getElementById('ai-workspace-error').hidden && document.getElementById('ai-workspace-error').textContent.includes('원본을 보존')");
      assert(await shell.evaluate("['ai-new-conversation','ai-search','ai-project-select','ai-create-project','ai-provider','ai-model','ai-send'].every(id => document.getElementById(id).disabled)"));
      assert.deepEqual(fs.readFileSync(workspaceFile(malformed)), malformedBytes);
      await stop();
      assert.deepEqual(fs.readFileSync(workspaceFile(malformed)), malformedBytes);
    });
    report.passed = true;
  } catch (error) {
    report.error = error.stack;
    process.exitCode = 1;
  } finally {
    try { await stop(); } catch (error) {
      report.cleanupError = error.stack;
      report.passed = false;
      process.exitCode = 1;
    }
    if (interrupted) { report.interrupted = true; report.passed = false; process.exitCode = 130; }
    report.finished = new Date().toISOString();
    const reportFile = path.join(artifacts, 'report.json');
    fs.writeFileSync(reportFile, JSON.stringify(report, null, 2) + '\n');
    process.removeListener('SIGINT', interrupt);
    process.removeListener('SIGTERM', interrupt);
    console.log('RESULT ' + (report.passed ? 'PASS' : 'FAIL') + ' report=' + reportFile);
    if (report.error) console.error(report.error);
  }
}

main().catch(error => { console.error(error.stack); process.exitCode = 1; });
