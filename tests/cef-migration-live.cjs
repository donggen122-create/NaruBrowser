'use strict';

// Account-free check of the move of the old conversations into the new agent runtime
// (docs/CEF_CUTOVER.md 3.4, 3.5; page step T6). Two runs of the debug bundle on one throw-away profile:
//   1. the old runtime (no NARU_AGENT_RT, chat fixture `echo`): two conversations, each with a finished
//      answer, made through the composer of the page. The app is closed.
//   2. the new runtime (NARU_AGENT_RT=1, runtime fixture `echo`): both conversations are still in the old
//      shape; `ai_migration_retry` moves them; the state says `done` with migrated 2, both are `v1`,
//      the session folders hold messages.jsonl and session.json, the backup exists, the new transcript
//      of one shows the old question and answer, a new message is answered by the fixture; the settings
//      section "대화 옮기기" shows the counts and no failure row.
// Only DOM reads, clicks and typing sent to the page targets over CDP; never real input, never a window
// brought to the front. Screenshots and the JSON report go to cef-host/t3-evidence/.
//
//   node tests/cef-migration-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY'];
const PAGE = name => A.CONVERSATION.replace('conversation.html', name + '.html');
const STATE_MS = 500;
const QUESTIONS = ['옛 구조의 첫째 질문입니다', '옛 구조의 둘째 질문입니다'];
const NEW_QUESTION = '새 구조에서 이어 묻는 글';

const q = selector => JSON.stringify(selector);

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const full = { ...process.env, TEMP: temp, TMP: temp, ...env };
  for (const name of ENV_NAMES) if (!(name in env)) delete full[name];
  // The new agent runtime is the default (docs/CEF_CUTOVER.md, T7): a launch that does not ask for it
  // with NARU_AGENT_RT=1 is one of the old structure and says so.
  if (full.NARU_AGENT_RT === '1') delete full.NARU_AGENT_LEGACY; else full.NARU_AGENT_LEGACY = '1';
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

// One run of the app with the conversation page in one tab.
async function withApp(project, profile, env, body) {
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
    await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    const command = body_ => A.commandOf(page, body_);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const shot = async name => {
      const dir = path.join(project, 'cef-host', 't3-evidence');
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, name + '.png'), await H.screenshot(page));
    };
    const go = async (name, hash = '') => {
      const url = PAGE(name) + hash;
      await page.evaluate('location.href = ' + q(url) + '; null');
      await until('Page ' + name, () => page.evaluate('location.href === ' + q(url) + ' && document.readyState === "complete" && !!document.querySelector("#app > *")'), 20_000, 200);
      await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    };
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
    };
    result = await body({ page, ai, command, visible, text, texts, shot, go, say });
  } finally {
    page?.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
  const added = hostLog(profile).slice(linesBefore);
  check(added.length && /clean shutdown/.test(added[added.length - 1]), 'naru-host.log does not end with "clean shutdown": ' + added.slice(-3).join(' | '));
  return result;
}

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

