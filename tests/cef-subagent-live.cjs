'use strict';

// Account-free check, in the real application, of the subagents of a conversation (docs/CEF_R13_SUBAGENTS.md 2,
// R13-1 through R13-3): the debug bundle on a throw-away profile, fixture provider `subagent` (a prompt starting with `spawn`
// makes the agent start two subagents in one message, the second one read-only; `resume` sends a follow-up to the
// first; `models` asks for the model list; a subagent calls `get_time` and answers `하위 결과: <its prompt>`).
//   1. two subagents run side by side: the block of the turn has a line for each, the parent answers with both
//      results, and each has a conversation and a session of its own with the mark of its parent;
//   2. the conversations of the subagents are in no list (sidebar, tasks); a press on a line shows one: the band,
//      no composer, the read-only mode of the second profile; nothing can be sent to it; "상위 대화로" goes back;
//   3. `resume` sends the first subagent a follow-up and `list_models` lists the models;
//   4. stopping the parent stops the subagents that run;
//   5. deleting the parent deletes the conversations and the session folders of its subagents.
//   6. `approve` asks in the parent for a subagent's file write, then allowing once finishes both.
//   7. `background-wait` collects two children in the requested order without completion notices.
//   8. `background-notify` ends the parent's turn, then starts a new turn with the unclaimed result.
//   9. `fork-context` sees the conversation started by `fork-seed` and uses the parent's model and cache session.
//  10. `background-approval` wakes the idle parent to ask once before a background file write.
// Only DOM reads, clicks sent to the page and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r13-evidence/.
//
//   node tests/cef-subagent-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r13-evidence';
const REFUSED = '하위 에이전트의 대화는 상위 대화에서 다룹니다.';

