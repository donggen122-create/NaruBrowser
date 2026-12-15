'use strict';
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free checks of user memory (C8, docs/CEF_C8_MEMORY.md "시험"). The
// echo chat fixture (NARU_TEST_CHAT_FIXTURE=echo, debug builds only) prefixes
// its answer with the instructions it received, so the answer shows whether
// the memory block reached the provider.
//
//   node tests/cef-memory-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const J = require('./helpers/cef-agent-judge.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const EXTENSION = 'chrome-extension://gpeoaafiehpfjmacmkloaghjnndnfjok/';
const MEMO = '나는 부산에 살고 국밥을 좋아한다 MEMO-ALPHA';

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

async function launch(project, profile) {
  const port = await A.reservePort();
  const record = startApp(project, profile, port);
  await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
    { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
  const before = new Set((await H.listTargets(port)).map(t => t.id));
  await H.openTab(port, A.CONVERSATION);
  const page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION) && !before.has(t.id), 'Conversation page target')).cdp;
  await until('Conversation page ready', () => page.evaluate('!!document.querySelector(' + JSON.stringify(A.SELECT.prompt)
    + ') && document.readyState==="complete"'), 20_000);
  await until('Echo provider and memory state', async () => {
    const ai = (await A.stateOf(page)).ai;
    return ai.provider && ai.model && ai.memory && Array.isArray(ai.memory.items);
  }, 20_000);
  return { record, page };
}

async function close(record) {
  if (!record || record.exited) return true;
  await H.browserClose(record.port).catch(() => {});
  await until('Browser exit', () => record.exited, 50_000);
  return record.exitCode === 0;
}

const memoryOf = async page => (await A.stateOf(page)).ai.memory;

