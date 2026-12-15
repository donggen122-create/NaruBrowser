'use strict';

// Account-free checks of the temporary bridges of the cutover (docs/CEF_CUTOVER.md 2.2 and 5.1,
// row T3) on the new agent runtime (NARU_AGENT_RT=1), with the debug-only fixture provider
// (NARU_TEST_RT_FIXTURE). One tab is driven through its page: DOM reads, clicks and keys sent
// to the page target over CDP. Never real mouse or keyboard input, never a window brought to
// the front.
//   bridges    fixture `echo` (the model answers with what it was given):
//              a message that begins with "/" in a conversation of the new runtime opens no
//              skill menu and is sent as typed, with no note row (the `/name` skills are gone
//              there: docs/CEF_R7_SKILLS.md, 3); a memory item is a text of `<contexts>` of the
//              prompt; the settings sections "기억" and "스킬" (the new list) show; a
//              routine that names a conversation says that every run is a new one, "지금 실행"
//              makes a conversation of its own with `routine_id` and the rules of "tools off",
//              and its end is the history entry; the search finds conversations by a word only
//              their answers have; the tasks page lists the sessions without "다시 요청".
//   attention  fixture `perm-write`: a write outside the allowed folders waits for approval ->
//              `tasks.attention` says which conversation, `approval` and the line of the card,
//              the toolbar badge is "1", the tasks page shows the session as waiting; after the
//              answer the badge is gone and `tasks.last_finished` names the run.
//   queue      fixture `slow`: three messages wait behind a running answer; one is taken out
//              with its button, one gets another text through the keyboard alone (Enter on
//              "고치기", typing, Enter), Escape closes an editor, a message that is gone is
//              refused with the conflict text.
// After every run of the app naru-host.log has to end with "clean shutdown".
// Screenshots (CDP capture) go to cef-host/t3-evidence/.
//
//   node tests/cef-cutover-live.cjs [--keep] [--only routinepause,sessionarchive,sessiondelete,sessionqueue,sessiondelivery,sessionsend,sessionshell,sessionwait,sessionstop,bridges,attention,queue,chatmemory,rememberrow,projectfiles,projectdoc,projectfolder,turnusage,turnbudget,searchjump,feedback,projectinstructions]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER'];
const STAGES = ['routinepause', 'sessionarchive', 'sessiondelete', 'sessionqueue', 'sessiondelivery', 'sessionsend', 'sessionshell', 'sessionwait', 'sessionstop', 'bridges', 'attention', 'queue', 'chatmemory', 'rememberrow', 'projectfiles', 'projectdoc', 'projectfolder', 'turnusage', 'turnbudget', 'searchjump', 'feedback', 'projectinstructions'];
const PAGE = name => A.CONVERSATION.replace('conversation.html', name + '.html');
// The state is asked for about twice a second, not faster.
const STATE_MS = 500;

const MEMORY = '사용자는 감귤차를 좋아한다';
const MEMORY_WORD = '감귤차';
const SKILL_MESSAGE = '/요약 고래에 대한 글';
const ROUTINE = '아침 요약';
const ROUTINE_PROMPT = '오늘 할 일을 정리해 줘';
const ECHO_ANSWER = '받은 요청을 그대로 적습니다.';
const QUEUE_CONFLICT = '이 대기 메시지는 이미 보냈거나 지워졌거나 바뀌었습니다.';

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const full = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo', ...env };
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
  if (!record) return true;
  if (!record.exited) await H.browserClose(record.port).catch(() => {});
  try { await until('Browser exit', () => record.exited, 50_000); } catch { record.child.kill(); return false; }
  return record.exitCode === 0;
}

const hostLog = profile => {
  const file = path.join(profile, 'naru-host.log');
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').trim().split('\n') : [];
};

const q = selector => JSON.stringify(selector);

