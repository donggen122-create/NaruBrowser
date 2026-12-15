'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');

// Account-free checks of the agent runtime behind NARU_AGENT_RT=1
// (docs/CEF_R2_AGENT_RUNTIME.md "시험", 실제 흐름), with the debug-only
// fixture provider (NARU_TEST_RT_FIXTURE):
//   tools  a new conversation becomes a v1 session; the fixture model calls
//          write_todos, write_file, read_file, get_time and answers; rows,
//          files, the session folder and the page are checked
//   edit   after a restart the transcript is still there and edit_file
//          changes the note (diff)
//   slow   a running answer takes a queued message and is interrupted
//   fail   a failing provider is retried and the run ends as errored
//   off    without the switch a new conversation is a legacy one
// Screenshots of the page (CDP capture, no focus needed) go to
// cef-host/r2-evidence/ for review.
//
//   node tests/cef-runtime-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const full = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo', ...env };
  for (const name of ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_AGENT_LEGACY', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS']) {
    if (!(name in env)) delete full[name];
  }
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env: full });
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

// One run of the app with a conversation page attached.
async function withApp(project, profile, env, body) {
  const port = await A.reservePort();
  const record = startApp(project, profile, port, env);
  let page;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    const ai = async () => (await A.stateOf(page)).ai;
    const ready = await until('Echo provider', async () => { const s = await ai(); return s.workspace && s.provider && s.model ? s : null; }, 30_000);
    const SEND = { type: 'ai_send', provider: ready.provider, model: ready.model };
    const command = body_ => A.commandOf(page, body_);
    const session = async () => (await ai()).session || null;
    const text = selector => page.evaluate('(() => { const e = document.querySelector(' + JSON.stringify(selector) + '); return e && !e.hidden ? e.innerText : null; })()');
    const count = selector => page.evaluate('document.querySelectorAll(' + JSON.stringify(selector) + ').length');
    // Elements that are actually laid out (a `hidden` attribute can be beaten by a display rule).
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + JSON.stringify(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const shot = async name => {
      const dir = path.join(project, 'cef-host', 'r2-evidence');
      fs.mkdirSync(dir, { recursive: true });
      const png = await page.send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(path.join(dir, name + '.png'), Buffer.from(png.data, 'base64'));
    };
    return await body({ page, ai, command, session, text, count, visible, shot, SEND });
  } finally {
    page?.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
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
const callsOf = rows => rows.filter(r => r.role === 'assistant').flatMap(r => r.content.filter(p => p.type === 'toolCall').map(p => p.name));

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  const profile = fs.mkdtempSync(path.join(root, 'r2-rt-'));
  report.profile = profile;
  const sessions = path.join(profile, 'naru', 'ai', 'sessions');
  let stage = 'tools', conversation = null, folder = null, rowsBefore = 0;
  try {
    await withApp(project, profile, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'tools' }, async ({ ai, command, session, text, count, visible, shot, page, SEND }) => {
      let reply = await command({ ...SEND, prompt: '노트 작업을 해 주세요' });
      check(reply.ok, 'Send: ' + JSON.stringify(reply));
      const seen = { running: false, todos: 0, live: false };
      const done = await until('Run finished', async () => {
        const s = await session();
        if (!s) return null;
        if (s.status === 'running') seen.running = true;
        if (s.live) seen.live = true;
        seen.todos = Math.max(seen.todos, (s.todos || []).length);
        return s.status === 'idle' && seen.running ? s : null;
      }, 60_000, 50);
      const state = await ai();
      conversation = state.workspace.active_id;
      const summary = state.workspace.conversations.find(c => c.id === conversation);
      check(summary && summary.runtime === 'v1', 'The conversation is not a v1 session: ' + JSON.stringify(summary));
      check(seen.live && seen.todos === 3, 'Never saw the live message or the three todos: ' + JSON.stringify(seen));
      check(done.todos.length === 0 && done.error === null && done.permission_mode === 'guard', 'End state: ' + JSON.stringify(done).slice(0, 400));
      report.checks.sessionRan = true;

      const rows = await rowsOf(command, conversation);
      rowsBefore = rows.length;
      check(rows.every(r => typeof r.id === 'number') && rows[rows.length - 1].id === done.last_row_id, 'Row ids and last_row_id disagree');
      check(!rows.some(r => r.role === 'system'), 'A system row was handed to the page');
      check(callsOf(rows).join(',') === 'write_todos,write_file,read_file,get_time,write_todos', 'Tool calls: ' + callsOf(rows).join(','));
      const results = rows.filter(r => r.role === 'toolResult');
      check(results.length === 5 && results.every(r => r.isError === false), 'Tool results: ' + JSON.stringify(results.map(r => [r.toolName, r.isError])));
      const written = results.find(r => r.toolName === 'write_file');
      check(written.details.diff && written.details.diff.added === 3, 'write_file diff: ' + JSON.stringify(written.details));
      const events = rows.filter(r => r.role === 'turn-lifecycle').map(r => r.event).join(',');
      check(events === 'start,final-started,end', 'Turn events: ' + events);
      const last = rows.filter(r => r.role === 'assistant').pop();
      check(last.stopReason === 'stop' && last.content.some(p => p.type === 'text' && p.phase === 'final_answer' && p.text.includes('작업 결과')), 'Final answer row: ' + JSON.stringify(last).slice(0, 300));
      report.checks.rows = true;

      const names = fs.readdirSync(sessions);
      check(names.length === 1 && new RegExp('^\\d{4}-\\d{2}-\\d{2}_' + conversation + '$').test(names[0]), 'Session folders: ' + names.join(','));
      folder = path.join(sessions, names[0]);
      check(fs.readFileSync(path.join(folder, 'artifacts', 'note.txt'), 'utf8') === 'Naru runtime fixture\nline two\nline three\n', 'The note differs');
      for (const name of ['messages.jsonl', 'session.json', 'attachments', 'artifacts', 'tmp']) check(fs.existsSync(path.join(folder, name)), 'Missing in the session folder: ' + name);
      check(JSON.parse(fs.readFileSync(path.join(folder, 'session.json'), 'utf8')).status === 'idle', 'session.json is not idle');
      const workspace = readWorkspace(path.join(profile, 'naru', 'ai', 'workspace.json'));
      const stored = workspace.conversations.find(c => c.id === conversation);
      check(stored && stored.runtime === 'v1', 'The workspace is missing the saved v1 conversation');
      check(!stored.messages || stored.messages.length === 0, 'The workspace stores messages of a v1 conversation');
      report.checks.sessionFolder = true;

      await until('Fold header', async () => /동안 작업함/.test(await text('[data-role="fold-toggle"]') || ''), 10_000);
      const answer = await text('[data-role="session-answer-text"]');
      check(answer && answer.includes('작업 결과') && !answer.includes('**') && !answer.includes('# '), 'Answer on the page: ' + answer);
      check(await count('[data-role="session-answer-text"] h1') === 1 && await count('[data-role="session-answer-text"] strong') >= 2, 'The answer is not rendered as Markdown');
      check(await visible('[data-role="todo-pill"]') === 0, 'The todo pill stayed after the run');
      check(await page.evaluate('document.querySelector(\'[data-role="fold-toggle"]\').getAttribute("aria-expanded")') === 'false', 'The fold is open after the run');
      await shot('tools-folded');
      await page.click('[data-role="fold-toggle"]');
      await until('Tool lines', async () => await count('[data-role="fold-body"]:not([hidden]) [data-role="tool-group"], [data-role="fold-body"]:not([hidden]) [data-role="tool-line"]') > 0, 5_000);
      const body = await text('[data-role="fold-body"]');
      check(body && /파일/.test(body), 'Fold body: ' + body);
      check(!/get_time|write_todos/.test(body), 'A hidden tool shows in the fold: ' + body);
      await shot('tools-open');
      report.checks.page = true;

      const file = async p => page.evaluate('fetch(' + JSON.stringify(A.API + '/v1/session-file?conversation=' + conversation + '&path=' + encodeURIComponent(p)) + ',{cache:"no-store"}).then(async r => ({status: r.status, type: r.headers.get("content-type"), disposition: r.headers.get("content-disposition"), body: r.ok ? await r.text() : ""}))');
      const note = await file('artifacts/note.txt');
      check(note.status === 200 && note.body.startsWith('Naru runtime fixture') && /attachment/.test(note.disposition || ''), 'Session file: ' + JSON.stringify(note).slice(0, 200));
      for (const bad of ['../../workspace.json', 'session.json', 'artifacts/../session.json', 'messages.jsonl']) {
        const refused = await file(bad);
        check(refused.status >= 400, 'A file outside the three folders was served: ' + bad);
      }
      report.checks.sessionFile = true;

      reply = await command({ type: 'ai_session_set', conversation_id: conversation, permission_mode: 'read-only' });
      check(reply.ok && (await session()).permission_mode === 'read-only', 'Permission mode: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_session_set', conversation_id: conversation, permission_mode: 'guard' });
      check(reply.ok, 'Permission mode back: ' + JSON.stringify(reply));
      reply = await command({ ...SEND, provider: 'claude-code', prompt: 'x' });
      check(!reply.ok, 'A send using an unselected provider was accepted');
      report.checks.modeAndRefusals = true;
    });

    stage = 'edit after restart';
    await withApp(project, profile, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'edit' }, async ({ ai, command, session, text, count, shot, page, SEND }) => {
      const state = await ai();
      check(state.workspace.active_id === conversation && state.session && state.session.status === 'idle', 'The session did not come back: ' + JSON.stringify(state.session).slice(0, 200));
      const before = await rowsOf(command, conversation);
      check(before.length === rowsBefore && before.find(r => r.role === 'user').content[0].text === '노트 작업을 해 주세요', 'The transcript changed over the restart');
      await until('Old turn on the page', async () => (await text('[data-role="session-user-text"]')) === '노트 작업을 해 주세요', 10_000);
      const reply = await command({ ...SEND, prompt: '둘째 줄을 고쳐 주세요' });
      check(reply.ok, 'Send: ' + JSON.stringify(reply));
      await until('Edit finished', async () => { const s = await session(); return s && s.status === 'idle' && s.last_row_id > before[before.length - 1].id; }, 60_000, 50);
      const rows = await rowsOf(command, conversation);
      const edited = rows.filter(r => r.role === 'toolResult' && r.toolName === 'edit_file').pop();
      check(edited && !edited.isError && edited.details.diff.added === 1 && edited.details.diff.removed === 1 && edited.details.diff.patch.includes('+line two (edited)'), 'edit_file result: ' + JSON.stringify(edited).slice(0, 400));
      check(fs.readFileSync(path.join(folder, 'artifacts', 'note.txt'), 'utf8').includes('line two (edited)'), 'The note was not edited');
      await until('Second turn on the page', async () => await count('[data-role="session-turn"]') === 2, 10_000);
      const toggles = await count('[data-role="fold-toggle"]');
      if (toggles) {
        await page.evaluate('[...document.querySelectorAll(\'[data-role="fold-toggle"]\')].pop().click()');
        await until('Diff panel', async () => await count('[data-role="diff-body"]') > 0 || await count('[data-role="line-toggle"]') > 0, 5_000);
        if (await count('[data-role="diff-body"]') === 0) await page.evaluate('[...document.querySelectorAll(\'[data-role="line-toggle"]\')].pop().click()');
      }
      await shot('edit-open');
      report.checks.restartAndEdit = true;
      report.editFoldToggles = toggles;
    });

    stage = 'slow: queue and interrupt';
    await withApp(project, profile, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'slow' }, async ({ ai, command, session, text, count, visible, shot, SEND }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      reply = await command({ ...SEND, prompt: '천천히 답해 주세요' });
      check(reply.ok, 'Send: ' + JSON.stringify(reply));
      await until('Streaming', async () => { const s = await session(); return s && s.status === 'running' && s.live && s.live.parts.some(p => p.type === 'text' && p.text.length > 20); }, 30_000, 50);
      const second = (await ai()).workspace.active_id;
      check(second !== conversation, 'The slow run went into the old conversation');
      await until('Working header', async () => /째 작업 중/.test(await text('[data-role="fold-toggle"]') || ''), 10_000);
      reply = await command({ ...SEND, prompt: '끝나면 이것도요' });
      check(reply.ok && reply.queued === true, 'Queued send: ' + JSON.stringify(reply));
      await until('Queued item', async () => ((await session()).queued || []).length === 1, 5_000);
      await until('Queued item on the page', async () => await count('[data-role="queued-item"]') === 1, 5_000);
      await shot('slow-running');
      reply = await command({ type: 'ai_cancel' });
      check(reply.ok, 'Cancel: ' + JSON.stringify(reply));
      const stopped = await until('Interrupted', async () => { const s = await session(); return s && s.status === 'interrupted' && !s.live ? s : null; }, 15_000, 50);
      check(stopped.error === null, 'An interrupt is shown as an error: ' + stopped.error);
      await until('Interruption line', async () => /중단됨/.test(await text('[data-role="session-interrupted"]') || ''), 10_000);
      // An answer that was stopped can be tried again from its "중단됨" line (docs/CEF_R9_SESSIONS.md, 1.2).
      check(await visible('[data-role="session-retry"]') === 1, 'The "중단됨" line has no retry button after an interrupt');
      await shot('slow-interrupted');
      const rows = await rowsOf(command, second);
      check(rows.filter(r => r.role === 'user').length === 1, 'The queued message was sent although the run was interrupted');
      report.checks.queueAndInterrupt = true;
    });

    stage = 'fail: retries then errored';
    await withApp(project, profile, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'fail', NARU_TEST_RT_RETRY_MS: '50' }, async ({ command, session, text, visible, shot, SEND }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      reply = await command({ ...SEND, prompt: '실패하는 요청' });
      check(reply.ok, 'Send: ' + JSON.stringify(reply));
      const failed = await until('Errored', async () => { const s = await session(); return s && s.status === 'errored' ? s : null; }, 30_000, 50);
      check(/503/.test(failed.error || ''), 'Error text: ' + failed.error);
      // One retry button that shows (the "중단됨" line keeps a hidden one of its own).
      await until('Error box with retry', async () => await visible('[data-role="session-retry"]') === 1 && /503/.test(await text('[data-role="session-error"]') || ''), 10_000);
      await shot('fail-errored');
      report.checks.retriesThenErrored = true;
    });

    stage = 'switch off';
    // The new runtime is the default (docs/CEF_CUTOVER.md, T7): the way back is NARU_AGENT_LEGACY=1.
    await withApp(project, profile, { NARU_AGENT_LEGACY: '1' }, async ({ ai, command, SEND }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      reply = await command({ ...SEND, prompt: '옛 구조 확인' });
      check(reply.ok, 'Send: ' + JSON.stringify(reply));
      const state = await until('Legacy answer', async () => {
        const s = await ai();
        const answers = (s.messages || []).filter(m => m.role === 'assistant');
        return answers.length && answers.at(-1).status === 'complete' && answers.at(-1).text.includes('옛 구조 확인') ? s : null;
      }, 30_000);
      const summary = state.workspace.conversations.find(c => c.id === state.workspace.active_id);
      check(!summary.runtime && !state.session, 'A conversation made without the switch is a v1 session');
      check(fs.readdirSync(sessions).length === 3, 'Session folders after the legacy conversation: ' + fs.readdirSync(sessions).length);
      report.checks.switchOff = true;
    });

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    const log = path.join(profile, 'naru-host.log');
    if (fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-15);
  } finally {
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^r2-rt-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'r2-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' runtime' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