const rowsOf = async (command, id) => {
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
const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'migration-live-'));
  const report = { test: 'cef-migration-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  let stage = 'old runtime';
  try {
    // ---- 1. the old runtime: two conversations with a finished answer each ----
    const old = await withApp(project, profile, { NARU_TEST_CHAT_FIXTURE: 'echo' }, async app => {
      const before = await app.ai();
      check(!before.agent_settings && !before.session, 'The old runtime reports agent settings or a session');
      const made = [];
      for (const question of QUESTIONS) {
        const reply = await app.command({ type: 'ai_new_conversation', project_id: null });
        check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
        await app.say(question);
        const done = await until('Old answer', async () => {
          const s = await app.ai();
          return !s.running && s.messages.length >= 2 && s.messages.some(m => m.text === question) && s.messages.every(m => m.status !== 'streaming') ? s : null;
        }, 30_000, 300);
        const id = done.workspace.active_id;
        check(id && !made.some(item => item.id === id), 'The second conversation is the first one again');
        made.push({ id, question, answer: done.messages.filter(m => m.role !== 'user').pop().text, messages: done.messages.length });
      }
      const final = await app.ai();
      check(final.workspace.conversations.length >= 2, 'Conversations in the old state: ' + final.workspace.conversations.length);
      return made;
    });
    report.oldConversations = old.map(({ id, question, messages }) => ({ id, question, messages }));
    check(old.every(item => item.answer && item.answer.length > 0), 'An old answer is empty');
    report.checks.oldMade = true;

    // ---- 2. the new runtime: the move ----
    stage = 'migration';
    await withApp(project, profile, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'echo', NARU_TEST_CHAT_FIXTURE: 'echo' }, async app => {
      let state = await app.ai();
      check(state.agent_settings, 'The new runtime is not on: no ai.agent_settings');
      const shapeOf = id => (state.workspace.conversations.find(c => c.id === id) || {}).runtime;
      report.stateAtStart = { migration: state.migration || null, runtimes: old.map(item => shapeOf(item.id) || null) };
      // The move starts by itself when the application starts (docs/CEF_CUTOVER.md, T8): nobody sends a
      // command. Whatever the first state says, the conversations end up moved.
      state = await until('Migration done', async () => {
        const s = await app.ai();
        return s.migration && (s.migration.status === 'done' || s.migration.status === 'done_with_errors') ? s : null;
      }, 60_000, 300);
      report.migration = state.migration;
      report.checks.movedAtStart = true;
      // Asking again finds nothing left to move and is no error.
      const again = await app.command({ type: 'ai_migration_retry' });
      check(again.ok === true, 'ai_migration_retry with nothing left: ' + JSON.stringify(again));
      check(state.migration.status === 'done', 'Migration status: ' + state.migration.status + ' ' + JSON.stringify(state.migration.failed));
      check(state.migration.migrated === 2 && state.migration.failed.length === 0, 'Migration counts: ' + JSON.stringify(state.migration));
      for (const item of old) {
        const conversation = state.workspace.conversations.find(c => c.id === item.id);
        check(conversation && conversation.runtime === 'v1' && conversation.migrated !== false, 'Conversation not v1: ' + JSON.stringify(conversation));
      }
      report.checks.migrated = true;

      // The session folders and the backup.
      const sessions = path.join(profile, 'naru', 'ai', 'sessions');
      for (const item of old) {
        const name = fs.existsSync(sessions) ? fs.readdirSync(sessions).find(entry => entry.endsWith('_' + item.id)) : null;
        check(name, 'No session folder for ' + item.id + ' under ' + sessions);
        for (const file of ['messages.jsonl', 'session.json']) check(fs.existsSync(path.join(sessions, name, file)), name + '/' + file + ' is missing');
      }
      check(typeof state.migration.backup === 'string' && fs.existsSync(state.migration.backup), 'The backup file does not exist: ' + state.migration.backup);
      report.checks.folders = true;

      // The new transcript of the first conversation shows the old question and answer.
      const target = old[0];
      stage = 'new transcript';
      let reply = await app.command({ type: 'ai_select_conversation', id: target.id });
      check(reply.ok, 'Select: ' + JSON.stringify(reply));
      await until('Session of the conversation', async () => { const s = await app.ai(); return s.session && s.session.id === target.id ? s : null; }, 20_000, STATE_MS);
      await until('Old question in the transcript', async () => (await app.texts('[data-role="session-user-text"]')).some(t => t.includes(target.question)), 20_000, 300);
      const answers = await app.texts('[data-role="session-answer-text"]');
      check(answers.some(t => t.includes(target.answer.trim().slice(0, 20))), 'The old answer is not in the new transcript: ' + JSON.stringify(answers).slice(0, 300));
      report.checks.transcript = true;
      const rows = await rowsOf(app.command, target.id);
      check(rows.some(r => r.role === 'user' && textOf(r).includes(target.question)), 'Rows without the old question');

      // A new message in it is answered by the runtime fixture.
      await app.say(NEW_QUESTION);
      await until('New message answered', async () => {
        const s = await app.ai();
        return s.session && s.session.id === target.id && s.session.status === 'idle' && !s.session.suspension ? await rowsOf(app.command, target.id).then(r => { const at = r.findIndex(x => x.role === 'user' && textOf(x).includes(NEW_QUESTION)); return at >= 0 && r.slice(at + 1).some(x => x.role === 'assistant' && textOf(x).length > 0); }) : false;
      }, 60_000, STATE_MS);
      await until('Fixture answer on screen', async () => (await app.texts('[data-role="session-answer-text"]')).length >= answers.length + 1, 20_000, 300);
      report.checks.continued = true;
      await delay(400);
      await app.shot('t6-migration-transcript');

      // The settings section.
      stage = 'settings section';
      await app.go('settings', '#migration');
      await until('Section shown', async () => await app.visible('[data-role="migration-section"]') === 1, 20_000, 200);
      await until('Counts', async () => /옮긴 대화 2개, 옮기지 못한 대화 0개/.test(await app.text('[data-role="migration-counts"]') || ''), 15_000, 200);
      check(await app.visible('[data-role="migration-retry"]') === 0, 'A failure row is shown');
      check(await app.visible('[data-role="migration-backup"]') === 1, 'The backup place is not shown');
      report.counts = await app.text('[data-role="migration-counts"]');
      report.backupText = await app.text('[data-role="migration-backup"]');
      report.checks.settings = true;
      await delay(300);
      await app.shot('t6-migration-settings');
    });
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    const log = path.join(profile, 'naru-host.log');
    if (fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-15);
  } finally {
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^migration-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 't3-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'migration-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' migration' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