async function ask(page, text) {
  const before = (await A.stateOf(page)).ai.messages.filter(m => m.role === 'assistant').length;
  await page.typeInto(A.SELECT.prompt, text);
  await page.click(A.SELECT.send);
  return until('Echo answer', async () => {
    const answers = (await A.stateOf(page)).ai.messages.filter(m => m.role === 'assistant');
    return answers.length > before && answers.at(-1).status === 'complete' && answers.at(-1).text;
  }, 30_000);
}

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'c8-memory-'));
  report.profile = profile;
  let session, stage = 'startup';
  try {
    session = await launch(project, profile);
    let { page } = session;

    stage = 'add';
    let reply = await A.commandOf(page, { type: 'ai_memory_add', text: MEMO });
    check(reply.ok, 'ai_memory_add: ' + JSON.stringify(reply));
    let memory = await memoryOf(page);
    check(memory.items.length === 1 && memory.items[0].text === MEMO && memory.items[0].source.kind === 'user', 'Added memory: ' + JSON.stringify(memory.items));
    reply = await A.commandOf(page, { type: 'ai_memory_add', text: MEMO + ' ' });
    check(!reply.ok, 'A duplicate memory was accepted');
    report.checks.added = true;

    stage = 'secrets';
    for (const secret of ['내 api_key=sk-proj-abcdefghijklmnopqrstuvwxyz0123456789', '비밀번호: hunter2-Naru', '카드 4111 1111 1111 1111']) {
      reply = await A.commandOf(page, { type: 'ai_memory_add', text: secret });
      check(!reply.ok, 'A secret was stored: ' + secret);
    }
    check((await memoryOf(page)).items.length === 1, 'A refused secret reached the list');
    report.checks.secretsRefused = true;

    stage = 'used in answers';
    const first = await ask(page, '내가 좋아하는 음식은?');
    check(first.startsWith('[instructions]') && first.includes('MEMO-ALPHA') && first.indexOf('MEMO-ALPHA') < first.indexOf('[/instructions]'),
      'The memory block did not reach the provider: ' + first.slice(0, 200));
    report.checks.memoryInInstructions = true;

    stage = 'remember a message';
    const state = await A.stateOf(page);
    const userMessage = state.ai.messages.filter(m => m.role === 'user').at(-1);
    reply = await A.commandOf(page, { type: 'ai_memory_add', text: '음식 질문을 자주 한다 MEMO-BRAVO',
      source: { kind: 'message', conversation_id: state.ai.workspace.active_id, message_id: userMessage.id } });
    check(reply.ok, 'Memory from a message: ' + JSON.stringify(reply));
    memory = await memoryOf(page);
    const fromMessage = memory.items.find(item => item.text.includes('MEMO-BRAVO'));
    check(fromMessage?.source.kind === 'message' && fromMessage.source.message_id === userMessage.id && fromMessage.source.title,
      'Message source: ' + JSON.stringify(fromMessage));
    report.checks.messageSource = true;

    stage = 'settings page';
    const before = new Set((await H.listTargets(session.record.port)).map(t => t.id));
    await H.openTab(session.record.port, EXTENSION + 'settings.html#memory'); // the settings page shows one section: the one of the address
    const settings = (await H.attach(session.record.port, t => t.url.startsWith(EXTENSION + 'settings.html') && !before.has(t.id), 'Settings page')).cdp;
    await until('Memory section lists both', () => settings.evaluate('document.body.innerText.includes("MEMO-ALPHA") && document.body.innerText.includes("MEMO-BRAVO")'), 10_000);
    settings.close();
    report.checks.settingsShowsMemory = true;

    stage = 'disable';
    reply = await A.commandOf(page, { type: 'ai_memory_enable', enabled: false });
    check(reply.ok, 'ai_memory_enable: ' + JSON.stringify(reply));
    await page.send('Page.bringToFront');
    const second = await ask(page, '두 번째 질문');
    check(!second.includes('MEMO-ALPHA') && !second.includes('MEMO-BRAVO'), 'Memory was sent while disabled');
    report.checks.disabledNotSent = true;

    stage = 'delete and restore';
    const id = (await memoryOf(page)).items.find(item => item.text === MEMO).id;
    reply = await A.commandOf(page, { type: 'ai_memory_delete', id });
    check(reply.ok, 'delete: ' + JSON.stringify(reply));
    memory = await memoryOf(page);
    check(!memory.items.some(item => item.id === id) && memory.trash.some(item => item.id === id), 'Delete did not move to the trash');
    reply = await A.commandOf(page, { type: 'ai_memory_restore', id });
    check(reply.ok && (await memoryOf(page)).items.some(item => item.id === id), 'Restore failed');
    report.checks.trashRestore = true;

    stage = 'restart';
    page.close();
    check(await close(session.record), 'First run did not exit cleanly');
    session = await launch(project, profile);
    page = session.page;
    memory = await memoryOf(page);
    check(memory.enabled === false && memory.items.length === 2 && memory.items.some(item => item.text === MEMO), 'After restart: ' + JSON.stringify(memory));
    const saved = JSON.parse(fs.readFileSync(path.join(profile, J.DATA_DIR, 'ai', 'memory.json'), 'utf8'));
    check(saved.version === 1 && saved.items.length === 2 && !JSON.stringify(saved).includes('hunter2'), 'Saved file: ' + JSON.stringify(saved).slice(0, 200));
    report.checks.persisted = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (session?.page) report.failure.memory = await memoryOf(session.page).catch(() => undefined);
  } finally {
    session?.page?.close();
    try { report.checks.normalExit = await close(session?.record); } catch { if (session?.record && !session.record.exited) session.record.child.kill(); report.status = 'failed'; }
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^c8-memory-[A-Za-z0-9]+$/.test(path.basename(real))) {
        fs.rmSync(real, { recursive: true, force: true });
        report.profileRemoved = !fs.existsSync(real);
      }
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const evidenceDir = path.join(project, 'cef-host', 'c8-evidence');
  fs.mkdirSync(evidenceDir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(evidenceDir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' memory' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