// One run of the app with the conversation page in one tab; `go` takes that tab to another page
// of the extension, so the page that is looked at is always the one in front of its window.
async function withApp(project, profile, env, body) {
  const port = await A.reservePort();
  const linesBefore = hostLog(profile).length;
  const record = startApp(project, profile, port, { NARU_AGENT_RT: '1', ...env });
  let page;
  let result;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    // Keys reach the page without its window being in front of anything.
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const ready = await until('Echo provider', async () => { const s = await ai(); return s.workspace && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(ready.agent_settings, 'The new runtime is not what new conversations run on: no ai.agent_settings');
    const command = body_ => A.commandOf(page, body_);
    const session = async () => (await ai()).session || null;
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const shot = async name => {
      const dir = path.join(project, 'cef-host', 't3-evidence');
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, name + '.png'), await H.screenshot(page));
    };
    // The same tab goes to another page of the extension.
    const go = async name => {
      await page.evaluate('location.href = ' + q(PAGE(name)) + '; null');
      await until('Page ' + name, () => page.evaluate('location.href.startsWith(' + q(PAGE(name)) + ') && document.readyState === "complete" && !!document.querySelector("#app > *")'), 20_000, 200);
      await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    };
    // A key as the page gets it from a keyboard: `text` makes the key a character too, which is
    // what presses a focused button with Enter.
    const key = async (name, code, vk, typed) => {
      await page.send('Input.dispatchKeyEvent', { type: typed ? 'keyDown' : 'rawKeyDown', key: name, code, windowsVirtualKeyCode: vk, ...(typed ? { text: typed } : {}) });
      await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: name, code, windowsVirtualKeyCode: vk });
    };
    const enter = () => key('Enter', 'Enter', 13, '\r');
    // Sends a message the way a user does: typed into the composer, sent with its button.
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
    };
    const idle = (after = null) => until('Run finished', async () => {
      const s = await session();
      return s && s.status === 'idle' && !s.suspension && s.last_row_id !== null && (after === null || s.last_row_id !== after) ? s : null;
    }, 60_000, STATE_MS);
    result = await body({ page, port, ai, command, session, text, texts, visible, shot, go, key, enter, say, idle });
  } finally {
    page?.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
  const added = hostLog(profile).slice(linesBefore);
  check(added.length && /clean shutdown/.test(added[added.length - 1]), 'naru-host.log does not end with "clean shutdown": ' + added.slice(-3).join(' | '));
  return result;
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
const lastAnswer = rows => textOf(rows.filter(r => r.role === 'assistant').pop() || {});
const sessionDir = (profile, id) => {
  const root = path.join(profile, 'naru', 'ai', 'sessions');
  const name = fs.readdirSync(root).find(entry => entry.endsWith('_' + id));
  check(name, 'No session folder for ' + id);
  return path.join(root, name);
};
const storedSession = (profile, id) => JSON.parse(fs.readFileSync(path.join(sessionDir(profile, id), 'session.json'), 'utf8'));

function profileCli(project, profile, hostEnv = {}, group = 'sessions') {
  const cli = path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cli.exe');
  const exec = require('node:util').promisify(require('node:child_process').execFile);
  const options = { windowsHide: true, encoding: 'utf8', timeout: 40_000, env: { ...process.env, ...hostEnv } };
  const words = (...args) => ['--profile', profile, '--json', group, ...args];
  const run = async (...args) => JSON.parse((await exec(cli, words(...args),
    args[0] === 'wait' ? { ...options, timeout: 65_000 } : options)).stdout);
  const runStdin = async (text, ...args) => {
    const result = exec(cli,words(...args),options);
    result.child.stdin.end(text,'utf8');
    return JSON.parse((await result).stdout);
  };
  const hidden = (exe, args) => exec('pwsh', ['-NoProfile', '-File', path.join(__dirname, 'helpers', 'hidden-desktop.ps1'),
    '-Exe', exe, '-ArgumentsBase64', Buffer.from(JSON.stringify(args), 'utf8').toString('base64')], options);
  const cold = async body => {
    const before = hostLog(profile).length;
    const freshLog = () => hostLog(profile).slice(before);
    try { await body((...args) => hidden(cli, words(...args)), before); }
    finally {
      const pid = Number(/start pid=(\d+)/.exec(freshLog().join('\n'))?.[1]);
      if (pid) {
        await until('Awakened browser ready to close', () => freshLog().some(line => line.includes('browser created id=')), 30_000);
        const ps = path.join(process.env.SystemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
        await hidden(ps, ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', path.join(__dirname, 'helpers', 'desktop-windows.ps1'),
          '-BrowserPid', String(pid), '-CloseBrowser', '-WaitSeconds', '12']);
        await until('Awakened host closed cleanly', () => /clean shutdown/.test(freshLog().at(-1) || ''), 30_000);
      }
    }
    check(freshLog().filter(line => line.includes('start pid=')).length === 1, 'Unexpected cold host count');
  };
  return { run, runStdin, cold };
}

// Removes a folder this test made: only directly below .tools/smoke, never a link.
function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

// HH:MM of the local clock, `hours` from now: a daily routine that is not due while the test runs.
function laterToday(hours) {
  const at = new Date(Date.now() + hours * 3_600_000);
  return String(at.getHours()).padStart(2, '0') + ':' + String(at.getMinutes()).padStart(2, '0');
}

async function run(project, keep, only) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, notes: [] };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 't3-live-'));
  const outside = fs.mkdtempSync(path.join(root, 't3-out-'));
  report.profile = profile;
  report.outside = outside;
  const has = name => only.includes(name);
  let stage = 'bridges';
  try {
    if (has('routinepause')) {
      stage = 'routinepause';
      const profile = fs.mkdtempSync(path.join(outside, 'routine-pause-profile-'));
      const hostEnv = {NARU_TEST_RT_FIXTURE:'echo', NARU_TEST_CHAT_FIXTURE:'echo'};
      const {run, cold} = profileCli(project, profile, hostEnv, 'routines');
      const detail = async id => (await run('get', id)).routine;
      const fixture = await withApp(project, profile, hostEnv, async ({ai, command}) => {
        async function create(name) {
          check((await command({type:'ai_routine_create', name, prompt:'예약 시험', schedule:{kind:'daily',time:laterToday(5)}, conversation:'new',tool_mode:'off'})).ok, 'Routine creation failed');
          return (await ai()).routines.items.find(item => item.name === name).id;
        }
        const id = await create('멈추고 다시 시작할 루틴');
        const other = await create('그대로 둘 루틴');
        const original = await detail(other);
        const pause = await run('pause', id);
        check(pause.ok && pause.id === id && pause.paused === true, 'Pause receipt mismatch');
        await until('Open browser marks only the target paused', async () => {
          const rows = (await ai()).routines.items;
          return rows.find(r => r.id === id)?.paused && rows.find(r => r.id === other)?.paused === false;
        });
        const paused = await detail(id);
        check(paused.status === 'paused' && paused.next_run_at_ms === null && (await run('pause', id)).paused, 'Repeated pause changed the target');
        check(JSON.stringify(original) === JSON.stringify(await detail(other)), 'Pause changed another routine');
        return {id,other,original};
      });
      check((await detail(fixture.id)).status === 'paused', 'Pause did not survive closing the browser');
      await cold(async runHidden => {
        await runHidden('resume', fixture.id);
        const resumed = await detail(fixture.id);
        check(resumed.status === 'active' && resumed.next_run_at_ms > Date.now(), 'Cold resume did not schedule the next run');
        const again = await run('resume', fixture.id);
        check(again.ok && again.id === fixture.id && again.paused === false && (await detail(fixture.id)).next_run_at_ms === resumed.next_run_at_ms, 'Repeated resume changed the schedule');
      });
      check((await detail(fixture.id)).status === 'active' && JSON.stringify(fixture.original) === JSON.stringify(await detail(fixture.other)), 'Restart changed a saved routine unexpectedly');
      report.checks.routinepause = {warmPause:true, coldResume:true, retryKeptSchedule:true, otherRoutineUnchanged:true};
    }
    if (has('sessionarchive')) {
      stage = 'sessionarchive';
      const profile = fs.mkdtempSync(path.join(outside, 'archive-profile-'));
      const { run, cold } = profileCli(project, profile);
      const target = await withApp(project, profile, {NARU_AGENT_RT:'1', NARU_TEST_RT_FIXTURE:'echo'}, async ({page, ai, command, say, idle}) => {
        const create = async () => {
          check((await command({type:'ai_new_conversation',project_id:null})).ok, 'Cannot create fixture conversation');
          return (await ai()).workspace.active_id;
        };
        const id = await create();
        await say('보관 전후에 유지할 메시지');
        await idle();
        const original = (await run('inspect',id)).messages;
        check(original.some(m=>m.role==='assistant') && original.some(m=>m.role==='user'),'Missing saved exchange');
        const other = await create();
        await until('Other chat selected',async () => (await ai()).session?.id === other);
        const draft = '선택된 대화의 초안';
        await page.typeInto('[data-role="prompt"]',draft);
        for (const [verb, archived] of [['archive',true],['archive',true],['restore',false],['restore',false]]) {
          const result = await run(verb,id);
          check(result.ok && result.id===id && result.archived===archived,'Unexpected archive reply');
          const workspace = (await ai()).workspace;
          check(workspace.active_id===other && workspace.conversations.some(c=>c.id===id && c.archived===archived),'Browser archive state disagrees');
          check(await page.evaluate("document.querySelector('[data-role=prompt]').value") === draft, 'The selected draft changed');
        }
        check(JSON.stringify((await run('inspect',id)).messages)===JSON.stringify(original),'Transcript changed');
        return id;
      });
      await cold(async (runHidden, before) => {
        let missingCode;
        try { await runHidden('archive', require('node:crypto').randomUUID()); }
        catch(error) { missingCode=error.code; }
        check(missingCode===1 && hostLog(profile).length===before,'A missing conversation started the host');
        await runHidden('archive', target);
        check((await run('list','--archived')).sessions.some(c=>c.id===target),'Cold archive failed');
        check((await run('restore',target)).archived===false && (await run('list')).sessions.some(c=>c.id===target),'Restore in awakened host failed');
      });
      report.checks.sessionArchive={warmArchiveAndRestore:true,repeatedRequestsPreservedDraft:true,transcriptUnchanged:true,
        coldArchive:true,missingIdDidNotStartBrowser:true,awakenedHostCount:1,cleanShutdown:true};
    }
    if (has('sessiondelete')) {
      stage = 'sessiondelete';
      const profile = fs.mkdtempSync(path.join(outside, 'delete-profile-'));
      const { run, cold } = profileCli(project, profile);
      const expectFailure = async (code, message, ...args) => {
        try { await run(...args); }
        catch (error) {
          check(error.code === code && !error.stdout && message.test(error.stderr), 'Unexpected delete failure: ' + error.message);
          return;
        }
        throw new CheckFailure('Delete unexpectedly succeeded: ' + args.join(' '));
      };
      const { archived, archivedDir, other } = await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({ page, ai, command, say, idle }) => {
        const create = async prompt => {
          check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'Could not create a test conversation');
          await say(prompt);
          return (await idle()).id;
        };
        const archived = await create('종료 후 삭제할 보관 대화');
        const archivedDir = sessionDir(profile, archived);
        const target = await create('브라우저가 열린 상태에서 삭제할 대화');
        const targetDir = sessionDir(profile, target);
        const other = await create('삭제 후에도 유지할 대화');
        check((await run('archive', archived)).archived === true, 'Could not prepare the archived conversation');
        const draft = '다른 대화에 남겨 둔 입력';
        await page.typeInto('[data-role="prompt"]', draft);

        await expectFailure(2, /--yes/, 'delete', target);
        check(fs.existsSync(targetDir) && (await ai()).workspace.conversations.some(c => c.id === target), 'Unconfirmed delete removed the target');
        const reply = await run('delete', target, '--yes');
        check(reply.ok && reply.deleted === target && !fs.existsSync(targetDir), 'Warm delete did not remove the session folder');
        await expectFailure(1, /naru-cli:/, 'delete', target, '--yes');
        const workspace = (await ai()).workspace;
        check(workspace.active_id === other && !workspace.conversations.some(c => c.id === target), 'Warm delete changed the selected conversation or kept the target');
        check(await page.evaluate("document.querySelector('[data-role=prompt]').value") === draft, 'Warm delete changed the selected draft');
        return { archived, archivedDir, other };
      });

      await cold(async runHidden => {
        check(fs.existsSync(archivedDir) && (await run('list', '--archived')).sessions.some(c => c.id === archived), 'Archived target missing before cold delete');
        await runHidden('delete', archived, '--yes');
        check(!fs.existsSync(archivedDir) && !(await run('list', '--archived')).sessions.some(c => c.id === archived), 'Cold delete kept the archived target or its folder');
        check((await run('list')).sessions.some(c => c.id === other), 'Cold delete removed the other conversation');
      });
      report.checks.sessionDelete = { confirmationRequired: true, warmFolderRemoved: true, otherDraftPreserved: true,
        missingIdRejected: true, coldArchivedFolderRemoved: true, awakenedHostCount: 1, cleanShutdown: true };
    }
    if (has('sessionqueue')) {
      stage = 'sessionqueue';
      const profile = fs.mkdtempSync(path.join(outside, 'queue-cli-profile-'));
      const { run, cold } = profileCli(project, profile);
      const followUps = ['첫 번째 대기 메시지', '두 번째 대기 메시지'];
      const edited = 'CLI에서 고친 첫 번째 대기 메시지\n편집한 메시지의 두 번째 줄';
      const queueMatches = (queue, expected) => Array.isArray(queue) && queue.length === expected.length
        && queue.every((item, i) => item.text === expected[i].text
          && Number.isSafeInteger(item.timestamp) && item.timestamp === expected[i].timestamp);
      const checkQueue = async (id, expected) => {
        const result = await run('queue', id);
        check(result.ok === true && result.id === id && result.total === expected.length
          && queueMatches(result.queued_messages, expected), 'Unexpected CLI queue: ' + JSON.stringify(result));
      };
      const { id, remaining, removedTimestamp } = await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'slow' }, async ({ page, ai, command, say, session, texts }) => {
        await say('후속 메시지를 기다릴 실행');
        const running = await until('Session running', async () => {
          const current = await session();
          return current?.status === 'running' ? current : null;
        });
        for (const prompt of followUps) await say(prompt);
        const waiting = await until('Both follow-ups queued', async () => {
          const current = await session();
          return current?.id === running.id && current.status === 'running'
            && current.queued?.map(item => item.text).join('|') === followUps.join('|') ? current.queued : null;
        });
        const id = running.id;
        await checkQueue(id, waiting);
        // Freeze the saved transcript and prevent the slow answer from consuming the queue during the edits.
        check((await command({ type: 'ai_cancel' })).ok, 'Could not stop the slow fixture');
        await until('Slow fixture interrupted', async () => (await session())?.status === 'interrupted');
        const original = (await run('inspect', id)).messages;
        check(original.some(message => message.role === 'user'), 'Missing transcript before queue edits');

        check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'Could not create another conversation');
        const other = await until('Other conversation selected', async () => {
          const current = await session();
          return current?.id && current.id !== id ? current.id : null;
        });
        const draft = '다른 대화에 남겨 둔 초안';
        await page.typeInto('[data-role="prompt"]', draft);
        const otherStillSelected = async () => (await ai()).workspace.active_id === other
          && await page.evaluate('document.querySelector(\'[data-role="prompt"]\')?.value') === draft;
        await until('Other draft visible', otherStillSelected);

        const [first, second] = waiting;
        const expected = [{ ...first, text: edited }, second];
        const edit = await run('queue', id, 'edit', String(first.timestamp), edited);
        check(edit.ok === true && edit.id === id && edit.updated_timestamp === first.timestamp,
          'Unexpected CLI queue edit: ' + JSON.stringify(edit));
        await checkQueue(id, expected);
        check(await otherStillSelected(), 'Queue edit changed the active conversation or its draft');

        const remove = await run('queue', id, 'remove', String(second.timestamp));
        check(remove.ok === true && remove.id === id && remove.removed_timestamp === second.timestamp,
          'Unexpected CLI queue removal: ' + JSON.stringify(remove));
        const stale = await run('queue', id, 'remove', String(second.timestamp)).then(() => null, error => error);
        check(stale?.code === 1 && !stale.stdout && stale.stderr.includes(QUEUE_CONFLICT),
          'Stale CLI queue removal was not rejected as a conflict');
        const remaining = expected.slice(0, 1);
        await checkQueue(id, remaining);
        check(await otherStillSelected(), 'Queue removal changed the active conversation or its draft');
        check(JSON.stringify((await run('inspect', id)).messages) === JSON.stringify(original),
          'Queue edits changed the saved transcript');

        check((await command({ type: 'ai_select_conversation', id })).ok, 'Could not reopen the conversation with the queue');
        await until('Edited queue visible in the browser', async () => {
          const current = await session();
          return current?.id === id && queueMatches(current.queued, remaining)
            && (await texts('[data-role="queued-text"]')).join('|') === edited.replace('\n', ' ');
        });
        return { id, remaining, removedTimestamp: second.timestamp };
      });
      const linesBefore = hostLog(profile).length;
      await checkQueue(id, remaining);
      await delay(500);
      check(hostLog(profile).length === linesBefore, 'Reading the closed profile queue started the browser');
      await cold(async (runHidden, before) => {
        const stale = await runHidden('queue', id, 'remove', String(removedTimestamp)).then(() => null, error => error);
        check(stale?.code === 1 && hostLog(profile).length === before, 'A stale removal started the closed profile browser');
        await runHidden('queue', id, 'remove', String(remaining[0].timestamp));
        await checkQueue(id, []);
      });
      report.checks.sessionQueue = { runInProgress: true, orderAndTextPreserved: true,
        savedQueueReadWithoutStartingBrowser: true, total: followUps.length,
        editedAndRemovedInBackground: true, activeDraftAndTranscriptPreserved: true, staleRemoveRejected: true,
        coldStaleRemoveDidNotStartBrowser: true, coldRemove: true, awakenedHostCount: 1, cleanShutdown: true };
    }
    if (has('sessiondelivery')) {
      stage = 'sessiondelivery';
      const profile = fs.mkdtempSync(path.join(outside, 'delivery-cli-profile-'));
      const { run } = profileCli(project, profile);
      await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'slow' }, async ({ page, ai, command, say, session }) => {
        const promptSelector = '[data-role="prompt"]';
        const draft = '순서 변경과 전송 중 유지할 초안';
        const newChat = async () => {
          check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'Could not create a test conversation');
          return (await ai()).workspace.active_id;
        };
        const other = await newChat();
        const id = await newChat();
        check(other && id && other !== id, 'Did not create two distinct conversations');
        await say('대기열을 준비할 실행');
        await until('Delivery fixture running', async () => {
          const current = await session();
          return current?.id === id && current.status === 'running';
        });
        const followUps = ['순서를 확인할 첫째 메시지', '즉시 보낼 둘째 메시지', '순서를 확인할 셋째 메시지'];
        for (const prompt of followUps) await say(prompt);
        const [first, second, third] = await until('Delivery fixture queued', async () => {
          const current = await session();
          return current?.id === id && current.status === 'running'
            && current.queued?.map(item => item.text).join('|') === followUps.join('|') ? current.queued : null;
        });
        const checkQueue = async (...expected) => {
          const queue = await run('queue', id);
          check(queue.ok && queue.id === id && queue.total === expected.length
            && JSON.stringify(queue.queued_messages.map(item => [item.timestamp, item.text]))
              === JSON.stringify(expected.map(item => [item.timestamp, item.text])),
          'Unexpected delivery queue: ' + JSON.stringify(queue));
        };
        const checkSelected = async () => {
          const state = await ai();
          return state.workspace.active_id === other && state.session?.id === other && state.session.status === 'idle'
            && await page.evaluate('document.querySelector(' + q(promptSelector) + ')?.value') === draft;
        };
        const expectConflict = async (...args) => {
          const error = await run('queue', id, ...args).then(() => null, failure => failure);
          check(error?.code === 1 && !error.stdout
            && (error.stderr.includes(QUEUE_CONFLICT) || error.stderr.includes('대기열이 바뀌었습니다.')),
          'Expected a stale queue conflict: ' + args.join(' '));
        };

        check((await command({ type: 'ai_select_conversation', id: other })).ok, 'Could not switch to the other conversation');
        await until('Other conversation selected for delivery', async () => (await session())?.id === other);
        await page.typeInto(promptSelector, draft);
        await until('Other conversation draft ready', checkSelected);

        const before = await run('queue', id, 'move', String(third.timestamp), '--before', String(first.timestamp));
        check(before.ok === true && before.id === id && before.moved_timestamp === third.timestamp
          && before.before_timestamp === first.timestamp, 'Unexpected move-before reply: ' + JSON.stringify(before));
        await checkQueue(third, first, second);
        const end = await run('queue', id, 'move', String(first.timestamp), '--end');
        check(end.ok === true && end.id === id && end.moved_timestamp === first.timestamp
          && end.before_timestamp === null, 'Unexpected move-to-end reply: ' + JSON.stringify(end));
        await checkQueue(third, second, first);
        check(await checkSelected(), 'Queue moves changed the active conversation or its draft');

        check((await run('stop', id)).stop_requested === id, 'Could not pause delivery fixture before sending one item');
        await until('Delivery fixture paused', async () => (await run('inspect', id, '--latest')).session.saved_status === 'interrupted');
        const sent = await run('queue', id, 'send-now', String(second.timestamp));
        check(sent.ok === true && sent.id === id && sent.send_requested_timestamp === second.timestamp,
          'Unexpected send-now reply: ' + JSON.stringify(sent));
        await expectConflict('send-now', String(second.timestamp));
        await expectConflict('move', String(second.timestamp), '--end');
        await expectConflict('move', String(first.timestamp), '--before', String(second.timestamp));
        await checkQueue(third, first);
        const delivered = async () => (await rowsOf(command, id)).filter(row => row.role === 'user' && followUps.includes(textOf(row))).map(textOf);
        const deliveredOnce = await until('User row recorded for the immediate delivery', async () => {
          const messages = await delivered();
          return messages.length ? messages : null;
        });
        check(deliveredOnce.length === 1 && deliveredOnce[0] === second.text, 'The target conversation did not receive exactly one selected message');
        check(await checkSelected(), 'Queue delivery changed the active conversation or its draft');
      });
      report.checks.sessionDelivery = { moveBeforeAndEndPreservedQueue: true, otherDraftPreserved: true,
        staleTargetAndAnchorRejected: true, selectedMessageDeliveredOnce: true, cleanShutdown: true };
    }
    if (has('sessionsend')) {
      stage = 'sessionsend';
      const profile = fs.mkdtempSync(path.join(outside, 'send-cli-profile-'));
      const fixture = { NARU_AGENT_RT:'1', NARU_TEST_RT_FIXTURE:'echo', NARU_TEST_CHAT_FIXTURE:'echo' };
      const { run, runStdin, cold } = profileCli(project, profile, fixture);
      const first = 'CLI에서 시작한 새 요청';
      const second = '실행 중에 보낸 후속 요청\n두 번째 줄도 보존합니다.';
      const reopened = '다시 연 대화에서 받을 요청';
      const accepted = (reply, id) => reply.ok === true && reply.id === id && reply.message_accepted === true;
      const { id, archived } = await withApp(project, profile, { NARU_TEST_RT_FIXTURE:'slow' }, async ({ page, ai, command, session }) => {
        const newChat = async () => {
          check((await command({ type:'ai_new_conversation', project_id:null })).ok, 'Could not create ordinary conversation');
          return (await ai()).workspace.active_id;
        };
        const archived = await newChat();
        const id = await newChat();
        const other = await newChat();
        check(archived && id && other && new Set([archived,id,other]).size === 3,'Expected three ordinary conversations');
        check((await run('archive', archived)).archived === true,'Could not archive the test conversation');
        const draft = '다른 대화에서 작성 중인 텍스트';
        await until('Other composer ready', async()=> (await session())?.id === other
          && await page.evaluate("!!document.querySelector('[data-role=prompt]:not(:disabled)')"));
        await page.typeInto('[data-role="prompt"]', draft);
        const fromPage = await command({type:'ai_session_send_message',conversation_id:id,text:'화면 경로 거절 시험'});
        check(fromPage.error === 'forbidden_command', 'The profile-control operation was exposed to the renderer');
        check(accepted(await run('send', id, first),id), 'Idle conversation did not accept a message');
        const started = await until('Idle target began a turn', async()=>{
          const state = await run('inspect',id);
          return state.session.saved_status === 'running' && state.messages.filter(item => item.role === 'user' && item.text === first).length === 1;
        });
        check(started && accepted(await runStdin(second,'send',id,'--stdin'),id), 'Running conversation did not accept stdin');
        const queue = await run('queue',id);
        check(queue.total === 1 && queue.queued_messages[0].text === second,'The multiline follow-up did not wait in the target queue');
        check((await run('inspect',other)).messages.length === 0 && (await ai()).workspace.active_id === other
          && await page.evaluate("document.querySelector('[data-role=prompt]')?.value") === draft,'Other conversation or draft changed');
        check((await run('stop',id)).stop_requested === id,'Could not stop the slow test fixture');
        await until('Interrupted run persisted',async()=>(await run('inspect',id)).session.saved_status === 'interrupted');
        return { id, archived };
      });
      await cold(async (runHidden, before) => {
        for (const invalid of [archived,require('node:crypto').randomUUID()]) {
          const error = await runHidden('send',invalid,reopened).then(()=>null,e=>e);
          check(error?.code === 1 && hostLog(profile).length === before,'Invalid cold send woke the browser');
        }
        await runHidden('send',id,reopened);
        await until('Cold user message and local provider reply persisted', async()=>{
          const messages = (await run('inspect',id)).messages;
          const at = messages.findIndex(item=>item.role==='user' && item.text===reopened);
          return at>=0 && messages.filter(item=>item.role==='user' && item.text===reopened).length===1
            && messages.slice(at+1).some(item=>item.role==='assistant' && item.text.includes(ECHO_ANSWER));
        });
      });
      report.checks.sessionSend = { idleStarted:true, runningMultilineQueued:true, otherDraftPreserved:true, rendererRouteDenied:true,
        invalidColdTargetsDidNotLaunch:true, coldMessageRecordedOnce:true, coldProviderAnswered:true, awakenedHostCount:1, cleanShutdown:true };
    }
    if (has('sessionshell')) {
      stage = 'sessionshell';
      const profile = fs.mkdtempSync(path.join(outside, 'shell-cli-profile-'));
      const {run} = profileCli(project,profile);
      const cli = path.join(project,'target','cef','bundle','naru-cef','naru-cli.exe');
      const exec = require('node:util').promisify(require('node:child_process').execFile);
      const shell = async (id, lines) => {
        const child = exec(cli,['--profile',profile,'--json','sessions','shell',id],{windowsHide:true,encoding:'utf8',timeout:45000});
        child.child.stdin.end(lines.join('\r\n'),'utf8');
        const {stdout,stderr} = await child;
        check(!stderr,'Unexpected prompt on piped input');
        return stdout.trim().split(/\r?\n/).map(row => JSON.parse(row));
      };
      const id = await withApp(project,profile,{NARU_AGENT_RT:'1',NARU_TEST_RT_FIXTURE:'echo'},async({ai,command}) => {
        check((await command({type:'ai_new_conversation',project_id:null})).ok,'No target conversation');
        const target = (await ai()).workspace.active_id;
        check((await command({type:'ai_new_conversation',project_id:null})).ok,'No other conversation');
        const other = (await ai()).workspace.active_id;
        const first = '셸에서 보낸 첫 요청', second = '/두 번째 요청';
        const replies = await shell(target,[first,'/wait 20','/'+second,'/wait 20','/queue','/latest','/exit','셸 종료 뒤 무시할 줄']);
        check(replies.length === 6 && [0,2].every(i => replies[i].id === target && replies[i].message_accepted),'Missing send receipts');
        for (const [i,question] of [[1,first],[3,second]]) {
          check(replies[i].ok && replies[i].latest_answer?.text?.includes(question),'Wait did not return the matching answer');
        }
        check(replies[4].queued_messages.length === 0 && replies[5].latest_answer.text === replies[3].latest_answer.text,'Wrong queue or saved answer');
        const users = (await run('inspect',target)).messages.filter(m => m.role === 'user').map(m => m.text);
        check(JSON.stringify(users) === JSON.stringify([first,second]),'Unexpected transcript or post-exit send');
        check((await ai()).workspace.active_id === other,'Shell switched the visible conversation');
        return target;
      });
      const before = hostLog(profile).length;
      const cold = await shell(id,['/latest','/queue']);
      check(cold.length === 2 && cold[0].latest_answer?.text && hostLog(profile).length === before,'Cold shell read started the browser');
      report.checks.sessionShell = {twoMatchingAnswers:true,escapedSlashDelivered:true,sameConversation:true,
        visibleConversationPreserved:true,ignoredAfterExit:true,closedProfileStayedClosed:true,eofExited:true,cleanShutdown:true};
    }
    if (has('sessionwait')) {
      stage = 'sessionwait';
      const profile = fs.mkdtempSync(path.join(outside, 'wait-cli-profile-'));
      const { run } = profileCli(project,profile);
      const failedWait = (id,seconds) => run('wait',id,'--timeout',String(seconds)).then(
        () => { throw new Error('Expected wait to return exit code 1'); },
        error => { check(error.code === 1 && error.stdout,'Expected a JSON wait observation'); return JSON.parse(error.stdout); }
      );
      const id = await withApp(project,profile,{ NARU_TEST_RT_FIXTURE:'slow' },async ({session,say,command}) => {
        await say('기다림을 끝내도 브라우저는 답변을 계속 작성합니다.');
        const running = await until('Initial slow turn running', async()=>{const s=await session();return s?.status==='running' && s;});
        const id = running.id;
        const timed = await failedWait(id,1);
        check(timed.id===id && timed.ok===false && timed.timed_out===true && timed.saved_status==='running' && timed.latest_answer===null,'Wrong timeout observation');
        check((await session())?.status==='running','Wait timeout changed the live run');
        const completed = await run('wait',id,'--timeout','45');
        check(completed.ok && !completed.timed_out && completed.id===id && completed.saved_status==='idle','Wait did not finish on the idle state');
        const answer = lastAnswer(await rowsOf(command,id));
        check(answer && completed.latest_answer?.text===answer,'Wait result differs from the completed transcript');
        await say('두 번째 답변은 사용자가 중단합니다.');
        await until('Second slow turn running',async()=>(await session())?.status==='running');
        const stopped = failedWait(id,15);
        check((await run('stop',id)).stop_requested===id,'Could not stop the second fixture turn');
        const interrupted = await stopped;
        check(interrupted.id===id && !interrupted.ok && !interrupted.timed_out && interrupted.saved_status==='interrupted' && interrupted.latest_answer===null,'Interrupted wait returned an older answer');
        return id;
      });
      const before = hostLog(profile).length;
      const cold = await failedWait(id,0);
      check(cold.saved_status==='interrupted' && !cold.timed_out && hostLog(profile).length===before,'Read-only wait woke a closed browser');
      report.checks.sessionWait={timeoutExitCode:1,runContinued:true,answerMatchedTranscript:true,interruptedExitCode:1,
        staleAnswerSuppressed:true,closedProfileStayedClosed:true,cleanShutdown:true};
    }
    if (has('sessionstop')) {
      stage = 'sessionstop';
      const profile = fs.mkdtempSync(path.join(outside, 'stop-profile-'));
      await withApp(project, profile, {NARU_AGENT_RT:'1', NARU_TEST_RT_FIXTURE:'slow'}, async ({page, ai, command, say}) => {
        const cli = path.join(project,'target','cef','bundle','naru-cef','naru-cli.exe');
        const exec = require('node:util').promisify(require('node:child_process').execFile);
        const run = async (folder, ...words) => {
          const {stdout} = await exec(cli, ['--profile',folder,'--json','sessions',...words], {windowsHide:true,encoding:'utf8',timeout:16000});
          return JSON.parse(stdout);
        };
        const newChat = async () => {
          check((await command({type:'ai_new_conversation',project_id:null})).ok, 'Could not create session');
          return (await ai()).workspace.active_id;
        };
        await until('Workspace ready for stop', async () => (await ai()).workspace.ready);
        const other = await newChat();
        const target = await newChat();
        check(other && target && other !== target, 'Missing distinct sessions');
        await say('중단할 실행');
        await until('Target running', async () => (await ai()).session?.status === 'running');
        await say('중단 뒤에도 대기할 메시지');
        await until('Queued follow-up', async () => (await ai()).session?.queued?.length === 1);
        check((await command({type:'ai_select_conversation',id:other})).ok, 'Could not switch away from the running chat');
        await until('Other session visible', async () => (await ai()).session?.id === other);
        const draft = '다른 대화에 남겨 둔 초안';
        await page.typeInto('[data-role=prompt]',draft);
        const offline = path.join(profile,'offline-stop-profile');
        fs.mkdirSync(offline);
        const mustReject = async (folder, id) => {
          try { await run(folder,'stop',id); }
          catch(error) { check(error.code === 1 && !error.stdout && error.stderr.includes('naru-cli:'), 'Unexpected CLI failure'); return; }
          throw Error('Unexpected stop success');
        };
        await mustReject(offline,target);
        await mustReject(profile,other);
        const reply = await run(profile.toUpperCase(),'stop',target);
        check(reply.ok && reply.stop_requested === target,'Running browser did not accept targeted stop');
        await until('Only target interrupted', async () => {
          const inspected = await run(profile,'inspect',target,'--latest');
          return inspected.session.saved_status === 'interrupted' && inspected.session.queued_messages === 1;
        });
        await mustReject(profile,target);
        check((await ai()).workspace.active_id === other && (await ai()).session?.status === 'idle','Other session changed');
        check(await page.evaluate("document.querySelector('[data-role=prompt]').value") === draft,'Other draft changed');
        report.checks.sessionStop = {backgroundSessionInterrupted:true, queuedFollowupsPreserved:1, activeSessionAndDraftPreserved:true,
          offlineProfileRejected:true, idleSessionRejected:true, repeatedStopRejected:true};
      });
    }
    if (has('searchjump')) {
      stage = 'searchjump';
      const stageProfile=fs.mkdtempSync(path.join(outside,'search-profile-'));
      await withApp(project,stageProfile,{NARU_TEST_RT_FIXTURE:'echo'},async ({page,port,say,idle,visible})=>{
        const role=name=>'[data-role="'+name+'"]';
        const term='초록 등대 기록';
        await say(term); const first=await idle();
        await say('별개의 두 번째 질문'); await idle(first.last_row_id);
        const draft='검색 중인 초안';
        await page.typeInto(role('prompt'),draft);
        const tab=await H.openTab(port,PAGE('tasks'));
        const tasks=(await H.attach(port,item=>item.id===tab.id,'Task search')).cdp;
        const focusIs=(who)=>page.evaluate(`document.activeElement?.matches(${q(role(who)+'[data-search-match=true]')}) && document.activeElement.innerText.includes(${q(term)})`);
        try {
          await until('Task search available',()=>tasks.evaluate("!!document.querySelector('[data-role=task-transcript-toggle]')"));
          await tasks.click(role('task-transcript-toggle')); await tasks.typeInto(role('task-transcript-input'),term);
          await tasks.click(role('task-transcript-go'));
          await until('Saved matching task',()=>tasks.evaluate("!!document.querySelector('[data-role=task-transcript-open]')"));
          await tasks.click(role('task-transcript-open'));
          await until('Original matching question focused',()=>focusIs('session-user'));
        } finally {tasks.close();}
        await page.click(role('conversation-menu-button')); await page.click(role('conversation-search-open'));
        await page.typeInto(role('conversation-search-input'),term); await page.click(role('conversation-search-go'));
        await until('Both user and answer matched',()=>page.evaluate("document.querySelectorAll('[data-role=conversation-search-result]').length>=2"));
        await page.click(role('conversation-search-next'));
        await until('Jump to answer enabled',()=>visible(role('conversation-search-jump')+':not(:disabled)'));
        await page.click(role('conversation-search-jump'));
        await until('Earlier answer focused',()=>focusIs('session-answer'));
        check(await page.evaluate(`document.querySelector('[data-role=prompt]').value===${q(draft)}`),'Search replaced the open tab draft');
        report.checks.searchJump={taskMatchFocused:true,earlierAssistantFocused:true,openDraftPreserved:true};
      });
    }
    if (has('turnbudget')) {
      stage = 'turnbudget';
      const stageProfile = fs.mkdtempSync(path.join(outside, 'budget-profile-'));
      await withApp(project,stageProfile,{NARU_TEST_RT_FIXTURE:'turn-budget'},async ({page,ai,command,say,idle,go,visible}) => {
        const input = '[data-role="access-turn-budget-input"]', save = '[data-role="access-turn-budget-save"]';
        async function setBudget(value) {
          await go('settings');
          await until('Budget setting visible', () => visible(input));
          await page.evaluate('document.querySelector(' + q(input) + ').value = ' + q(value));
          await page.click(save);
          await until('Save applied', async () => (await command({type:'ai_permission_settings_get'})).settings?.turn_token_budget === (value ? Number(value) : null));
          await go('conversation');
        }
        await setBudget('10');
        await say('시간을 확인해 주세요');
        const first = await idle();
        const id = (await ai()).workspace.active_id;
        const records = await rowsOf(command,id);
        check(records.filter(r => r.role === 'assistant').length === 1 && records.some(r => r.role === 'toolResult'), 'Expected one model response and its completed tool');
        await until('Budget notice visible',()=>visible('[data-role="session-turn-budget-notice"]'));
        await page.click('[data-role="session-usage-toggle"]');
        check((await page.evaluate('document.querySelector(\'[data-role="session-usage-panel"]\').innerText')).includes('공급자 보고 합계 12토큰'), 'Incorrect tokens in stopped turn');
        await setBudget('');
        await say('한 번 더 시간을 확인해 주세요');
        await idle(first.last_row_id);
        await until('Final response with budget cleared',()=>page.evaluate("document.body.innerText.includes('예산 해제 후 받은 최종 답변')"));
        report.checks.turnBudget={configured:10,reported:12,modelResponsesBeforeStop:1,toolResultSaved:true,newQuestionCompletedAfterClear:true};
      });
    }
    if (has('turnusage')) {
      stage = 'turnusage';
      const stageProfile = fs.mkdtempSync(path.join(outside, 'usage-profile-'));
      await withApp(project,stageProfile,{NARU_TEST_RT_FIXTURE:'echo'},async ({page,say,idle,visible}) => {
        await say('사용량을 보고하지 않는 시험 응답');
        await idle();
        const toggle = '[data-role="session-usage-toggle"]', panel = '[data-role="session-usage-panel"]';
        await until('Completed turn has usage', () => visible(toggle));
        await page.click(toggle);
        const text = await page.evaluate('document.querySelector(' + q(panel) + ').innerText');
        check(text.includes('모델 요청 1건') && text.includes('사용량 미보고 1건') && text.includes('공급자 보고 합계 미보고'), 'Missing usage was counted as measured');
        report.checks.turnUsage = {storedResponses:1, unreported:1, missingTotalShown:true};
      });
    }
    if (has('feedback')) {
      stage = 'feedback';
      const stageProfile = fs.mkdtempSync(path.join(outside, 'feedback-profile-'));
      await withApp(project, stageProfile, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({ page, port, ai, command, say, idle, visible, go }) => {
        await say('답변 하나를 평가합니다');
        await idle();
        const id = (await ai()).workspace.active_id;
        const before = await rowsOf(command, id);
        const row = before.find(r => r.role === 'assistant').id;
        const button = choice => '[data-role="session-feedback-' + choice + '"][data-row="' + row + '"]';
        const marked = (choice, on) => until('Feedback button ' + choice + ' ' + on,
          () => visible(button(choice) + '[aria-pressed="' + on + '"]'), 10000, 150);
        await marked('helpful', false);
        await page.click(button('helpful'));
        await marked('helpful', true);
        await go('settings');
        await go('conversation');
        await marked('helpful', true);
        const otherTab = await H.openTab(port, A.CONVERSATION);
        const other = (await H.attach(port, t => t.id === otherTab.id, 'Second feedback view')).cdp;
        const otherMarked = choice => until('Rating in second view', () => other.evaluate(
          'document.querySelector(' + q(button(choice)) + ')?.getAttribute("aria-pressed") === "true"'), 12000, 200);
        try {
          await otherMarked('helpful');
          const stale = await command({type:'ai_session_feedback', conversation_id:id, row_id:row,
            answer_at:before.find(r => r.id === row).timestamp, seen:null, value:'improve'});
          check(stale.ok && stale.applied === false && stale.feedback === 'helpful', 'A stale choice overwrote the rating');
          await page.click(button('improve'));
          await marked('improve', true);
          await otherMarked('improve');
        } finally { other.close(); }
        await marked('helpful', false);
        const rated = await command({type:'ai_session_rows', conversation_id:id, after:null, limit:100});
        check(rated.feedback[String(row)] === 'improve', 'Stored choice differs from the screen');
        await page.click(button('improve'));
        await marked('improve', false);
        const cleared = await command({type:'ai_session_rows', conversation_id:id, after:null, limit:100});
        check(!cleared.feedback?.[String(row)], 'Withdrawing a choice kept the rating');
        check(JSON.stringify(await rowsOf(command,id)) === JSON.stringify(before), 'Rating changed the transcript');
        report.checks.answerFeedback = { storedByRow:true, persistedOnReopen:true, twoViewsUpdated:true, staleChoicePreserved:true, switchedChoice:true, withdrawn:true, transcriptPreserved:true };
      });
    }
    if (has('projectinstructions')) {
      stage = 'projectinstructions';
      const fixtureProfile = fs.mkdtempSync(path.join(outside,'instructions-profile-'));
      await withApp(project,fixtureProfile,{NARU_TEST_RT_FIXTURE:'echo'},async ({page,port,ai,command,visible,go}) => {
        const needs = (label, ready) => until(label,ready,10000,150);
        const incoming = '이 프로젝트에서는 결론을 먼저 씁니다.\n🙂';
        const filename = path.join(outside,'AGENTS.md');
        fs.writeFileSync(filename,incoming);
        check((await command({type:'ai_create_project',name:'지침 시험',instructions:'이전 지침'})).ok,'Could not create project');
        const projectRow = async () => (await ai()).workspace.projects.find(p => p.name === '지침 시험');
        const id = (await projectRow()).id;
        const role = name => '[data-role="'+name+'"]';
        await go('settings');
        await needs('Project settings link',()=>visible('a[href="#projects"]'));
        await page.click('a[href="#projects"]');
        await needs('Project selection',()=>visible(role('project-select')));
        await page.evaluate(`(() => { const e=document.querySelector('[data-role=project-select]'); e.value=${q(id)}; e.dispatchEvent(new Event('change',{bubbles:true})); })()`);
        const draft = () => page.evaluate("document.querySelector('[data-role=project-instructions]').value");
        const pick = async () => {
          const {root} = await page.send('DOM.getDocument');
          const {nodeId} = await page.send('DOM.querySelector',{nodeId:root.nodeId,selector:role('project-instructions-file')});
          await page.send('DOM.setFileInputFiles',{nodeId,files:[filename]});
          await needs('Instruction preview',()=>visible(role('project-instructions-apply')));
        };
        await page.typeInto(role('project-instructions'),'작성 중인 지침');
        await pick();
        await page.click(role('project-instructions-cancel'));
        check(await draft() === '작성 중인 지침','Cancel lost the original draft');
        await pick();
        await page.click(role('project-instructions-apply'));
        check(await draft() === incoming && (await projectRow()).instructions === '이전 지침','Import saved without confirmation');
        const target = await H.openTab(port,A.CONVERSATION);
        const other = (await H.attach(port,t => t.id === target.id,'Second project screen')).cdp;
        try {
          await needs('Other view ready',async () => !!(await A.stateOf(other)).ai?.workspace?.ready);
          const changed = await A.commandOf(other,{type:'ai_update_project',id,name:'지침 시험',instructions:'다른 창에서 저장'});
          check(changed.ok,'Other window failed to save');
          await page.click(role('project-save'));
          await needs('Conflict visible',()=>visible(role('project-reload')));
          check(await draft() === incoming && (await projectRow()).instructions === '다른 창에서 저장','Stale save replaced source or lost draft');
          await page.click(role('project-reload'));
          await needs('Latest instructions in form',async () => await draft() === '다른 창에서 저장');
          await pick();
          await page.click(role('project-instructions-apply'));
          await page.click(role('project-save'));
          await needs('Imported instructions saved',async () => (await projectRow()).instructions === incoming);
        } finally {other.close();}
        report.checks.projectInstructions = {selectedFile:'AGENTS.md',cancelKeepsDraft:true,explicitApplyAndSave:true,staleSaveKeptOtherWindow:true,reloadedAndSaved:true};
      });
    }

    if (has('projectfolder')) {
      stage = 'projectfolder';
      const folder = fs.mkdtempSync(path.join(outside, 'reference-'));
      const home = fs.mkdtempSync(path.join(outside, 'project-folder-profile-'));
      await withApp(project,home,{NARU_TEST_RT_FIXTURE:'echo',NARU_TEST_PICK_FOLDER:folder},async ({page,ai,command,go,visible,say,idle})=>{
        const wait = (label, fn) => until(label,fn,12000,150);
        check((await command({type:'ai_create_project',name:'작업 폴더 시험',instructions:''})).ok,'Create project');
        const current = async ()=>(await ai()).workspace.projects.find(p=>p.name==='작업 폴더 시험');
        const id = (await current()).id;
        await go('settings');
        await wait('Projects link',()=>visible('a[href="#projects"]'));
        await page.click('a[href="#projects"]');
        await wait('Project selector',()=>visible('[data-role="project-select"]'));
        await page.evaluate(`(()=>{const e=document.querySelector('[data-role="project-select"]');e.value=${q(id)};e.dispatchEvent(new Event('change',{bubbles:true}));})()`);
        await page.click('[data-role="project-folder-pick"]');
        const meta = await wait('Saved working folder',async()=>{
          const m=(await current()).working_folder; return m?.name===path.basename(folder) && m.revision ? m : null;
        });
        check(!Object.hasOwn(meta,'path'),'Absolute directory leaked to shared state');
        check(!(await command({type:'ai_set_project_folder',project_id:id,expected:null,folder_id:null})).ok,'Stale view removed folder');
        await go('conversation');
        check((await command({type:'ai_new_conversation',project_id:id})).ok,'Open project chat');
        const chat = (await ai()).workspace.active_id;
        // Start the record before inspecting its permissions.
        await say('프로젝트의 첫 질문'); await idle();
        const roots = () => storedSession(home,chat).permission?.file || {};
        check(!(roots().readable_roots || []).length,'Project membership granted a folder');
        await page.click('[data-role="attach-add"]');
        await wait('Attach working folder',()=>visible('[data-role="attach-project-folder"]'));
        await page.click('[data-role="attach-project-folder"]');
        await wait('Directory chip',()=>visible('[data-role="attach-chip"][data-kind="folder"]'));
        check(!(roots().readable_roots || []).length,'Preview granted a folder');
        const before = (await ai()).session.last_row_id;
        await say('이 폴더를 참고해 주세요'); await idle(before);
        check((roots().readable_roots || []).some(p=>path.resolve(p).toLowerCase()===path.resolve(folder).toLowerCase()),'Folder not granted after send');
        check(!(roots().writable_roots || []).length,'Send granted write access');
        const ticket = await command({type:'ai_project_folder_attachment',project_id:id,conversation_id:chat,expected:meta.revision});
        check(ticket.ok && ticket.folder?.id,'Folder ticket unavailable');
        check((await command({type:'ai_new_conversation',project_id:null})).ok,'Open unrelated chat');
        const state = await ai();
        const other = await command({type:'ai_send',provider:state.provider,model:state.model,prompt:'다른 대화',attachments:[{type:'directory',id:ticket.folder.id}]});
        check(!other.ok,'Another conversation reused the project directory ticket');
        report.checks.projectWorkingFolder = {explicitPick:true,staleRefused:true,readOnlyOnSend:true,publicNameOnly:true,crossChatTicketRefused:true};
      });
    }
    if (has('projectdoc')) {
      stage = 'projectdoc';
      const profileDir = fs.mkdtempSync(path.join(outside, 'projectdoc-profile-'));
      const keep = '다음 회의는 목요일 오후 세 시입니다.';
      const omit = '선택하지 않은 문단';
      const fixture = require('./helpers/cef-document-fixture.cjs').packFixtureParts(outside, '회의.hwpx', {
        mimetype: 'application/hwp+zip',
        'Contents/content.hpf': '<package xmlns="http://www.idpf.org/2007/opf"><manifest><item id="s" href="Contents/section0.xml" media-type="application/xml"/></manifest><spine><itemref idref="s"/></spine></package>',
        'Contents/section0.xml': '<hs:sec xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section" xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph"><hp:p><hp:run><hp:t>' +
          omit.repeat(500) + '</hp:t></hp:run></hp:p><hp:p><hp:run><hp:t>' + keep + '</hp:t></hp:run></hp:p></hs:sec>',
      });
      await withApp(project, profileDir, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({page, ai, command, go, visible, say, idle}) => {
        const wait = (label, fn) => until(label, fn, 15000, 150);
        check((await command({type:'ai_create_project',name:'문서 발췌 시험',instructions:''})).ok,'Create project');
        const item = async () => (await ai()).workspace.projects.find(p => p.name === '문서 발췌 시험');
        const id = (await item()).id;
        const elsewhere = await page.evaluate(`naruApi.previewProjectDocument(new Blob(['sample']), 'sample.hwpx')`);
        check(elsewhere.ok === false && /허용|설정|forbidden/.test(elsewhere.error), 'Document preview should require settings: ' + elsewhere.error);
        await go('settings');
        await wait('Projects link',()=>visible('a[href="#projects"]'));
        await page.click('a[href="#projects"]');
        const role = name => '[data-role="project-file-' + name + '"]';
        await wait('Project selector',()=>visible('[data-role="project-select"]'));
        await page.evaluate(`(()=>{const e=document.querySelector('[data-role="project-select"]');e.value=${q(id)};e.dispatchEvent(new Event('change',{bubbles:true}));})()`);
        await wait('Picker enabled',()=>visible(role('pick')+':not(:disabled)'));
        const {root} = await page.send('DOM.getDocument');
        const {nodeId} = await page.send('DOM.querySelector',{nodeId:root.nodeId,selector:role('input')});
        await page.send('DOM.setFileInputFiles',{nodeId,files:[fixture]});
        await wait('Extracted document ready to select',()=>visible(role('source')));
        check(!((await item()).files || []).length && await visible(role('confirm')+':disabled'), 'Oversize original was selected or saved automatically');
        await page.evaluate(`(()=>{const e=document.querySelector(${q(role('source'))});const start=e.value.indexOf(${q(keep)});if(start<0)throw Error("Missing source text");e.focus();e.setSelectionRange(start,start+${keep.length})})()`);
        await page.click(role('use-excerpt'));
        await wait('Excerpt only',()=>page.evaluate(`document.querySelector(${q(role('preview-text'))}).textContent === ${q(keep)}`));
        check(!((await item()).files || []).length,'Preview wrote a project file');
        await page.click(role('confirm'));
        await wait('Confirmed',async()=>(await item()).files.some(f=>f.name==='회의.hwpx.txt' && f.bytes===Buffer.byteLength(keep)));
        await go('conversation');
        check((await command({type:'ai_new_conversation',project_id:id})).ok,'Open project chat');
        await say('이 프로젝트의 회의 시간');
        await idle();
        const answer = lastAnswer(await rowsOf(command,(await ai()).workspace.active_id));
        check(answer.includes(keep) && !answer.includes(omit),'Project chat did not receive exactly the excerpt');
        report.checks.projectDocument = { reviewedHancomDocument:true, onlyConfirmedExcerptSaved:true, laterChatReceivedExcerpt:true };
      });
    }
    if (has('projectfiles')) {
      stage = 'projectfiles';
      const stageProfile = fs.mkdtempSync(path.join(outside, 'projectfiles-profile-'));
      await withApp(project, stageProfile, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({ page, ai, command, visible, go, say, idle }) => {
        const label = '공유 참고자료';
        const rules = '이 프로젝트의 시험 지침';
        const title = '참고 노트.md';
        const contents = '프로젝트 참고자료의 시험 본문';
        const replacement = '교체본에만 들어 있는 개정 문장';
        const needs = (description, ready) => until(description, ready, 10000, 150);
        check((await command({ type: 'ai_create_project', name: label, instructions: rules })).ok, 'Could not create project');
        const findProject = async () => (await ai()).workspace.projects.find(p => p.name === label);
        const projectId = (await findProject()).id;
        const openSettings = async () => {
          await go('settings');
          await needs('Projects link', () => visible('a[href="#projects"]'));
          await page.click('a[href="#projects"]');
          const select = '[data-role="project-select"]';
          await needs('Project picker', () => visible(select));
          await page.evaluate(`(() => { const el=document.querySelector(${q(select)}); el.value=${q(projectId)}; el.dispatchEvent(new Event('change',{bubbles:true})); })()`);
          await needs('File picker enabled', () => visible('[data-role="project-file-pick"]:not(:disabled)'));
        };
        await openSettings();
        const source = path.join(outside, title);
        fs.writeFileSync(source, contents);
        const pick = async (expected = contents) => {
          const { root } = await page.send('DOM.getDocument');
          const { nodeId } = await page.send('DOM.querySelector', {nodeId: root.nodeId, selector: '[data-role="project-file-input"]'});
          await page.send('DOM.setFileInputFiles', {nodeId, files:[source]});
          await needs('Candidate text', () => page.evaluate(`document.querySelector('[data-role="project-file-preview-text"]')?.textContent.includes(${q(expected)}) && !document.querySelector('[data-role="project-file-preview"]').hidden`));
        };
        const files = async () => (await findProject()).files || [];
        await pick();
        check((await files()).length === 0, 'Selecting a file saved it');
        await page.click('[data-role="project-file-cancel"]');
        await needs('Preview cancelled', async () => !(await visible('[data-role="project-file-preview"]')));
        await pick();
        await page.click('[data-role="project-file-confirm"]');
        await needs('File linked', async () => (await files()).some(f => f.name === title));
        check(!JSON.stringify(await files()).includes(contents), 'The project list exposes the whole file');
        await go('conversation');
        const ask = async (id, prompt, expected) => {
          check((await command({type:'ai_new_conversation',project_id:id})).ok, 'Could not create conversation');
          const chat = (await ai()).workspace.active_id;
          await say(prompt);
          await idle();
          const actual = lastAnswer(await rowsOf(command, chat));
          check([contents,replacement].every(value => actual.includes(value) === (value === expected)) && actual.includes(rules) === !!id, 'File or project instructions have the wrong scope');
        };
        await ask(projectId, '프로젝트에 질문', contents);
        await ask(null, '일반 질문', null);
        await openSettings();
        const oldId = (await files())[0].id;
        fs.writeFileSync(source, replacement);
        await page.click('[data-role="project-file-view-open"]');
        await needs('Stored original still visible', () => page.evaluate(`document.querySelector('[data-role="project-file-view-text"]').innerText === ${q(contents)}`));
        check(!(await ai()).project_file, 'Reading a stored copy published its body in shared AI state');
        await page.click('[data-role="project-file-view-close"]');
        const replace = async () => {
          await page.send('Page.setInterceptFileChooserDialog', {enabled:true});
          try { await page.click('[data-role="project-file-replace"]'); await pick(replacement); }
          finally { await page.send('Page.setInterceptFileChooserDialog', {enabled:false}); }
        };
        await replace();
        await page.click('[data-role="project-file-cancel"]');
        check((await files())[0].id === oldId, 'Cancelling replacement changed the stored reference');
        await replace();
        await page.click('[data-role="project-file-confirm"]');
        await needs('Stored replacement', async () => { const refs = await files(); return refs.length === 1 && refs[0].id !== oldId; });
        check(!(await command({type:'ai_project_file_remove', project_id:projectId, file_id:oldId})).ok, 'Stale unlink removed the replacement');
        await go('conversation');
        await ask(projectId, '교체 후 질문', replacement);
        await openSettings();
        await page.click('[data-role="project-file-remove"]');
        await needs('File unlinked', async () => (await files()).length === 0);
        await go('conversation');
        await ask(projectId, '해제 후 질문', null);
        check(fs.readFileSync(source,'utf8') === replacement, 'Unlinking changed the source file');
        report.checks.projectFiles = { previewBeforeLink:true, cancel:true, onlyMetadataInList:true, scopedContext:true, storedCopyReview:true, cancelledReplacementPreserved:true, swappedOnNextQuestion:true, staleUnlinkRefused:true, originalPreserved:true, removedFromFutureTurns:true };
      });
    }
    if (has('rememberrow')) {
      stage = 'rememberrow';
      const stageProfile = fs.mkdtempSync(path.join(outside, 'rememberrow-profile-'));
      await withApp(project, stageProfile, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({ page, port, ai, command, visible, say, idle, go }) => {
        const wait = (name, fn) => until(name, fn, 10_000, 150);
        const items = async () => (await ai()).memory.items;
        await say('기억 행 시험 질문');
        await idle();
        const id = (await ai()).workspace.active_id;
        const before = await rowsOf(command, id);
        const userRow = before.find(r => r.role === 'user');
        const answerRow = before.filter(r => r.role === 'assistant').pop();
        check(userRow && answerRow, 'No user and assistant row to remember');
        check((await items()).length === 0, 'Fresh profile already has memory');
        const NOTE = { user: '사용자 행에서 기억한 시험 문구', assistant: '🌙'.repeat(499) + '끝' };
        const sel = (kind, row, role) => '[data-role="' + role + '"]' + (role === 'session-remember' ? '[data-kind="' + kind + '"][data-row="' + row.id + '"]' : '');
        const button = (kind, row) => sel(kind, row, 'session-remember');
        const row = kind => kind === 'user' ? userRow : answerRow;
        // Cancel: the editor opens with the row text, a changed draft is thrown away, nothing is saved.
        for (const kind of ['user', 'assistant']) {
          await wait('Remember button ' + kind, async () => await visible(button(kind, row(kind))) === 1);
          await page.click(button(kind, row(kind)));
          await wait('Editor open ' + kind, async () => await visible('[data-role="remember-text"]') === 1);
          await page.typeInto('[data-role="remember-text"]', '저장하지 않을 문구');
          await page.click('[data-role="remember-cancel"]');
          await wait('Editor closed ' + kind, async () => await visible('[data-role="remember-text"]') === 0);
          check((await items()).length === 0, 'Cancel saved a memory (' + kind + ')');
        }
        // Save each row with its own text.
        for (const kind of ['user', 'assistant']) {
          await wait('Remember button ' + kind, async () => await visible(button(kind, row(kind))) === 1);
          await page.click(button(kind, row(kind)));
          await wait('Editor open ' + kind, async () => await visible('[data-role="remember-text"]') === 1);
          await page.typeInto('[data-role="remember-text"]', NOTE[kind]);
          await wait('Save enabled ' + kind, async () => await visible('[data-role="remember-save"]:not([disabled])') === 1);
          await page.click('[data-role="remember-save"]');
          await wait('Saved ' + kind, async () => (await items()).some(i => i.text === NOTE[kind]));
        }
        const rememberedRows = await rowsOf(command, id);
        check(JSON.stringify(rememberedRows) === JSON.stringify(before), 'Remembering changed the transcript');
        const expectedId = kind => 'v1:' + row(kind).id + ':' + row(kind).timestamp;
        const saved = async kind => (await items()).find(i => i.text === NOTE[kind]);
        for (const kind of ['user', 'assistant']) {
          const item = await saved(kind);
          check(item && item.source.kind === 'message' && item.source.conversation_id === id, 'Source of ' + kind + ' memory: ' + JSON.stringify(item));
          check(/^v1:\d+:\d+$/.test(item.source.message_id) && item.source.message_id === expectedId(kind), 'message_id of ' + kind + ': ' + item.source.message_id + ' != ' + expectedId(kind));
        }
        check((await items()).length === 2, 'Expected exactly two memory items');
        check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'Could not switch away from the source');
        await go('settings');
        await wait('Memory settings link', () => visible('a[href="#memory"]'));
        await page.click('a[href="#memory"]');
        const rowSel = item => '[data-role="memory-list"] li[data-id=' + q(item.id) + ']';
        const target = await saved('user');
        await wait('Source link', async () => await visible(rowSel(target) + ' [data-role="memory-source-link"]') === 1);
        await page.click(rowSel(target) + ' [data-role="memory-source-link"]');
        await wait('Conversation page again', () => page.evaluate('location.href.startsWith(' + q(PAGE('conversation')) + ') && !!document.querySelector("[data-role=\\"session-view\\"]")'));
        await wait('Original chat active', async () => (await ai()).workspace.active_id === id);
        await wait('Stored source question focused', () => page.evaluate('document.activeElement?.matches(\'[data-role="session-user"][data-memory-source="true"]\') && document.activeElement.innerText.includes("기억 행 시험 질문")'));
        check(JSON.stringify(await rowsOf(command, id)) === JSON.stringify(before), 'Reopening the chat or editing memory changed the transcript');
        const draft = '작성 중인 초안';
        await page.typeInto('[data-role="prompt"]', draft);
        const answerMemory = await saved('assistant');
        const tab = await H.openTab(port, PAGE('settings') + '#memory');
        const settings = (await H.attach(port, item => item.id === tab.id, 'Memory settings')).cdp;
        try {
          const link = rowSel(answerMemory) + ' [data-role="memory-source-link"]';
          await wait('Source link in separate settings tab', () => settings.evaluate(`!!document.querySelector(${q(link)})?.getClientRects().length`));
          await settings.click(link);
          await wait('Answer focused in existing conversation', () => page.evaluate(`document.activeElement?.matches('[data-role="session-answer"][data-memory-source="true"]')`));
          check(await page.evaluate(`document.querySelector('[data-role="prompt"]').value`) === draft, 'Opening the source lost the draft');
        } finally { settings.close(); }
        report.checks.rememberRow = { cancelNoSave: true, userAndAssistantSaved: true, messageIdV1: true, reopenedUnchanged: true, existingTabKeptDraft: true };
      });
    }
    if (has('chatmemory')) {
      stage = 'chatmemory';
      const stageProfile = fs.mkdtempSync(path.join(outside, 'chatmemory-profile-'));
      await withApp(project, stageProfile, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({ page, ai, command, visible, say, idle, session }) => {
        const projectText = '프로젝트 지침 시험 문구';
        check((await command({ type: 'ai_memory_add', text: MEMORY })).ok, 'Could not add fixture memory');
        check((await command({ type: 'ai_create_project', name: '기억 범위', instructions: projectText })).ok, 'Could not create fixture project');
        const projectId = (await ai()).workspace.projects.find(p => p.name === '기억 범위').id;
        const startChat = async () => {
          check((await command({ type: 'ai_new_conversation', project_id: projectId })).ok, 'Could not create fixture conversation');
          return (await ai()).workspace.active_id;
        };
        const answer = async (id, prompt, enabled) => {
          const before = await session();
          await say(prompt);
          await idle(before && before.last_row_id);
          const rows = await rowsOf(command, id);
          const actual = lastAnswer(rows);
          check(actual.includes('\n- message: ' + prompt + '\n') && actual.includes('\n  > ' + projectText + '\n'), 'Echo did not receive this prompt and its project instructions');
          check(actual.includes('\n- context: naru://memory/items |') === enabled && actual.includes('\n  > - ' + MEMORY + '\n') === enabled, 'Incorrect automatic memory context');
          return actual;
        };
        const first = await startChat();
        const original = await answer(first, '첫 번째 질문', true);
        const toggle = async off => {
          await page.click('[data-role="conversation-menu-button"]');
          await until('Memory choice visible', () => visible('[data-role="conversation-memory-toggle"]'), 5000, 100);
          await page.click('[data-role="conversation-memory-toggle"]');
          await until('Memory choice reflected', async () => (await visible('[data-role="memory-off-badge"]') > 0) === off, 5000, 100);
        };
        await toggle(true);
        await answer(first, '두 번째 질문', false);
        const other = await startChat();
        check(first !== other, 'New conversation did not open');
        await answer(other, '옆 대화 질문', true);
        check((await command({type: 'ai_select_conversation', id: first})).ok, 'Could not switch back');
        await until('Disabled chat restored', () => visible('[data-role="memory-off-badge"]'), 5000, 100);
        check((await rowsOf(command, first)).some(row => row.role === 'assistant' && textOf(row) === original), 'Earlier answer changed');
        await toggle(false);
        await answer(first, '다시 켠 뒤 질문', true);
        report.checks.chatMemory = { independentChats: true, projectInstructionsRetained: true, earlierAnswerPreserved: true, reenabled: true };
      });
    }
    if (has('bridges')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'echo' }, async ({ page, ai, command, session, text, texts, visible, shot, go, enter, say, idle }) => {
      // ---- memory, then a message that begins with "/" in a conversation that does not exist yet:
      // no skill menu opens in the new runtime and the text is a message like any other
      let reply = await command({ type: 'ai_memory_add', text: MEMORY });
      check(reply.ok, 'ai_memory_add: ' + JSON.stringify(reply));
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.click('[data-role="prompt"]');
      await page.send('Input.insertText', { text: '/요' });
      await delay(500);
      check(await visible('[data-role="skill-menu"]') === 0, 'The "/" menu opened in the new runtime');
      await page.send('Input.insertText', { text: SKILL_MESSAGE.slice('/요'.length) });
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
      await idle();
      const state = await ai();
      const first = state.workspace.active_id;
      const summary = state.workspace.conversations.find(c => c.id === first);
      check(summary && summary.runtime === 'v1' && summary.title === SKILL_MESSAGE, 'Conversation: ' + JSON.stringify(summary));
      report.checks.slashIsText = true;

      // The user row is what was typed, and no note row follows it.
      const rows = await rowsOf(command, first);
      const at = rows.findIndex(r => r.role === 'user');
      check(at >= 0 && textOf(rows[at]) === SKILL_MESSAGE, 'User row: ' + JSON.stringify(rows[at]));
      check(rows.filter(r => r.role === 'system-message').length === 0, 'A note row for a message that begins with "/"');
      // The model was given the message as it was typed, and the memory as a text of <contexts>.
      const answer = lastAnswer(rows);
      check(answer.startsWith(ECHO_ANSWER), 'Answer: ' + answer.slice(0, 200));
      check(answer.includes('\n- message: ' + SKILL_MESSAGE + '\n') && !answer.includes('\n- note:'), 'The model did not get the plain message: ' + answer.slice(0, 400));
      check(answer.includes('\n- context: naru://memory/items | what the user asked Naru to remember\n') && answer.includes('\n  > - ' + MEMORY + '\n'),
        'The memory is not in <contexts> of the prompt: ' + answer.slice(-500));
      const stored = storedSession(profile, first);
      check(stored.system_prompt.includes('<contexts>\n<prompt path="naru://memory/items" description="what the user asked Naru to remember">')
        && stored.system_prompt.indexOf('<contexts>') < stored.system_prompt.indexOf('# Working directory'), 'session.json prompt has no memory in <contexts>');
      report.checks.memoryContext = true;

      // The screen: one bubble with what was typed and the answer.
      await until('Answer on the page', async () => (await text('[data-role="session-answer-text"]') || '').includes(ECHO_ANSWER), 15_000, 200);
      check(JSON.stringify(await texts('[data-role="session-user-text"]')) === JSON.stringify([SKILL_MESSAGE]), 'User bubbles: ' + JSON.stringify(await texts('[data-role="session-user-text"]')));
      check(await visible('[data-role="session-turn"]') === 1, 'Turns on the page: ' + await visible('[data-role="session-turn"]'));
      await shot('02-slash-text-memory-context');

      // ---- the settings sections work beside conversations of the new runtime
      await go('settings');
      // One section shows at a time: the address fragment chooses it.
      const section = async id => { await page.evaluate('location.hash = ' + q('#' + id) + '; null'); await delay(300); };
      await section('memory');
      await until('Memory section', async () => (await texts('#memory [data-role="memory-item-text"]')).includes(MEMORY), 15_000, 200);
      await section('skills');
      // The skills of the new runtime: the list of the folders, with the skill the bundle brings.
      await until('Skills section', async () => (await texts('#skills [data-role="skills-name"]')).some(name => name.includes('skill-creator')), 20_000, 300);
      check(await visible('#skills [data-role="skill-name"]') === 0, 'The old skill list is shown in the new runtime');
      await shot('03-settings-memory-and-skills');
      report.checks.settingsSections = true;

      // ---- a routine that "continues" the conversation, with the tools switched off
      reply = await command({ type: 'ai_routine_create', name: ROUTINE, prompt: ROUTINE_PROMPT,
        schedule: { kind: 'daily', time: laterToday(6), weekdays: null }, conversation: { conversation_id: first }, tool_mode: 'off' });
      check(reply.ok, 'ai_routine_create: ' + JSON.stringify(reply));
      await go('routines');
      await until('Routine row', async () => await visible('[data-role="routine-run"]') === 1, 15_000, 200);
      check((await text('[data-role="routine-new-conversation-note"]')) === '지금은 실행할 때마다 새 대화를 만듭니다. 고른 대화에는 이어 쓰지 않습니다.',
        'The line about new conversations: ' + await text('[data-role="routine-new-conversation-note"]'));
      await shot('04-routine-continue-note');
      const before = (await ai()).tasks.last_finished;
      check(before && before.conversation_id === first && before.status === 'completed' && typeof before.run_id === 'string' && before.run_id,
        'tasks.last_finished after the run of the user: ' + JSON.stringify(before));
      await page.click('[data-role="routine-run"]');
      const ran = await until('Routine ran', async () => {
        const s = await ai();
        const item = s.routines.items.find(r => r.name === ROUTINE);
        return item && item.history.length === 1 && !s.routines.running ? s : null;
      }, 60_000, STATE_MS);
      const item = ran.routines.items.find(r => r.name === ROUTINE);
      const entry = item.history[0];
      check(entry.status === 'completed' && entry.reason === '' && typeof entry.conversation_id === 'string', 'History entry: ' + JSON.stringify(entry));
      const made = entry.conversation_id;
      const madeSummary = ran.workspace.conversations.find(c => c.id === made);
      check(made !== first && madeSummary && madeSummary.title === ROUTINE && madeSummary.runtime === 'v1', 'The conversation of the run: ' + JSON.stringify(madeSummary));
      check(ran.workspace.active_id === first, 'The run of the routine changed the conversation shown');
      check(ran.routines.last_finished && ran.routines.last_finished.routine_id === item.id && ran.routines.last_finished.conversation_id === made,
        'routines.last_finished: ' + JSON.stringify(ran.routines.last_finished));
      // The run itself never ends as a task of the user. Its result goes to the home conversation of the routine,
      // and the turn there may have ended by now: that one is a task (docs/CEF_R10_ROUTINES.md 6.2).
      const home = item.home_conversation_id;
      check(typeof home === 'string' && home && home !== first && home !== made, 'The home conversation of the routine: ' + JSON.stringify(home));
      check(JSON.stringify(ran.tasks.last_finished) === JSON.stringify(before) || (ran.tasks.last_finished && ran.tasks.last_finished.conversation_id === home),
        'The run of a routine became tasks.last_finished: ' + JSON.stringify(ran.tasks.last_finished));
      // The home takes the result in a turn of its own before the lists below are looked at.
      await until('The home answered', async () => {
        const s = await ai();
        const task = s.tasks.items.find(i => i.conversation_id === home);
        return task && task.status === 'idle' && (await rowsOf(command, home)).some(r => r.role === 'assistant') ? s : null;
      }, 40_000, STATE_MS);
      const routineSession = storedSession(profile, made);
      check(routineSession.routine_id === item.id && routineSession.permission_mode === 'read-only' && routineSession.status === 'idle',
        'session.json of the run: ' + JSON.stringify({ routine_id: routineSession.routine_id, mode: routineSession.permission_mode, status: routineSession.status }));
      const deny = JSON.stringify(routineSession.permission.rules.deny);
      check(deny === JSON.stringify([{ type: 'browser', action: 'modify' }, { type: 'browser', action: 'download' }, { type: 'tool', name: 'repl' }, { type: 'tool', name: 'read_file' }]),
        'Rules of "tools off": ' + deny);
      const routineRows = await rowsOf(command, made);
      check(textOf(routineRows.find(r => r.role === 'user')) === ROUTINE_PROMPT, 'First message of the run: ' + JSON.stringify(routineRows.find(r => r.role === 'user')));
      const routineAnswer = lastAnswer(routineRows);
      const tools = (routineAnswer.split('\n- tools: ')[1] || '').split(', ');
      // Nobody can be asked. The tools that write are there for one folder, the memory of the routine
      // (docs/CEF_R10_ROUTINES.md 2); what the run may write is that folder alone.
      check(tools.length > 0 && !tools.includes('ask_user_question') && !tools.includes('request_action_confirmation') && tools.includes('write_file'),
        'Tools of a routine session: ' + tools.join(', '));
      check(routineAnswer.includes('  > - ' + MEMORY), 'The run of the routine did not get the memory');
      check((await rowsOf(command, first)).length === rows.length, 'The run of the routine wrote to the conversation it "continues"');
      // The history on the page.
      await page.click('[data-role="routine-history-toggle"]');
      await until('History on the page', async () => (await texts('[data-role="routine-history-status"]')).join('|') === '완료', 10_000, 200);
      await shot('05-routine-ran-history');
      report.checks.routineRun = true;

      // ---- the search finds a conversation by a word only its answers have
      await go('conversation');
      // The search field of the sidebar is folded away until its button is pressed.
      await until('Conversation list', async () => await visible('[data-role="search-toggle"]:not([disabled])') === 1, 15_000, 200);
      check(await visible('[data-role="search"]') === 0, 'The search field shows before its button is pressed');
      await page.click('[data-role="search-toggle"]');
      await until('Search field', async () => await visible('[data-role="search"]') === 1, 5_000, 200);
      check(!SKILL_MESSAGE.includes(MEMORY_WORD) && !ROUTINE.includes(MEMORY_WORD) && !ROUTINE_PROMPT.includes(MEMORY_WORD), 'The search word is in a title or a question');
      await page.typeInto('[data-role="search"]', MEMORY_WORD);
      const found = await until('Search by an answer', async () => { const s = await ai(); return s.workspace.query === MEMORY_WORD ? s : null; }, 15_000, STATE_MS);
      const foundIds = found.workspace.conversations.map(c => c.id).sort();
      // The conversation of the user, the run of the routine, and the home the result went to.
      check(JSON.stringify(foundIds) === JSON.stringify([first, made, home].sort()), 'Found by "' + MEMORY_WORD + '": ' + JSON.stringify(found.workspace.conversations.map(c => c.title)));
      await until('Found rows on the page', async () => (await page.evaluate('document.querySelectorAll(\'[data-role="conversation-list"] > li\').length')) === 3, 10_000, 200);
      await shot('06-search-by-answer-word');
      await page.typeInto('[data-role="search"]', '아무도하지않은말');
      const none = await until('Search without a match', async () => { const s = await ai(); return s.workspace.query === '아무도하지않은말' ? s : null; }, 15_000, STATE_MS);
      check(none.workspace.conversations.length === 0, 'Found for a word nobody said: ' + JSON.stringify(none.workspace.conversations));
      await until('No rows on the page', async () => (await page.evaluate('document.querySelectorAll(\'[data-role="conversation-list"] > li\').length')) === 0, 10_000, 200);
      await shot('06b-search-without-a-match');
      // Folding the field away with its button ends the search.
      await page.click('[data-role="search-toggle"]');
      const all = await until('Search ended', async () => { const s = await ai(); return s.workspace.query === '' && await visible('[data-role="search"]') === 0 ? s : null; }, 10_000, STATE_MS);
      // The list is the conversations without the runs of routines (docs/CEF_R10_ROUTINES.md 6.1), except one that is shown.
      const rowsBack = all.workspace.conversations.filter(c => !c.archived && (!c.routine_run || c.id === all.workspace.active_id)).length;
      check(rowsBack >= 2, 'Conversations after the search: ' + JSON.stringify(all.workspace.conversations.map(c => c.title)));
      await until('All rows back', async () => (await page.evaluate('document.querySelectorAll(\'[data-role="conversation-list"] > li\').length')) === rowsBack, 10_000, 200);
      report.checks.bodySearch = true;

      // ---- the tasks page is the list of the sessions
      await go('tasks');
      // The conversation of the user and the home of the routine; the run of the routine is behind its switch
      // (docs/CEF_R11_TASKS.md 3).
      const rowCount = () => page.evaluate('document.querySelectorAll(\'[data-role="tasks-list"] > li\').length');
      await until('Task rows', async () => (await rowCount()) === 2, 15_000, 200);
      const listed = await ai();
      check(listed.tasks.items.length === 3 && listed.tasks.items.every(i => typeof i.conversation_id === 'string' && i.status === 'idle' && typeof i.updated_at_ms === 'number' && !('run_id' in i)),
        'tasks.items: ' + JSON.stringify(listed.tasks.items));
      check(listed.tasks.items.filter(i => i.routine === true).length === 1, 'One item is the run of the routine: ' + JSON.stringify(listed.tasks.items.map(i => [i.title, i.routine])));
      check(JSON.stringify((await texts('[data-role="task-open"]')).sort()) === JSON.stringify([SKILL_MESSAGE, ROUTINE].sort()), 'Task titles: ' + JSON.stringify(await texts('[data-role="task-open"]')));
      check((await texts('[data-role="task-status"]')).join('|') === '완료|완료', 'Task statuses: ' + JSON.stringify(await texts('[data-role="task-status"]')));
      await page.click('[data-role="tasks-routines"]');
      await until('The run of the routine', async () => (await texts('[data-role="task-open"]')).join('|') === ROUTINE, 10_000, 200);
      check((await texts('[data-role="task-routine"]')).join('|') === '루틴' && (await texts('[data-role="task-status"]')).join('|') === '완료', 'The row of the run: ' + JSON.stringify(await texts('[data-role="task-status"]')));
      check(await visible('[data-role="task-retry"]') === 0 && await visible('[data-role="task-counts"]') === 0 && await visible('[data-role="tasks-refresh"]') === 0,
        'The tasks page still offers what belongs to the old structure');
      await shot('07-tasks-are-sessions');
      report.checks.tasksPage = true;
      report.first = first;
    });

    stage = 'attention';
    if (has('attention')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-write', NARU_TEST_RT_FIXTURE_DIR: outside }, async ({ page, ai, command, text, texts, visible, shot, go, say }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      const badge = () => page.evaluate('chrome.action.getBadgeText({})');
      check(await badge() === '', 'The badge is on before anything waits: ' + await badge());
      await say('밖에 있는 폴더에 파일을 써 주세요');
      const waits = await until('Session waits', async () => {
        const s = await ai();
        return s.session && s.session.status === 'suspended' && s.session.suspension && s.tasks.attention.approval === true ? s : null;
      }, 30_000, STATE_MS);
      const id = waits.workspace.active_id;
      const expected = path.join(outside, 'r4-' + id.slice(0, 8) + '-1-a.txt');
      const attention = waits.tasks.attention;
      check(attention.conversation_id === id && attention.kind === 'approval' && attention.text === '쓰기 ' + expected
        && attention.session && attention.session.suspension_id === waits.session.suspension.id && attention.session.kind === 'approval',
      'tasks.attention: ' + JSON.stringify(attention));
      await until('Badge', async () => await badge() === '1', 15_000, 300);
      await until('Approval card and the mark of the tasks link', async () => await visible('[data-role="approval-card"]') === 1 && await visible('[data-role="tasks-attention"]') === 1, 10_000, 200);
      // The card shows a long path shortened in the middle; the whole of it is the tooltip of the target.
      const cardLine = await page.evaluate('(() => { const line = document.querySelector(\'[data-role="approval-request"]\'); const action = line.querySelector(\'[data-role="approval-request-action"]\'), target = line.querySelector(\'[data-role="approval-request-target"]\'); return (action ? action.innerText : "") + (target ? " " + target.getAttribute("title") : ""); })()');
      check(cardLine === attention.text, 'The line of the card and of the signal differ: ' + cardLine);
      await shot('08-approval-waits-badge-on');
      report.checks.attentionSignal = true;
      report.checks.badge = true;

      // The tasks page shows the session as one that waits.
      await go('tasks');
      await until('Waiting task row', async () => (await texts('[data-role="task-status"]')).includes('확인 필요'), 15_000, 200);
      const row = await page.evaluate('(() => { const li = document.querySelector(\'[data-role="tasks-list"] > li[data-conversation-id="' + id + '"]\'); return li ? li.querySelector(\'[data-role="task-status"]\').innerText : null; })()');
      check(row === '확인 필요', 'Status of the waiting conversation: ' + row);
      await shot('09-tasks-session-waits');

      // Answered for good: the second write is not asked about, the run ends, the badge goes.
      reply = await command({ type: 'ai_session_resolve', conversation_id: id, suspension_id: waits.session.suspension.id, response: { verdict: 'allow', always: true } });
      check(reply.ok, 'ai_session_resolve: ' + JSON.stringify(reply));
      const ended = await until('Run ended', async () => {
        const s = await ai();
        return s.tasks.last_finished && s.tasks.last_finished.conversation_id === id ? s : null;
      }, 60_000, STATE_MS);
      check(ended.tasks.attention.approval === false && !('kind' in ended.tasks.attention) && !('session' in ended.tasks.attention), 'tasks.attention after the answer: ' + JSON.stringify(ended.tasks.attention));
      check(ended.tasks.last_finished.status === 'completed' && typeof ended.tasks.last_finished.run_id === 'string' && ended.tasks.last_finished.title === '밖에 있는 폴더에 파일을 써 주세요',
        'tasks.last_finished: ' + JSON.stringify(ended.tasks.last_finished));
      check(fs.existsSync(expected), 'The approved file is not there');
      await until('Badge gone', async () => await badge() === '', 15_000, 300);
      await until('Finished task row', async () => (await page.evaluate('(() => { const li = document.querySelector(\'[data-role="tasks-list"] > li[data-conversation-id="' + id + '"]\'); return li ? li.querySelector(\'[data-role="task-status"]\').innerText : null; })()')) === '완료', 15_000, 200);
      report.checks.lastFinished = true;
    });

    stage = 'queue';
    if (has('queue')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'slow' }, async ({ page, ai, command, session, texts, visible, shot, key, enter, say }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      await say('천천히 길게 답해 주세요');
      const running = await until('Run going on', async () => { const s = await ai(); return s.session && s.session.status === 'running' && s.session.live ? s : null; }, 30_000, STATE_MS);
      const id = running.workspace.active_id;
      const queued = async () => (await session()).queued;
      for (const [index, message] of ['첫째 대기 메시지', '둘째 대기 메시지', '셋째 대기 메시지'].entries()) {
        await say(message);
        await until('Queued ' + (index + 1), async () => (await queued()).length === index + 1, 15_000, STATE_MS);
      }
      const waitingNow = await queued();
      await until('Queued list on the page', async () => (await texts('[data-role="queued-text"]')).join('|') === '첫째 대기 메시지|둘째 대기 메시지|셋째 대기 메시지', 10_000, 200);
      check((await texts('[data-role="queued-number"]')).join('') === '1.2.3.', 'Numbers of the list: ' + JSON.stringify(await texts('[data-role="queued-number"]')));
      // Every item has its "고치기" and "빼기" buttons, in the order of the list, and each takes the keyboard focus
      // (the handle and "지금 보내기" of R9-3 stand beside them: tests/cef-queue-live.cjs).
      const buttons = await page.evaluate('[...document.querySelectorAll(\'[data-role="queued-list"] button\')].filter(b => b.getClientRects().length > 0 && ["queued-edit", "queued-remove"].includes(b.getAttribute("data-role"))).map(b => [b.getAttribute("data-role"), b.getAttribute("aria-label"), b.tabIndex, b.disabled, b.type])');
      check(buttons.length === 6 && buttons.every(([role, label, tabIndex, disabled, type], index) => role === (index % 2 === 0 ? 'queued-edit' : 'queued-remove')
        && typeof label === 'string' && label.includes('대기 메시지') && tabIndex === 0 && disabled === false && type === 'button'), 'Buttons of the queued list: ' + JSON.stringify(buttons));
      await shot('10-queued-list-with-buttons');
      report.checks.queuedButtons = true;

      // "빼기" of the second one.
      await page.click('[data-role="queued-item"][data-timestamp="' + waitingNow[1].timestamp + '"] [data-role="queued-remove"]');
      await until('Second one taken out', async () => (await queued()).map(i => i.text).join('|') === '첫째 대기 메시지|셋째 대기 메시지', 15_000, STATE_MS);
      await until('List after the removal', async () => (await texts('[data-role="queued-text"]')).join('|') === '첫째 대기 메시지|셋째 대기 메시지', 10_000, 200);
      report.checks.queuedRemove = true;

      // Another text for the first one, with the keyboard alone: focus on "고치기", Enter, type, Enter.
      const firstItem = '[data-role="queued-item"][data-timestamp="' + waitingNow[0].timestamp + '"]';
      await page.evaluate('document.querySelector(' + q(firstItem + ' [data-role="queued-edit"]') + ').focus(); null');
      await enter();
      await until('Editor open with the focus', () => page.evaluate('(() => { const a = document.activeElement; return !!a && a.getAttribute("data-role") === "queued-edit-text" && a.value === "첫째 대기 메시지"; })()'), 10_000, 200);
      check(await visible(firstItem + ' [data-role="queued-view"]') === 0, 'The line still shows beside its editor');
      await page.evaluate('document.activeElement.select(); null');
      await page.send('Input.insertText', { text: '고친 첫째 메시지' });
      await shot('11-queued-item-editing');
      await enter();
      await until('Text changed', async () => (await queued()).map(i => i.text).join('|') === '고친 첫째 메시지|셋째 대기 메시지', 15_000, STATE_MS);
      await until('Editor closed, focus back on the button', () => page.evaluate('(() => { const a = document.activeElement; return !!a && a.getAttribute("data-role") === "queued-edit" && !!a.closest(' + q(firstItem) + '); })()'), 10_000, 200);
      check((await texts('[data-role="queued-text"]')).join('|') === '고친 첫째 메시지|셋째 대기 메시지', 'List after the change: ' + JSON.stringify(await texts('[data-role="queued-text"]')));
      check((await queued())[0].timestamp === waitingNow[0].timestamp, 'The changed message lost its place');
      report.checks.queuedEditByKeyboard = true;

      // Escape closes an editor without a change.
      const lastItem = '[data-role="queued-item"][data-timestamp="' + waitingNow[2].timestamp + '"]';
      await page.click(lastItem + ' [data-role="queued-edit"]');
      await until('Second editor', () => page.evaluate('document.activeElement && document.activeElement.getAttribute("data-role") === "queued-edit-text"'), 10_000, 200);
      await page.send('Input.insertText', { text: ' 버릴 글' });
      await key('Escape', 'Escape', 27);
      await until('Editor closed by Escape', async () => await visible(lastItem + ' [data-role="queued-editor"]') === 0, 10_000, 200);
      check((await queued())[1].text === '셋째 대기 메시지', 'Escape changed the message');

      // A text that begins with "/" is a text like any other; a message that is gone is a conflict.
      reply = await command({ type: 'ai_session_queue_update', conversation_id: id, timestamp: waitingNow[2].timestamp, text: '/요약 셋째' });
      check(reply.ok, 'ai_session_queue_update: ' + JSON.stringify(reply));
      const record = storedSession(profile, id);
      check(record.queued_messages.length === 2 && !record.queued_messages[1].notes && !record.queued_messages[0].notes,
        'session.json queue: ' + JSON.stringify(record.queued_messages).slice(0, 400));
      reply = await command({ type: 'ai_session_queue_update', conversation_id: id, timestamp: waitingNow[1].timestamp, text: '이미 뺀 것' });
      check(reply.ok === false && reply.error === QUEUE_CONFLICT, 'A message that is gone: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_session_queue_remove', conversation_id: id, timestamp: waitingNow[1].timestamp });
      check(reply.ok === false && reply.error === QUEUE_CONFLICT, 'Removing a message that is gone: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_session_queue_update', conversation_id: id, timestamp: waitingNow[0].timestamp, text: '   ' });
      check(reply.ok === false && reply.error === '메시지를 입력하세요.', 'An empty text: ' + JSON.stringify(reply));
      report.checks.queueConflict = true;

      // The run is stopped: what waits stays, and can still be taken out with the keyboard.
      reply = await command({ type: 'ai_cancel' });
      check(reply.ok, 'ai_cancel: ' + JSON.stringify(reply));
      await until('Run stopped', async () => { const s = await session(); return s && s.status === 'interrupted' ? s : null; }, 30_000, STATE_MS);
      check((await queued()).length === 2, 'The waiting messages went with the stop');
      await page.evaluate('document.querySelector(' + q(lastItem + ' [data-role="queued-remove"]') + ').focus(); null');
      await enter();
      await until('Taken out with the keyboard', async () => (await queued()).map(i => i.text).join('|') === '고친 첫째 메시지', 15_000, STATE_MS);
      await shot('12-queued-after-stop');
      const last = (await ai()).tasks.last_finished;
      check(last && last.conversation_id === id && last.status === 'cancelled', 'tasks.last_finished after a stop: ' + JSON.stringify(last));
    });

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    const log = path.join(profile, 'naru-host.log');
    if (fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-15);
  } finally {
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^t3-live-[A-Za-z0-9]+$/) && removeOwn(root, outside, /^t3-out-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('A test folder could not be removed: ' + profile + ' / ' + outside);
    }
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 't3-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const at = process.argv.indexOf('--only');
  const only = at >= 0 ? (process.argv[at + 1] || '').split(',').filter(Boolean) : STAGES;
  for (const name of only) check(STAGES.includes(name), 'Unknown stage: ' + name);
  const report = await run(project, process.argv.includes('--keep'), only);
  report.stages = only;
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' cutover bridges' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