const q = selector => JSON.stringify(selector);

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'subagent-live-'));
  const approvalDir = fs.mkdtempSync(path.join(root, 'subagent-approval-'));
  const expectedFile = path.join(approvalDir, 'subagent-note.txt');
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-subagent-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'subagent';
  env.NARU_TEST_RT_FIXTURE_DIR = approvalDir;
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(exe), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
  let stage = 'start';
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 40_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const collect = 'if (!window.__errors) { window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); }';
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: collect });
    await page.evaluate(collect + ' null');
    const ai = async () => (await A.stateOf(page)).ai;
    const command = message => A.commandOf(page, message);
    const visible = selector => '[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0)';
    const texts = selector => page.evaluate(visible(selector) + '.map(e => e.innerText.trim())');
    const count = selector => page.evaluate(visible(selector) + '.length');
    const press = (selector, index = 0) => page.evaluate('(() => { const found = ' + visible(selector) + '[' + index + ']; if (!found) return false; found.click(); return true; })()');
    const shot = name => H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, name), png));
    const rowsOf = async id => {
      const reply = await command({ type: 'ai_session_rows', conversation_id: id, after: null, limit: 500 });
      check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
      return reply.rows;
    };
    const textOf = row => (row && row.content || []).filter(part => part.type === 'text').map(part => part.text).join('\n');
    const lastAnswer = async id => textOf((await rowsOf(id)).filter(row => row.role === 'assistant').pop());
    const idle = id => until('Idle: ' + id.slice(0, 8), async () => { const item = (await ai()).tasks.items.find(found => found.conversation_id === id); return item && item.status === 'idle'; }, 60_000, 300);
    const childrenOf = (state, parent) => state.workspace.conversations.filter(item => item.subagent && item.subagent.parent_id === parent);
    const newConversation = async () => {
      const reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      return (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000, 200)).workspace.active_id;
    };
    const openFold = async () => {
      // The rows of a finished turn are behind its fold header when it has one.
      await page.evaluate('(() => { for (const head of ' + visible('[data-role="fold-toggle"]') + ') if (head.getAttribute("aria-expanded") === "false") head.click(); return null; })()');
    };

    stage = 'ready';
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const send = prompt => command({ type: 'ai_send', provider: state.provider, model: state.model, prompt });

    // ---- 1. two subagents side by side ----
    stage = 'spawn';
    const parent = await newConversation();
    let reply = await send('spawn 두 가지를 조사해 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    // While they run: the session of the parent lists both, and the page has a line for each.
    const going = await until('Two subagents in the state', async () => { const s = await ai(); return s.session && s.session.id === parent && Array.isArray(s.session.subagents) && s.session.subagents.length === 2 ? s.session.subagents : null; }, 30_000, 100);
    report.going = going.map(item => [item.description, item.profile, item.status, item.activity]);
    await until('Two lines on the page', async () => await count('[data-role="agent-line"]') === 2, 20_000, 100);
    report.blockWhileRunning = (await texts('[data-role="agents-title"]')).join(' | ');
    await shot('subagent-running.png');
    await idle(parent);
    let now = await ai();
    const kids = childrenOf(now, parent);
    report.children = kids.map(item => ({ id: item.id, title: item.title, subagent: item.subagent, runtime: item.runtime }));
    check(kids.length === 2, 'Conversations of the subagents: ' + JSON.stringify(report.children));
    const first = kids.find(item => item.subagent.description === '첫째 조사');
    const second = kids.find(item => item.subagent.description === '둘째 조사');
    check(first && second && first.subagent.profile === 'default' && first.subagent.read_only === false
      && second.subagent.profile === 'code_explorer' && second.subagent.read_only === true, 'Their marks: ' + JSON.stringify(report.children));
    check(first.title === '첫째 조사' && second.title === '둘째 조사' && first.runtime === 'v1', 'Their titles: ' + JSON.stringify(report.children));
    const listed = now.session.subagents;
    report.listed = listed;
    check(listed.length === 2 && listed.every(item => item.status === 'completed' && item.activity.startsWith('하위 결과') && item.tool_call_id && item.finished_at_ms >= item.started_at_ms)
      // (Two calls of one message are made side by side: which conversation is made first is not fixed.)
      && listed.map(item => item.task_id).sort().join() === [first.id, second.id].sort().join(), 'The list of the session: ' + JSON.stringify(listed));
    const summary = await lastAnswer(parent);
    report.summary = summary;
    check(summary.startsWith('부모 요약:') && summary.includes('하위 결과: 첫째 주제를 조사해 줘') && summary.includes('하위 결과: 둘째 주제를 조사해 줘')
      && summary.includes('task_id="' + first.id + '"') && summary.includes('status="completed"'), 'The answer of the parent: ' + JSON.stringify(summary));
    const results = (await rowsOf(parent)).filter(row => row.role === 'toolResult' && row.toolName === 'subagent');
    report.details = results.map(row => row.details);
    check(results.length === 2 && results.every(row => !row.isError && row.details && row.details.action === 'spawn' && row.details.status === 'completed'), 'The results: ' + JSON.stringify(report.details));
    // The page after the end.
    await openFold();
    await until('The block says it ran', async () => (await texts('[data-role="agents-title"]')).join('') === '하위 에이전트 2개 실행함', 20_000, 200);
    const names = await texts('[data-role="agent-name"]');
    const activities = await texts('[data-role="agent-activity"]');
    report.lines = { names, activities, meta: await texts('[data-role="agent-meta"]') };
    check(names.join('|') === '첫째 조사|둘째 조사' && activities.length === 2 && activities.every(text => text.startsWith('하위 결과')), 'The lines: ' + JSON.stringify(report.lines));
    await shot('subagent-done.png');
    report.checks.spawn = true;

    // ---- 2. in no list; shown by a press; read only ----
    stage = 'child';
    const sidebar = await texts('[data-role="conversation-list"] > li');
    report.sidebar = sidebar;
    check(sidebar.length === now.workspace.conversations.filter(item => !item.archived && !item.subagent && !item.routine_run).length
      && !sidebar.some(text => text.includes('첫째 조사') || text.includes('둘째 조사')), 'The sidebar lists a subagent: ' + JSON.stringify(sidebar));
    check(!now.tasks.items.some(item => item.conversation_id === first.id || item.conversation_id === second.id), 'The task list has a subagent: ' + JSON.stringify(now.tasks.items.map(item => item.conversation_id)));
    check(!now.tasks.last_finished || ![first.id, second.id].includes(now.tasks.last_finished.conversation_id), 'A subagent caused a finished notice: ' + JSON.stringify(now.tasks.last_finished));
    check(await press('[data-role="agent-open"]', 1), 'No line to press');
    now = await until('The subagent is shown', async () => { const s = await ai(); return s.workspace.active_id === second.id && s.session && s.session.id === second.id ? s : null; }, 15_000, 200);
    check(now.session.permission_mode === 'read-only', 'The mode of the read-only subagent: ' + now.session.permission_mode);
    await until('Band of the subagent', async () => (await texts('[data-role="subagent-text"]')).join('') === '하위 에이전트 · 둘째 조사 · 읽기 전용', 15_000, 200);
    check(await count('[data-role="composer"]') === 0, 'The conversation of a subagent has a composer');
    await until('Its answer', async () => (await texts('[data-role="session-answer-text"]')).some(text => text.includes('하위 결과: 둘째 주제를 조사해 줘')), 15_000, 200);
    check((await texts('[data-role="title"]')).join('') === '둘째 조사', 'The header: ' + JSON.stringify(await texts('[data-role="title"]')));
    await shot('subagent-child.png');
    const childRows = await rowsOf(second.id);
    report.childTools = childRows.filter(row => row.role === 'toolResult').map(row => row.toolName);
    check(childRows.some(row => row.role === 'user' && textOf(row) === '둘째 주제를 조사해 줘'), 'The prompt of the subagent is not its first message');
    // Nothing is written into it from the page.
    reply = await send('자식에게 직접 말하기');
    report.refusedSend = reply;
    check(!reply.ok && String(reply.error).includes(REFUSED), 'A message was sent to a subagent: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_delete_conversation', id: second.id });
    check(!reply.ok && String(reply.error).includes(REFUSED), 'A subagent was deleted from the page: ' + JSON.stringify(reply));
    reply = await command({ type: 'ai_session_set', conversation_id: second.id, permission_mode: 'full-access' });
    check(!reply.ok, 'The mode of a subagent was changed from the page: ' + JSON.stringify(reply));
    check(await press('[data-role="subagent-back"]'), 'No way back');
    await until('Back in the parent', async () => (await ai()).workspace.active_id === parent, 15_000, 200);
    await until('No band in the parent', async () => await count('[data-role="subagent-notice"]') === 0, 15_000, 200);
    report.checks.child = true;

    // ---- 3. resume and list_models ----
    stage = 'resume';
    reply = await send('resume 이어서 해 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    await until('The follow-up reached the subagent', async () => (await rowsOf(first.id)).filter(row => row.role === 'user').length === 2, 40_000, 300);
    await idle(parent);
    const resumed = await lastAnswer(parent);
    report.resumed = resumed;
    check(resumed.startsWith('부모 요약:') && resumed.includes('하위 결과: 한 줄만 더 알려 줘') && resumed.includes('task_id="' + first.id + '"'), 'The answer after resume: ' + JSON.stringify(resumed));
    check(childrenOf(await ai(), parent).length === 2, 'A resume made a new subagent');
    await openFold();
    await until('Line of the resume', async () => (await texts('[data-role="line-title"]')).includes('하위 에이전트 이어 감 · 첫째 조사'), 15_000, 200);
    reply = await send('models 무엇이 있나');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    await until('Answer with the models', async () => (await lastAnswer(parent)).includes(state.model), 40_000, 300);
    await idle(parent);
    report.models = await lastAnswer(parent);
    check(report.models.startsWith('부모 요약:') && report.models.includes('/' + state.model), 'The model list: ' + JSON.stringify(report.models));
    report.checks.resume = true;

    // ---- 4. stopping the parent stops its subagents ----
    stage = 'stop';
    const other = await newConversation();
    reply = await send('spawn 멈출 일');
    check(reply.ok, 'Send: ' + JSON.stringify(reply).slice(0, 300));
    await until('Both run', async () => { const s = await ai(); return s.session && s.session.id === other && Array.isArray(s.session.subagents) && s.session.subagents.length === 2 && s.session.subagents.every(item => item.status === 'running'); }, 30_000, 40);
    reply = await command({ type: 'ai_cancel' });
    check(reply.ok, 'Stop: ' + JSON.stringify(reply));
    now = await until('The parent stopped', async () => { const s = await ai(); return s.session && s.session.id === other && s.session.status === 'interrupted' && s.session.subagents.every(item => item.status !== 'running') ? s : null; }, 30_000, 200);
    report.stopped = now.session.subagents.map(item => [item.description, item.status, item.activity]);
    check(now.session.subagents.every(item => item.status === 'stopped' && item.activity === '중단됨'), 'The subagents after a stop: ' + JSON.stringify(report.stopped));
    await until('Stopped lines', async () => {
      await openFold();
      return (await texts('[data-role="agent-activity"]')).join('|') === '중단됨|중단됨';
    }, 15_000, 200);
    await shot('subagent-stopped.png');
    report.checks.stop = true;

    // ---- 5. deleting the parent deletes its subagents ----
    stage = 'delete';
    const sessions = path.join(profile, 'naru', 'ai', 'sessions');
    const foldersOf = ids => fs.readdirSync(sessions).filter(name => ids.some(id => name.endsWith(id)));
    check(foldersOf([first.id, second.id]).length === 2, 'The session folders of the subagents: ' + JSON.stringify(fs.readdirSync(sessions)));
    reply = await command({ type: 'ai_delete_conversation', id: parent });
    check(reply.ok, 'Delete: ' + JSON.stringify(reply));
    now = await until('The subagents are gone', async () => { const s = await ai(); return !s.workspace.conversations.some(item => item.id === parent) && childrenOf(s, parent).length === 0 ? s : null; }, 20_000, 200);
    check(!now.workspace.conversations.some(item => item.id === first.id || item.id === second.id), 'A subagent outlived its parent');
    await until('Their session folders are gone', () => foldersOf([parent, first.id, second.id]).length === 0, 20_000, 300);
    check(childrenOf(now, other).length === 2, 'The subagents of another conversation were deleted');
    report.checks.delete = true;

    // ---- 6. a subagent's request is answered in the parent ----
    stage = 'approval';
    const approvalParent = await newConversation();
    reply = await command({ type: 'ai_session_set', conversation_id: approvalParent, permission_mode: 'guard' });
    check(reply.ok, 'Guard mode: ' + JSON.stringify(reply));
    reply = await send('approve 메모를 남겨 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply));
    const asking = await until('Forwarded approval', async () => {
      const s = await ai();
      const session = s.session;
      return session && session.id === approvalParent && session.status === 'suspended'
        && session.suspension?.kind === 'approval' ? s : null;
    }, 30_000, 200);
    const [writer] = childrenOf(asking, approvalParent);
    const { suspension } = asking.session;
    const request = suspension.request;
    const attention = asking.tasks.attention;
    report.approval = { request, attention, child: asking.session.subagents };
    check(asking.session.permission_mode === 'guard' && suspension.can_remember === false
      && writer && request?.type === 'file' && request.op === 'write' && request.path === expectedFile
      && request.subagent?.task_id === writer.id && request.subagent.description === '파일 쓰기',
    'The forwarded request: ' + JSON.stringify(report.approval));
    check(asking.session.subagents.some(item => item.task_id === writer.id && item.status === 'waiting_approval'
      && item.activity === '승인 대기 중' && item.activity_tool == null), 'The subagent status: ' + JSON.stringify(report.approval.child));
    check(attention.approval === true && attention.session?.conversation_id === approvalParent
      && attention.session.kind === 'approval' && !asking.tasks.items.some(item => item.conversation_id === writer.id),
    'The approval attention: ' + JSON.stringify(attention));
    check(!fs.existsSync(expectedFile), 'The subagent wrote before approval');

    const waitingTitle = "하위 에이전트 '파일 쓰기'의 요청";
    const card = '[data-role="approval-card"]';
    const allow = '[data-role="approval-option"][data-verdict="allow"]';
    await until('Parent approval card', async () => (await texts('[data-role="approval-card-title"]')).join('') === waitingTitle, 15_000, 200);
    check(await count(card) === 1 && await count(allow) === 1
      && await count('[data-role="approval-option"][data-verdict="deny"]') === 1
      && await count('[data-role="approval-option"]') === 2
      && await count('[data-role="approval-remember-line"]') === 0, 'The forwarded card must offer a one-time decision');
    const shownPath = await page.evaluate('document.querySelector(\'[data-role="approval-request-target"]\').getAttribute("title")');
    check(shownPath === expectedFile, 'The card target: ' + JSON.stringify(shownPath));
    await until('Approval waiting line', async () => (await texts('[data-role="agent-activity"]')).includes('승인 대기 중'), 15_000, 200);
    await shot('subagent-approval-parent.png');
    check(await press('[data-role="agent-open"]'), 'No link to the waiting subagent');
    const childWaiting = await until('Subagent approval', async () => {
      const session = (await ai()).session;
      return session && session.id === writer.id && session.status === 'suspended'
        && session.suspension?.kind === 'approval' ? session : null;
    }, 15_000, 200);
    await until('Approval notice in the subagent', async () =>
      (await texts('[data-role="subagent-approval-wait"]')).join('') === '상위 대화에서 승인을 기다립니다.', 15_000, 200);
    check(await count(card) === 0 && await count('[data-role="composer"]') === 0, 'The subagent displayed approval controls');
    await shot('subagent-approval-child.png');
    reply = await command({
      type: 'ai_session_resolve', conversation_id: writer.id, suspension_id: childWaiting.suspension.id,
      response: { verdict: 'allow', always: false },
    });
    report.approval.refusedChildResolve = reply;
    check(!reply.ok && String(reply.error).includes(REFUSED), 'The subagent accepted a direct approval: ' + JSON.stringify(reply));
    check(!fs.existsSync(expectedFile), 'The denied direct approval wrote the file');

    check(await press('[data-role="subagent-back"]'), 'No way back to the approval');
    await until('Back at the parent approval', async () => {
      const session = (await ai()).session;
      return session?.id === approvalParent && session.suspension?.id === suspension.id
        && (await texts('[data-role="approval-card-title"]')).join('') === waitingTitle;
    }, 15_000, 200);
    // The card ignores Allow for 600 ms after it appears (session-cards.js GUARD_MS).
    await new Promise(resolve => setTimeout(resolve, 700));
    check(await press(allow), 'The parent has no Allow option');
    await until('The subagent writes after approval', () => fs.existsSync(expectedFile), 30_000, 200);
    await idle(approvalParent);
    check(fs.readFileSync(expectedFile, 'utf8') === '하위 메모', 'The subagent wrote unexpected content');
    const approvalAnswer = await lastAnswer(approvalParent);
    report.approval.answer = approvalAnswer;
    check(approvalAnswer.startsWith('부모 요약:') && approvalAnswer.includes('하위 결과:')
      && approvalAnswer.includes('task_id="' + writer.id + '"') && approvalAnswer.includes('status="completed"'),
    'The parent answer after approval: ' + JSON.stringify(approvalAnswer));
    await until('Parent approval cleared', async () => await count(card) === 0 && (await ai()).tasks.attention.approval === false, 15_000, 200);
    report.checks.approval = true;

    // ---- 7. collect two background results in the order requested ----
    stage = 'background-wait';
    const waitingParent = await newConversation();
    reply = await send('background-wait 두 작업의 결과를 모아 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply));
    const waitAnswer = await until('The parent receives the results', async () => {
      const answer = await lastAnswer(waitingParent);
      return answer.startsWith('부모가 기다린 결과:') ? answer : null;
    }, 30_000, 200);
    await idle(waitingParent);
    const waitChildren = childrenOf(await ai(), waitingParent);
    const early = waitChildren.find(item => item.subagent.description === '먼저 시작한 작업');
    const late = waitChildren.find(item => item.subagent.description === '나중에 시작한 작업');
    check(waitChildren.length === 2 && early && late, 'The background children: ' + JSON.stringify(waitChildren));
    const waitRows = await rowsOf(waitingParent);
    const waitResults = waitRows.filter(row => row.role === 'toolResult' && row.toolName === 'subagent_wait');
    const startedResults = waitRows.filter(row => row.role === 'toolResult' && row.toolName === 'subagent');
    const requestedOrder = [late.id, early.id];
    const waitOrder = [...textOf(waitResults[0]).matchAll(/<subagent_result task_id="([^"]+)" status="completed"/g)]
      .map(match => match[1]);
    report.backgroundWait = { requestedOrder, waitOrder, answer: waitAnswer };
    check(startedResults.length === 2 && startedResults.every((row, index) => !row.isError
      && textOf(row).includes('<subagent_started task_id="' + [early.id, late.id][index] + '"')),
    'The background start results: ' + JSON.stringify(startedResults.map(textOf)));
    check(waitResults.length === 1 && !waitResults[0].isError && waitOrder.join() === requestedOrder.join()
      && waitAnswer.includes('하위 결과: background-wait-child 첫째')
      && waitAnswer.includes('하위 결과: background-wait-child 둘째'),
    'The collected results: ' + JSON.stringify(report.backgroundWait));
    check(!waitRows.some(row => row.role === 'system-message' && row.kind === 'subagent_done'),
      'A subagent collected by wait also sent a completion notice');
    await until('The background answer appears on the page', async () =>
      (await texts('[data-role="session-answer-text"]')).some(text => text.includes('부모가 기다린 결과:')), 15_000, 200);
    await openFold();
    check(await count('[data-role="tool-line"][data-tool="subagent_wait"]') === 0, 'The wait tool appeared in the transcript');
    report.checks.backgroundWait = true;

    // ---- 8. an unclaimed result brings the parent's idle conversation back to work ----
    stage = 'background-notify';
    const notifiedParent = await newConversation();
    reply = await send('background-notify 작업이 끝나면 알려 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply));
    const runningChild = await until('The parent is idle while its subagent is still running', async () => {
      const { session } = await ai();
      return session?.id === notifiedParent && session.status === 'idle'
        && session.subagents?.find(item => item.description === '완료를 알릴 작업' && item.status === 'running');
    }, 20_000, 100);
    check((await lastAnswer(notifiedParent)).startsWith('부모가 백그라운드 작업을 시작했습니다.'),
      'The parent did not answer before completion');
    const pill = '[data-role="subagent-pill"]';
    const runningSection = '[data-role="subagent-popover-running"]';
    const popoverOpen = runningSection + ' [data-role="subagent-popover-open"][data-task="' + runningChild.task_id + '"]';
    await until('The subagent pill stays after the parent turn', async () =>
      (await texts(pill)).join('') === '하위 에이전트 1/1개', 10_000, 100);
    check(await press(pill), 'No subagent pill to open');
    await until('The popover names the running child', async () => await count('[data-role="subagent-popover"]') === 1
      && (await texts(popoverOpen)).some(text => text.includes(runningChild.description)), 10_000, 100);
    await shot('subagent-background-pill.png');
    check(await press(popoverOpen), 'No running subagent to open');
    await until('The pill opens the running subagent', async () => (await ai()).session?.id === runningChild.task_id, 15_000, 100);
    await until('The child has a way back', async () => await count('[data-role="subagent-back"]') === 1, 15_000, 100);
    check(await press('[data-role="subagent-back"]'), 'No way back to the parent from the pill');
    await until('The notification starts a new parent turn', async () =>
      (await lastAnswer(notifiedParent)).startsWith('완료 알림을 받았습니다.'), 30_000, 200);
    await idle(notifiedParent);
    const noticeRows = (await rowsOf(notifiedParent)).filter(row => row.role === 'system-message' && row.kind === 'subagent_done');
    const notice = noticeRows[0]?.subagent_done;
    const noticeAnswer = await lastAnswer(notifiedParent);
    report.backgroundNotify = { notice, answer: noticeAnswer };
    check(noticeRows.length === 1 && notice?.task_id === runningChild.task_id
      && notice.description === runningChild.description && notice.status === 'completed'
      && noticeAnswer.includes('<subagent_done task_id="' + runningChild.task_id + '" status="completed">')
      && noticeAnswer.includes('하위 결과: background-notify-child 알림 확인'),
    'The completion notice: ' + JSON.stringify(report.backgroundNotify));
    await until('Completion notice on the page', async () =>
      (await texts('[data-role="subagent-done-text"]')).join('') ===
        "하위 에이전트 '" + runningChild.description + "'이 끝났습니다", 15_000, 200);
    check(await count(pill) === 0, 'The pill stayed after the parent and child completed');
    const doneOpen = '[data-role="subagent-done-open"][data-task="' + runningChild.task_id + '"]';
    check((await texts(doneOpen)).join('') === '대화 보기', 'The completion notice has no conversation link');
    await shot('subagent-background-done.png');
    check(await press(doneOpen), 'Cannot open the completed subagent');
    await until('The notice opens the completed subagent', async () => (await ai()).session?.id === runningChild.task_id
      && (await texts('[data-role="session-answer-text"]')).some(text => text.includes('하위 결과: background-notify-child')),
    15_000, 200);
    report.checks.backgroundNotify = true;

    // ---- 9. a fork gets its parent's history, model, tool list and provider session ----
    stage = 'fork-context';
    const forkParent = await newConversation();
    const seedPrompt = 'fork-seed 이전 턴에 정한 암호는 갈대입니다.';
    reply = await send(seedPrompt);
    check(reply.ok, 'Seed: ' + JSON.stringify(reply));
    const seedAnswer = await until('The seed turn answers', async () => {
      const answer = await lastAnswer(forkParent);
      return answer.includes(seedPrompt) ? answer : null;
    }, 25_000, 200);
    await idle(forkParent);
    reply = await send('fork-context 먼저 정한 문장을 확인해 줘');
    check(reply.ok, 'Fork: ' + JSON.stringify(reply));
    const forkAnswer = await until('The parent receives the fork result', async () => {
      const answer = await lastAnswer(forkParent);
      return answer.startsWith('부모가 분기 결과를 받았습니다.') ? answer : null;
    }, 30_000, 200);
    await idle(forkParent);
    const forkChildren = childrenOf(await ai(), forkParent);
    const [fork] = forkChildren;
    check(forkChildren.length === 1 && fork.subagent.profile === 'fork_self', 'The fork conversation: ' + JSON.stringify(forkChildren));
    const forkRows = await rowsOf(fork.id);
    const seedRow = forkRows.findIndex(row => row.role === 'user' && textOf(row) === seedPrompt);
    const forkInstructions = forkRows.findIndex(row => row.role === 'system-message' && row.kind === 'subagent_instructions');
    const forkPrompt = forkRows.findIndex(row => row.role === 'user' && textOf(row).startsWith('fork-child '));
    report.fork = { id: fork.id, answer: forkAnswer };
    check(seedRow >= 0 && forkRows.slice(seedRow + 1, forkInstructions).some(row => row.role === 'assistant'
      && row.provider === state.provider && row.model === state.model && textOf(row) === seedAnswer)
      && forkInstructions >= 0 && forkPrompt > forkInstructions
      && !forkRows.slice(0, forkPrompt).some(row => row.role === 'assistant'
        && row.content.some(part => part.type === 'toolCall' && part.name === 'subagent')),
    'The fork did not start from the parent transcript before the spawn call');
    check(forkAnswer.includes('분기한 하위 결과: ' + seedPrompt)
      && forkAnswer.includes('model: ' + state.provider + '/' + state.model)
      && forkAnswer.includes('session: ' + forkParent) && forkAnswer.includes('subagent tool: true'),
    'The fork model request: ' + JSON.stringify(report.fork));
    report.checks.forkContext = true;

    // ---- 10. an unclaimed background approval wakes the parent and is answered once ----
    stage = 'background-approval';
    const backgroundParent = await newConversation();
    const backgroundFile = path.join(approvalDir, 'subagent-background-note.txt');
    reply = await command({ type: 'ai_session_set', conversation_id: backgroundParent, permission_mode: 'guard' });
    check(reply.ok, 'Guard mode: ' + JSON.stringify(reply));
    reply = await send('background-approval 메모를 남겨 줘');
    check(reply.ok, 'Send: ' + JSON.stringify(reply));
    const backgroundWriter = await until('The parent finishes before the approval request', async () => {
      const { session } = await ai();
      return session?.id === backgroundParent && session.status === 'idle'
        && session.subagents?.find(item => item.description === '백그라운드 파일 쓰기' && item.status === 'running');
    }, 20_000, 100);
    check((await lastAnswer(backgroundParent)).startsWith('부모가 승인 대기 작업을 시작했습니다.'),
      'The first background approval turn did not finish');
    const forwarded = await until('The approval event wakes the parent', async () => {
      const { session } = await ai();
      const pending = session?.suspension;
      return session?.id === backgroundParent && session.status === 'suspended' && pending?.kind === 'approval'
        && pending.request?.subagent?.task_id === backgroundWriter.task_id ? pending : null;
    }, 25_000, 200);
    report.backgroundApproval = { request: forwarded.request };
    check(forwarded.can_remember === false && forwarded.request.type === 'file' && forwarded.request.op === 'write'
      && forwarded.request.path === backgroundFile && !fs.existsSync(backgroundFile),
    'The background approval request: ' + JSON.stringify(forwarded));
    await until('Background approval card', async () => (await texts('[data-role="approval-card-title"]')).join('')
      === "하위 에이전트 '백그라운드 파일 쓰기'의 요청", 15_000, 200);
    check(await count('[data-role="approval-remember-line"]') === 0, 'The background approval can be remembered');
    const backgroundNotice = "하위 에이전트 '백그라운드 파일 쓰기'의 승인을 기다립니다";
    await until('Waiting notice on the page', async () =>
      (await texts('[data-role="subagent-done-text"]')).join('') === backgroundNotice, 15_000, 200);
    await shot('subagent-background-approval.png');
    // Let the same 600 ms card guard used by the foreground approval elapse.
    await new Promise(resolve => setTimeout(resolve, 700));
    check(await press(allow), 'The background approval has no Allow option');
    const backgroundAnswer = await until('The background request returns the child result', async () => {
      const answer = await lastAnswer(backgroundParent);
      return answer.startsWith('백그라운드 승인 결과:') ? answer : null;
    }, 30_000, 200);
    await idle(backgroundParent);
    const approvalNotices = (await rowsOf(backgroundParent))
      .filter(row => row.role === 'system-message' && row.kind === 'subagent_done')
      .map(row => row.subagent_done);
    report.backgroundApproval.answer = backgroundAnswer;
    report.backgroundApproval.notices = approvalNotices;
    check(fs.existsSync(backgroundFile) && fs.readFileSync(backgroundFile, 'utf8') === '하위 메모'
      && backgroundAnswer.includes('task_id="' + backgroundWriter.task_id + '" status="completed"')
      && backgroundAnswer.includes('하위 결과:'), 'The background subagent did not finish after approval');
    check(approvalNotices.length === 1 && approvalNotices[0]?.status === 'waiting_approval'
      && approvalNotices[0].task_id === backgroundWriter.task_id,
    'The background approval was notified more than once: ' + JSON.stringify(approvalNotices));
    report.checks.backgroundApproval = true;

    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'subagent-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^subagent-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
      if (!removeOwn(root, approvalDir, /^subagent-approval-[A-Za-z0-9]+$/)) {
        report.notes.push('The test write directory could not be removed: ' + approvalDir);
      }
    } else {
      report.notes.push('Profile kept: ' + profile);
      report.notes.push('Write directory kept: ' + approvalDir);
    }
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'subagent-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' subagent'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
