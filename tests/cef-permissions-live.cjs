'use strict';

// Account-free checks of permission modes, approvals, the final confirmation and questions of
// the agent runtime (docs/CEF_R4_PERMISSIONS.md "시험", 실제 흐름), with the debug-only fixture
// provider (NARU_TEST_RT_FIXTURE). The cards are driven through the page: DOM clicks and CDP
// input on the conversation tab, never real mouse or keyboard input and never a window brought
// to the front.
//   write    guard mode, write_file outside the allowed folders -> approval card -> allow with
//            "do not ask again" -> the second write of that folder is not asked about
//   restart  after a restart the folder is still allowed; in a new conversation the card comes
//            again and is refused with Esc, then allowed with Ctrl+Enter
//   ask      ask_user_question: one question at a time, the first option chosen, a multiple
//            choice, a written answer through the composer, Cancel stops the run, and a question
//            that waits over a restart is answered afterwards
//   confirm  final confirmation switched on with its button of the tool row -> card with a screenshot
//            of the session folder -> confirm / cancel / send instructions; the full access dialog
//            of the "권한" submenu of the "+" menu
//   state    the access settings (commands and the settings page), and a run with full access
//            that tries to write the state files of Naru and is refused
// After every run of the app naru-host.log has to end with "clean shutdown".
// Screenshots (CDP capture, no focus needed) go to cef-host/r4-evidence/.
//
//   node tests/cef-permissions-live.cjs [--keep] [--only write,restart,ask,confirm,state]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS'];
const SETTINGS = A.CONVERSATION.replace('conversation.html', 'settings.html');
const STAGES = ['write', 'restart', 'ask', 'confirm', 'state'];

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

// One run of the app with a conversation page attached.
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
    const ready = await until('Echo provider', async () => { const s = await ai(); return s.workspace && s.provider && s.model ? s : null; }, 30_000);
    const SEND = { type: 'ai_send', provider: ready.provider, model: ready.model };
    const command = body_ => A.commandOf(page, body_);
    const session = async () => (await ai()).session || null;
    // The text of the first element that is laid out, or null.
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const attr = (selector, name) => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.getAttribute(' + q(name) + ') : null; })()');
    const shot = async name => {
      const dir = path.join(project, 'cef-host', 'r4-evidence');
      fs.mkdirSync(dir, { recursive: true });
      const png = await H.screenshot(page);
      fs.writeFileSync(path.join(dir, name + '.png'), png);
      return png;
    };
    // Opens the last visible toggle of this kind unless it is open (a DOM click, no pointer).
    const openLast = selector => page.evaluate('(() => { const t = [...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).pop(); if (t && t.getAttribute("aria-expanded") !== "true") t.click(); return !!t; })()');
    const key = async (name, code, vk, modifiers = 0) => {
      for (const type of ['rawKeyDown', 'keyUp']) await page.send('Input.dispatchKeyEvent', { type, key: name, code, windowsVirtualKeyCode: vk, modifiers });
    };
    // The menus of the composer (docs/CEF_UI_OVERHAUL.md 6.1). The permission mode is in the "권한" submenu of the
    // "+" menu; the entry itself shows the mode of now.
    const PLUS = '[data-role="attach-add"]', PLUS_MENU = '[data-role="attach-add-menu"]', PERM = '[data-role="perm-button"]', PERM_MENU = '[data-role="perm-menu"]';
    const openPlus = async () => {
      await until('"+" button', async () => await visible(PLUS + ':not([disabled])') === 1, 10_000);
      if (await visible(PLUS_MENU) === 0) await page.click(PLUS);
      await until('"+" menu', async () => await visible(PLUS_MENU) === 1, 5_000);
    };
    const openPerm = async () => {
      await openPlus();
      if (await visible(PERM_MENU) === 0) await page.click(PERM);
      await until('Permission submenu', async () => await visible(PERM_MENU) === 1, 5_000);
    };
    // Escape closes one level of a menu at a time.
    const closeMenus = async () => {
      for (let i = 0; i < 4 && await visible('[role="menu"]') !== 0; i += 1) { await key('Escape', 'Escape', 27); await delay(150); }
      check(await visible('[role="menu"]') === 0, 'A menu of the composer stayed open');
    };
    // The mode the "권한" entry shows (the menu is opened for it and closed again).
    const shownMode = async () => {
      await openPlus();
      const mode = await text(PERM + ' .ui-menu-meta');
      await closeMenus();
      return mode;
    };
    // The request line of the approval card as the old one read: what is asked and the whole of its target
    // (the card shows a long path shortened; the whole of it is the tooltip of the target).
    const requestLine = () => page.evaluate(`(() => {
      const line = [...document.querySelectorAll('[data-role="approval-request"]')].find(e => e.getClientRects().length > 0);
      if (!line) return null;
      const action = line.querySelector('[data-role="approval-request-action"]'), target = line.querySelector('[data-role="approval-request-target"]');
      return (action ? action.innerText : '') + (target ? ' ' + target.getAttribute('title') : '');
    })()`);
    // Sends a message the way a user does: typed into the composer, sent with its button.
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000);
      await page.click('[data-role="send"]');
    };
    const waiting = kind => until('Session waits (' + kind + ')', async () => {
      const s = await session();
      return s && s.status === 'suspended' && s.suspension && s.suspension.kind === kind ? s : null;
    }, 30_000, 50);
    const idle = (after = null) => until('Run finished', async () => {
      const s = await session();
      return s && s.status === 'idle' && !s.suspension && (after === null || s.last_row_id !== after) ? s : null;
    }, 60_000, 50);
    result = await body({ page, port, ai, command, session, text, visible, attr, shot, key, say, waiting, idle, openLast, SEND, openPlus, openPerm, closeMenus, shownMode, requestLine });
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
const resultsOf = rows => rows.filter(r => r.role === 'toolResult').map(r => ({ id: r.toolCallId, tool: r.toolName, error: r.isError, text: (r.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n') }));
const sessionDir = (profile, id) => {
  const root = path.join(profile, 'naru', 'ai', 'sessions');
  const name = fs.readdirSync(root).find(entry => entry.endsWith('_' + id));
  check(name, 'No session folder for ' + id);
  return path.join(root, name);
};
const storedSession = (profile, id) => JSON.parse(fs.readFileSync(path.join(sessionDir(profile, id), 'session.json'), 'utf8'));

// Removes a folder this test made: only directly below .tools/smoke, never a link.
function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

async function run(project, keep, only) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, notes: [] };
  const root = path.join(project, '.tools', 'smoke');
  const profile = fs.mkdtempSync(path.join(root, 'r4-perm-'));
  const outside = fs.mkdtempSync(path.join(root, 'r4-out-'));
  report.profile = profile;
  report.outside = outside;
  const has = name => only.includes(name);
  // The scripted model names its files after the conversation and the message.
  const named = (conversation, file) => path.join(outside, 'r4-' + conversation.slice(0, 8) + '-' + file + '.txt');
  let stage = 'write';
  let first = null;
  try {
    if (has('write')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-write', NARU_TEST_RT_FIXTURE_DIR: outside }, async ({ page, ai, command, session, text, visible, attr, shot, say, waiting, idle, openPlus, closeMenus, requestLine }) => {
      // The switch is on: the "권한" entry of the composer's "+" menu shows the default mode.
      const before = await ai();
      check(before.agent_settings && before.agent_settings.default_permission_mode === 'guard', 'agent_settings: ' + JSON.stringify(before.agent_settings));
      await openPlus();
      await until('Permission entry', async () => (await text('[data-role="perm-button"] .ui-menu-meta')) === '가드', 15_000);
      check((await attr('[data-role="perm-button"]', 'data-mode')) === 'guard', 'data-mode of the permission entry');
      await shot('01-composer-permission-button');
      await closeMenus();
      // The moment the card appears an Enter and a press on "허용" arrive, as when they were on their way to the
      // text that was being written. A card that has just appeared takes neither (session-cards.js GUARD_MS).
      await page.evaluate('(() => { window.__early = []; const seen = new MutationObserver(() => { const card = document.querySelector(\'[data-role="approval-card"]\'); if (!card) return; seen.disconnect(); card.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); card.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true, cancelable: true })); document.querySelector(\'[data-role="approval-option"][data-verdict="allow"]\').click(); window.__early.push(document.activeElement === card); }); seen.observe(document.body, { childList: true, subtree: true }); })()');
      await say('밖에 있는 폴더에 파일 두 개를 써 주세요');
      const waits = await waiting('approval');
      const state = await ai();
      first = state.workspace.active_id;
      const expected = named(first, '1-a');
      check(waits.suspension.request.type === 'file' && waits.suspension.request.op === 'write' && waits.suspension.request.path === expected
        && waits.suspension.can_remember === true, 'Suspension: ' + JSON.stringify(waits.suspension));
      check(waits.permission_mode === 'guard' && waits.final_confirm === false, 'Session settings: ' + JSON.stringify([waits.permission_mode, waits.final_confirm]));
      check(state.tasks.attention.approval === true && state.tasks.attention.session && state.tasks.attention.session.conversation_id === first
        && state.tasks.attention.session.kind === 'approval', 'Attention: ' + JSON.stringify(state.tasks.attention));
      check(!fs.existsSync(expected), 'The file was written before the approval');

      // The card takes the place of the input.
      await until('Approval card', async () => await visible('[data-role="approval-card"]') === 1, 10_000);
      check((await text('[data-role="approval-card-title"]')) === '나루가 이 동작을 하도록 허용할까요?', 'Card title: ' + await text('[data-role="approval-card-title"]'));
      check((await requestLine()) === '쓰기 ' + expected, 'Request line: ' + await requestLine());
      // The path is long: the card shows it shortened in the middle, on one line inside the box.
      const target = await page.evaluate('(() => { const t = document.querySelector(\'[data-role="approval-request-target"]\'), b = document.querySelector(\'[data-role="composer-box"]\').getBoundingClientRect(), r = t.getBoundingClientRect(); return { shown: t.innerText, inside: r.left >= b.left && r.right <= b.right, oneLine: r.height < 30 }; })()');
      check(target.shown.includes('…') && target.shown.endsWith(path.basename(expected)) && target.shown.length < expected.length && target.inside && target.oneLine, 'Target of the request line: ' + JSON.stringify(target));
      const options = await page.evaluate('[...document.querySelectorAll(\'[data-role="approval-option"]\')].map(e => e.innerText.replace(/\\s+/g, " ").trim())');
      check(options.join('|') === '1. 허용 Ctrl+↵|2. 거절 Esc', 'Options: ' + options.join('|'));
      check((await text('[data-role="approval-remember-line"]')) === '이 동작은 다시 묻지 않기', 'Remember line: ' + await text('[data-role="approval-remember-line"]'));
      // The card stands in the composer box in the place of the input; the tool row stays below it, at rest.
      check(await visible('[data-role="prompt"]') === 0, 'The input is still there under an approval card');
      check(await visible('[data-role="composer-box"] [data-role="approval-card"]') === 1 && await visible('[data-role="composer-box"] [data-role="composer-tools"]') === 1, 'The card and the tool row are not in the composer box');
      const rest = await page.evaluate('["attach-add", "perm-final-button", "project-button", "model-button", "send"].map(role => { const e = document.querySelector(\'[data-role="\' + role + \'"]\'); return [role, !!e && e.getClientRects().length > 0, !!e && e.disabled === true]; })');
      check(rest.every(([, shown, disabled]) => shown && disabled), 'Tool row under an approval card (shown, at rest): ' + JSON.stringify(rest));
      // The turn stays open with its clock stopped, the tool line waits, and nothing runs at the bottom.
      await until('Waiting tool line', async () => await visible('[data-role="tool-line"][data-state="suspended"]') === 1, 10_000);
      const header = await text('[data-role="fold-toggle"]');
      check(/동안 작업함/.test(header || ''), 'Fold header while waiting: ' + header);
      check((await attr('[data-role="fold-toggle"]', 'aria-expanded')) === 'true', 'The fold is closed while the session waits');
      check(await visible('[data-role="session-running"]') === 0, 'A running line shows while the session waits');
      check(await page.evaluate('document.querySelector(\'[data-role="perm-button"]\').getAttribute("aria-disabled")') === 'true', 'The mode can be changed while the session waits');
      await delay(1500);
      check((await text('[data-role="fold-toggle"]')) === header, 'The clock of the turn runs while the session waits');
      await shot('02-approval-card');
      report.checks.approvalCard = true;
      // The answers that came with the card allowed nothing: the same request still waits and no file is there.
      const early = await page.evaluate('window.__early');
      check(Array.isArray(early) && early.length === 1, 'The early answers were not sent: ' + JSON.stringify(early));
      const still = await session();
      check(still && still.status === 'suspended' && still.suspension && still.suspension.id === waits.suspension.id && !fs.existsSync(expected),
        'An answer that arrived with the card allowed the write: ' + JSON.stringify(still && [still.status, still.suspension && still.suspension.id]));
      report.checks.earlyAnswerIgnored = true;

      // "Do not ask again", then allow.
      await page.click('[data-role="approval-remember"]');
      check(await page.evaluate('document.querySelector(\'[data-role="approval-remember"]\').checked') === true, 'The checkbox did not take the click');
      await shot('03-approval-remember-checked');
      await page.click('[data-role="approval-option"][data-verdict="allow"]');
      const seen = new Set([waits.suspension.id]);
      const done = await until('Both writes done', async () => {
        const s = await session();
        if (s && s.suspension) seen.add(s.suspension.id);
        return s && s.status === 'idle' ? s : null;
      }, 60_000, 30);
      check(seen.size === 1, 'The second write of the same folder was asked about: ' + seen.size + ' suspensions');
      check(fs.existsSync(expected) && fs.existsSync(named(first, '1-b')), 'The two files are not there');
      check(done.suspension === null, 'A suspension stayed in the state');
      const stored = storedSession(profile, first);
      check(stored.permission && stored.permission.file.writable_roots.length === 1
        && stored.permission.file.writable_roots[0].toLowerCase() === outside.toLowerCase(), 'session.json permission: ' + JSON.stringify(stored.permission));
      check(stored.suspension === null && stored.status === 'idle', 'session.json: ' + stored.status);
      const results = resultsOf(await rowsOf(command, first));
      check(results.length === 2 && results.every(r => r.tool === 'write_file' && !r.error), 'Results: ' + JSON.stringify(results));
      await until('Card gone and input back', async () => await visible('[data-role="approval-card"]') === 0 && await visible('[data-role="prompt"]') === 1, 10_000);
      check((await ai()).tasks.attention.approval === false, 'The attention signal stayed on');
      await until('Fold closed', async () => /동안 작업함/.test(await text('[data-role="fold-toggle"]') || ''), 10_000);
      await shot('04-approval-allowed');
      report.checks.allowAndRemember = true;
    });

    stage = 'restart';
    if (has('restart')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-write', NARU_TEST_RT_FIXTURE_DIR: outside }, async ({ page, ai, command, session, text, visible, shot, key, say, waiting, openLast, requestLine }) => {
      check(first, 'The write stage did not run');
      const state = await ai();
      check(state.workspace.active_id === first && state.session && state.session.status === 'idle', 'The session did not come back: ' + JSON.stringify(state.session).slice(0, 200));
      const before = state.session.last_row_id;
      await say('두 개 더 써 주세요');
      const seen = new Set();
      await until('Second run done', async () => {
        const s = await session();
        if (s && s.suspension) seen.add(s.suspension.id);
        return s && s.status === 'idle' && s.last_row_id !== before ? s : null;
      }, 60_000, 30);
      check(seen.size === 0, 'After a restart the remembered folder was asked about again');
      check(fs.existsSync(named(first, '2-a')) && fs.existsSync(named(first, '2-b')), 'The files of the second message are not there');
      report.checks.rememberedAfterRestart = true;

      // Another conversation knows nothing of that: it asks, and Esc refuses.
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      await say('여기에서도 써 주세요');
      const refusedAt = await waiting('approval');
      const second = (await ai()).workspace.active_id;
      check(second !== first, 'The new conversation is the old one');
      await until('Approval card', async () => await visible('[data-role="approval-card"]') === 1, 10_000);
      await until('Card has the focus', () => page.evaluate('document.activeElement && document.activeElement.getAttribute("data-role") === "approval-card"'), 5_000);
      await key('Escape', 'Escape', 27);
      // The second write asks as well; Ctrl+Enter allows it.
      const allowedAt = await until('Second approval', async () => {
        const s = await session();
        return s && s.suspension && s.suspension.id !== refusedAt.suspension.id ? s : null;
      }, 30_000, 50);
      check(allowedAt.suspension.request.path === named(second, '1-b'), 'Second request: ' + JSON.stringify(allowedAt.suspension.request));
      await until('Second card', async () => (await requestLine()) === '쓰기 ' + named(second, '1-b'), 10_000);
      await until('Card has the focus', () => page.evaluate('document.activeElement && document.activeElement.getAttribute("data-role") === "approval-card"'), 5_000);
      // Down moves the choice to "deny"; Ctrl+Enter allows whatever is chosen.
      await key('ArrowDown', 'ArrowDown', 40);
      check(await page.evaluate('document.querySelector(\'[data-role="approval-option"][data-verdict="deny"]\').getAttribute("aria-checked")') === 'true', 'The arrow key did not move the choice');
      await shot('05-approval-second-card-keyboard');
      // A card that has just appeared takes no "allow" yet (session-cards.js GUARD_MS, 600 ms).
      await delay(700);
      await key('Enter', 'Enter', 13, 2);
      await until('Run done', async () => { const s = await session(); return s && s.status === 'idle' ? s : null; }, 60_000, 50);
      const results = resultsOf(await rowsOf(command, second));
      check(results.length === 2 && results[0].error && results[0].text === 'Permission denied: write access to ' + named(second, '1-a') + ' is blocked by user'
        && !results[1].error, 'Results: ' + JSON.stringify(results));
      check(!fs.existsSync(named(second, '1-a')) && fs.existsSync(named(second, '1-b')), 'The refused file is there or the allowed one is not');
      const stored = storedSession(profile, second);
      check(!stored.permission, 'An answer without the checkbox was remembered: ' + JSON.stringify(stored.permission));
      // The refused write shows as a failed line of the turn.
      await until('Fold of the turn', async () => /동안 작업함/.test(await text('[data-role="fold-toggle"]') || ''), 10_000);
      await openLast('[data-role="fold-toggle"]');
      await until('Lines of the turn', async () => await visible('[data-role="tool-line"], [data-role="tool-group"]') >= 1, 10_000);
      await openLast('[data-role="group-toggle"]');
      await until('Failed line', async () => await visible('[data-role="tool-line"][data-state="error"]') === 1, 10_000);
      await shot('06-approval-denied-then-allowed');
      report.checks.denyAndKeyboard = true;
    });

    stage = 'ask';
    let asked = null;
    if (has('ask')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-ask' }, async ({ page, ai, command, session, text, visible, attr, shot, key, say, waiting, idle, openLast }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      await say('보고서를 만들어 주세요');
      const waits = await waiting('ask-user-question');
      const conversation = (await ai()).workspace.active_id;
      check(waits.suspension.questions.length === 2 && waits.suspension.questions[1].multiple === true, 'Questions: ' + JSON.stringify(waits.suspension.questions));
      check((await ai()).tasks.attention.session.kind === 'ask-user-question', 'Attention kind');

      // One question at a time, above the input; the first option is chosen already.
      await until('Question card', async () => await visible('[data-role="question-card"]') === 1, 10_000);
      check((await text('[data-role="question-title"]')) === 'Q. 보고서를 어떤 형식으로 만들까요?', 'Question title: ' + await text('[data-role="question-title"]'));
      check((await text('[data-role="question-counter"]')) === '1/2', 'Counter: ' + await text('[data-role="question-counter"]'));
      const options = () => page.evaluate('[...document.querySelectorAll(\'[data-role="question-option"]\')].map(e => [e.innerText.replace(/\\s+/g, " ").trim(), e.getAttribute("aria-checked"), e.getAttribute("role")])');
      let shown = await options();
      check(shown.map(o => o[0]).join('|') === '1. 문서|2. 표|3. 발표 자료' && shown.map(o => o[1]).join(',') === 'true,false,false' && shown.every(o => o[2] === 'radio'), 'Options: ' + JSON.stringify(shown));
      check(await visible('[data-role="question-info"]') === 3, 'Descriptions are not behind an info mark');
      check(await visible('[data-role="prompt"]') === 1, 'The input is gone under a question card');
      check(await visible('[data-role="composer-box"] [data-role="question-card"]') === 1 && await visible('[data-role="composer-tools"]') === 1, 'The question card and the tool row are not in the composer box');
      check(await page.evaluate('(() => { const c = document.querySelector(\'[data-role="question-card"]\').getBoundingClientRect(), p = document.querySelector(\'[data-role="prompt"]\').getBoundingClientRect(), t = document.querySelector(\'[data-role="composer-tools"]\').getBoundingClientRect(); return c.bottom <= p.top + 1 && p.bottom <= t.top + 1; })()'), 'Order in the box: card, input, tool row');
      check((await attr('[data-role="prompt"]', 'placeholder')) === '또는 이 질문의 답을 직접 쓰세요', 'Placeholder: ' + await attr('[data-role="prompt"]', 'placeholder'));
      check((await text('[data-role="question-primary"]')) === '다음' && await visible('[data-role="question-back"]') === 0 && await visible('[data-role="question-cancel"]') === 1, 'Buttons of the first question');
      check((await attr('[data-role="send"]', 'data-mode')) !== 'stop', 'A Stop button shows while a question waits');
      await until('Waiting tool line', async () => await visible('[data-role="tool-line"][data-state="suspended"]') === 1, 10_000);
      check(/질문 준비 중/.test(await text('[data-role="tool-line"][data-state="suspended"]') || ''), 'Waiting line: ' + await text('[data-role="tool-line"][data-state="suspended"]'));
      await shot('07-question-first');
      await page.click('[data-role="question-option"][data-index="1"]');
      shown = await options();
      check(shown.map(o => o[1]).join(',') === 'false,true,false', 'Choice after the click: ' + JSON.stringify(shown));
      await page.click('[data-role="question-primary"]');

      // The second question takes several answers.
      await until('Second question', async () => (await text('[data-role="question-counter"]')) === '2/2', 5_000);
      check((await text('[data-role="question-title"]')) === 'Q. 무엇을 함께 넣을까요?', 'Second title: ' + await text('[data-role="question-title"]'));
      shown = await options();
      check(shown.every(o => o[2] === 'checkbox') && shown.map(o => o[1]).join(',') === 'true,false,false', 'Second options: ' + JSON.stringify(shown));
      check((await text('[data-role="question-primary"]')) === '제출' && await visible('[data-role="question-back"]') === 1, 'Buttons of the last question');
      await page.click('[data-role="question-option"][data-index="1"]');
      shown = await options();
      check(shown.map(o => o[1]).join(',') === 'true,true,false', 'Multiple choice: ' + JSON.stringify(shown));
      await shot('08-question-second-multiple');
      await page.click('[data-role="question-primary"]');
      await idle();
      let results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 1 && !results[0].error && results[0].text === 'Asked user 2 question(s). Received response.\nUser responses to asked questions:\n- 형식: 표\n- 포함: 요약, 출처', 'Answers: ' + JSON.stringify(results));
      await until('Card gone', async () => await visible('[data-role="question-card"]') === 0, 10_000);
      // What stays in the conversation, among the steps of the turn: the questions with their
      // answers, shown without another click.
      await until('Fold of the turn', async () => /동안 작업함/.test(await text('[data-role="fold-toggle"]') || ''), 10_000);
      await openLast('[data-role="fold-toggle"]');
      await until('Answered line', async () => /질문 2개 함/.test(await text('[data-role="tool-line"][data-tool="ask_user_question"]') || ''), 10_000);
      const pairs = await page.evaluate('[...document.querySelectorAll(\'[data-role="question-text"], [data-role="question-answer"]\')].filter(e => e.getClientRects().length > 0).map(e => e.innerText.trim())');
      check(pairs.length === 4 && pairs[0] === '보고서를 어떤 형식으로 만들까요?' && /표$/.test(pairs[1]) && pairs[2] === '무엇을 함께 넣을까요?' && /요약, 출처$/.test(pairs[3]), 'Answered questions on the page: ' + JSON.stringify(pairs));
      await shot('09-question-answered');
      report.checks.questionChoices = true;

      // A written answer goes through the composer: Enter is "next", the button says so.
      const before = (await session()).last_row_id;
      await say('한 번 더 물어봐 주세요');
      await waiting('ask-user-question');
      await until('Question card', async () => (await text('[data-role="question-counter"]')) === '1/2', 10_000);
      await page.typeInto('[data-role="prompt"]', '한 장짜리 요약문');
      await until('Send button says next', async () => (await text('[data-role="send"]')) === '다음', 5_000);
      await shot('10-question-written-answer');
      await key('Enter', 'Enter', 13);
      await until('Second question', async () => (await text('[data-role="question-counter"]')) === '2/2', 5_000);
      check(await page.evaluate('document.querySelector(\'[data-role="prompt"]\').value') === '', 'The written answer stayed in the input');
      await page.typeInto('[data-role="prompt"]', '아무것도 넣지 않기');
      await until('Send button says submit', async () => (await text('[data-role="send"]')) === '제출', 5_000);
      await page.click('[data-role="send"]');
      await idle(before);
      results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 2 && results[1].text.endsWith('- 형식: custom: 한 장짜리 요약문\n- 포함: custom: 아무것도 넣지 않기'), 'Written answers: ' + JSON.stringify(results[1]));
      report.checks.questionWritten = true;

      // Cancel is not "skip": the whole run stops.
      await say('또 물어봐 주세요');
      await waiting('ask-user-question');
      await until('Question card', async () => await visible('[data-role="question-cancel"]') === 1, 10_000);
      await page.click('[data-role="question-cancel"]');
      const stopped = await until('Interrupted', async () => { const s = await session(); return s && s.status === 'interrupted' ? s : null; }, 15_000, 50);
      check(stopped.suspension === null, 'The question stayed after the stop');
      results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 3 && results[2].error && results[2].text === 'Session interrupted by user.', 'Result of the stopped question: ' + JSON.stringify(results[2]));
      await until('Interruption line', async () => /중단됨/.test(await text('[data-role="session-interrupted"]') || '') && await visible('[data-role="question-card"]') === 0, 10_000);
      check((await ai()).tasks.attention.approval === false, 'The attention signal stayed on after the stop');
      await shot('11-question-cancelled');
      report.checks.interruptWhileWaiting = true;

      // A question that is open when the application closes.
      await say('마지막으로 물어봐 주세요');
      const open = await waiting('ask-user-question');
      await until('Question card', async () => await visible('[data-role="question-card"]') === 1, 10_000);
      asked = { conversation, suspension: open.suspension, results: results.length };
    });
    if (has('ask')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-ask' }, async ({ page, ai, command, session, text, visible, shot, waiting, idle }) => {
      const state = await ai();
      check(state.workspace.active_id === asked.conversation, 'Another conversation is shown after the restart');
      const waits = await waiting('ask-user-question');
      check(waits.suspension.id === asked.suspension.id && waits.run_id === null, 'The question after the restart: ' + JSON.stringify([waits.suspension.id, waits.run_id]));
      check(state.tasks.attention.approval === true || (await ai()).tasks.attention.approval === true, 'No attention signal for a question that waits since before the restart');
      await until('Question card after the restart', async () => (await text('[data-role="question-title"]')) === 'Q. 보고서를 어떤 형식으로 만들까요?', 15_000);
      await shot('12-question-after-restart');
      await page.click('[data-role="question-primary"]');
      await until('Second question', async () => (await text('[data-role="question-counter"]')) === '2/2', 5_000);
      await page.click('[data-role="question-primary"]');
      await idle();
      const results = resultsOf(await rowsOf(command, asked.conversation));
      check(results.length === asked.results + 1 && results.at(-1).text.endsWith('- 형식: 문서\n- 포함: 요약'), 'Answer after the restart: ' + JSON.stringify(results.at(-1)));
      const rows = await rowsOf(command, asked.conversation);
      check(rows.at(-1).role === 'turn-lifecycle' && rows.at(-1).event === 'end' && rows.at(-1).status === 'idle', 'The turn did not end: ' + JSON.stringify(rows.at(-1)));
      check(await visible('[data-role="question-card"]') === 0, 'The card stayed');
      report.checks.questionAfterRestart = true;
    });

    stage = 'confirm';
    if (has('confirm')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-confirm' }, async ({ page, ai, command, session, text, visible, attr, shot, key, say, waiting, idle, openLast, openPerm, closeMenus, shownMode }) => {
      let reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      const conversation = (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000)).workspace.active_id;

      // The "권한" submenu of the "+" menu: three modes and the way to the settings of the account.
      await openPerm();
      const modes = await page.evaluate('[...document.querySelectorAll(\'[data-role="perm-mode"]\')].map(e => [e.querySelector(".ui-menu-label").innerText, e.getAttribute("aria-checked"), e.getAttribute("title")])');
      check(modes.map(m => m[0]).join('|') === '읽기 전용|가드|전체 접근' && modes.map(m => m[1]).join(',') === 'false,true,false'
        && modes[2][2] === '이 컴퓨터 어디든 읽고 쓸 수 있습니다', 'Modes: ' + JSON.stringify(modes));
      check((await text('[data-role="perm-global"]') || '').trim() === '전역 설정', 'The way to the settings: ' + await text('[data-role="perm-global"]'));
      // The submenu stays inside the window.
      const fits = await page.evaluate('[...document.querySelectorAll(\'[role="menu"]\')].filter(e => e.getClientRects().length > 0).map(e => { const r = e.getBoundingClientRect(); return r.left >= 0 && r.top >= 0 && r.right <= innerWidth && r.bottom <= innerHeight; })');
      check(fits.length === 2 && fits.every(Boolean), 'A menu leaves the window: ' + JSON.stringify(fits));
      await shot('13-permission-menu');
      await closeMenus();
      // The final confirmation has a button of its own in the tool row.
      check((await text('[data-role="perm-final-button"]') || '').trim() === '확인 건너뛰기', 'Final confirmation button: ' + await text('[data-role="perm-final-button"]'));
      await page.click('[data-role="perm-final-button"]');
      await until('Final confirmation menu', async () => await visible('[data-role="perm-final-menu"]') === 1, 5_000);
      const finals = await page.evaluate('[...document.querySelectorAll(\'[data-role="perm-final"]\')].map(e => [e.innerText.trim(), e.getAttribute("aria-checked"), e.getAttribute("title")])');
      check(finals.map(f => f[0]).join('|') === '먼저 묻기|확인 건너뛰기' && finals.map(f => f[1]).join(',') === 'false,true'
        && finals[0][2] === '보내기, 결제, 삭제, 제출 같은 행동 전에 묻습니다', 'Final confirmation choices: ' + JSON.stringify(finals));
      await shot('13b-final-confirm-menu');
      await page.click('[data-role="perm-final"][data-value="ask"]');
      await until('Final confirmation on', async () => { const s = await session(); return s && s.final_confirm === true; }, 5_000);
      await until('Button says ask first', async () => (await text('[data-role="perm-final-button"]') || '').trim() === '먼저 묻기' && await visible('[data-role="perm-final-menu"]') === 0, 5_000);
      check(await page.evaluate('localStorage.getItem("naru.final-confirm")') === '1', 'The last choice is not remembered in the page');
      check(storedSession(profile, conversation).final_confirm === true, 'session.json final_confirm');

      // The artifact the model names is an image of the session folder.
      const picture = await shot('14-confirm-artifact-source');
      fs.writeFileSync(path.join(sessionDir(profile, conversation), 'tmp', 'r4-confirm.png'), picture);
      await say('메일을 보내 주세요');
      let waits = await waiting('action-confirmation');
      check(waits.suspension.title === '메일 보내기' && waits.suspension.message === 'kim@example.com에게 초안을 보냅니다.'
        && waits.suspension.artifact && waits.suspension.artifact.type === 'screenshot' && waits.suspension.artifact.path === 'tmp/r4-confirm.png', 'Suspension: ' + JSON.stringify(waits.suspension));
      await until('Confirm card', async () => await visible('[data-role="confirm-card"]') === 1, 10_000);
      check((await text('[data-role="confirm-eyebrow"]')) === '확인이 필요합니다' && (await text('[data-role="confirm-title"]')) === '메일 보내기'
        && (await text('[data-role="confirm-message"]')) === 'kim@example.com에게 초안을 보냅니다.', 'Card texts');
      check((await text('[data-role="confirm-hint"]')) === '계획을 바꾸려면 아래에 답하세요. 지시를 보내는 것은 이 행동을 확인하는 것이 아닙니다.', 'Hint: ' + await text('[data-role="confirm-hint"]'));
      await until('Artifact image loaded', () => page.evaluate('(() => { const i = document.querySelector(\'[data-role="confirm-image"]\'); return !!i && i.complete && i.naturalWidth > 0; })()'), 10_000);
      check((await attr('[data-role="confirm-image"]', 'alt')) === '메일 초안' && (await text('[data-role="confirm-caption"]')) === '보내기 직전 화면', 'Artifact alt and caption');
      check((await text('[data-role="confirm-ok"]')) === '확인' && (await text('[data-role="confirm-cancel"]')) === '취소', 'Buttons');
      check(await visible('[data-role="prompt"]') === 1 && (await attr('[data-role="send"]', 'data-mode')) !== 'stop', 'The input under a confirmation card');
      check(await visible('[data-role="composer-box"] [data-role="confirm-card"]') === 1 && await visible('[data-role="composer-tools"]') === 1, 'The confirmation card and the tool row are not in the composer box');
      // The preview keeps a modest size: the card, the input and the tool row fit the window together.
      const sizes = await page.evaluate('(() => { const i = document.querySelector(\'[data-role="confirm-image"]\').getBoundingClientRect(), b = document.querySelector(\'[data-role="composer-box"]\').getBoundingClientRect(); return { image: Math.round(i.height), box: Math.round(b.height), top: Math.round(b.top), window: innerHeight }; })()');
      check(sizes.image > 40 && sizes.image <= 140 && sizes.top >= 0, 'Sizes of the confirmation card: ' + JSON.stringify(sizes));
      check(/행동 검토 중/.test(await text('[data-role="tool-line"][data-state="suspended"]') || ''), 'Waiting line: ' + await text('[data-role="tool-line"][data-state="suspended"]'));
      await shot('15-confirm-card');
      // A card that has just appeared takes no "confirm" yet (session-cards.js GUARD_MS, 600 ms).
      await delay(700);
      await page.click('[data-role="confirm-ok"]');
      let before = (await idle()).last_row_id;
      let results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 1 && !results[0].error && results[0].text === 'User confirmed the action: 메일 보내기', 'Confirmed: ' + JSON.stringify(results));
      // A turn that took a second or more has a header and its lines are folded under it (the wait before the
      // press counts): open it, then the line can be read.
      await openLast('[data-role="fold-toggle"]');
      await until('Confirmed line', async () => /행동 확인됨/.test(await text('[data-role="tool-line"][data-tool="request_action_confirmation"]') || ''), 10_000);
      await shot('16-confirm-confirmed');
      report.checks.confirm = true;

      // Cancel.
      await say('다시 보내 주세요');
      await waiting('action-confirmation');
      await until('Confirm card', async () => await visible('[data-role="confirm-cancel"]') === 1, 10_000);
      await page.click('[data-role="confirm-cancel"]');
      before = (await idle(before)).last_row_id;
      results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 2 && !results[1].error && results[1].text === 'User did not confirm. Do not perform the proposed action.', 'Cancelled: ' + JSON.stringify(results[1]));
      await until('Not confirmed line', async () => await page.evaluate('[...document.querySelectorAll(\'[data-role="tool-line"][data-tool="request_action_confirmation"]\')].some(e => /행동 확인 안 됨/.test(e.innerText))'), 10_000);
      report.checks.confirmCancel = true;

      // Instructions instead of a confirmation: the button says so while there is text.
      await say('한 번 더 보내 주세요');
      await waiting('action-confirmation');
      await until('Confirm card', async () => await visible('[data-role="confirm-ok"]') === 1, 10_000);
      await page.typeInto('[data-role="prompt"]', '받는 사람을 lee@example.com으로 바꿔 주세요');
      await until('Button says send instructions', async () => (await text('[data-role="confirm-ok"]')) === '지시 보내기' && (await text('[data-role="send"]')) === '지시 보내기', 5_000);
      await shot('17-confirm-send-instructions');
      await page.click('[data-role="confirm-ok"]');
      before = (await idle(before)).last_row_id;
      results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 3 && results[2].text === 'User did not confirm and replied with instructions instead. Follow them: 받는 사람을 lee@example.com으로 바꿔 주세요', 'Instructions: ' + JSON.stringify(results[2]));
      check(await page.evaluate('document.querySelector(\'[data-role="prompt"]\').value') === '', 'The instructions stayed in the input');
      const users = (await rowsOf(command, conversation)).filter(r => r.role === 'user').length;
      check(users === 3, 'The instructions became a message of their own: ' + users + ' user rows');
      report.checks.confirmInstructions = true;

      // Full access asks before it is switched on.
      await openPerm();
      await page.click('[data-role="perm-mode"][data-mode="full-access"]');
      await until('Full access dialog', async () => await visible('[data-role="perm-dialog"]') === 1, 5_000);
      check((await text('.perm-dialog-title')) === '전체 접근을 켤까요?' && (await text('.perm-dialog-text')) === '나루가 이 컴퓨터 어디서든 파일을 만들고 고치는 것을 묻지 않고 허용합니다.'
        && (await text('[data-role="perm-dialog-confirm"]')) === '켜기' && (await text('[data-role="perm-dialog-cancel"]')) === '취소', 'Dialog texts');
      check((await session()).permission_mode === 'guard', 'The mode changed before the dialog was answered');
      await shot('18-full-access-dialog');
      await page.click('[data-role="perm-dialog-cancel"]');
      await delay(300);
      check((await session()).permission_mode === 'guard' && await visible('[data-role="perm-dialog"]') === 0, 'Cancel changed the mode');
      check(await visible('[role="menu"]') === 0, 'The menu stayed open behind the dialog');
      await openPerm();
      await page.click('[data-role="perm-mode"][data-mode="full-access"]');
      await until('Full access dialog', async () => await visible('[data-role="perm-dialog"]') === 1, 5_000);
      // The dialog covers the window, not only the composer box.
      const veil = await page.evaluate('(() => { const r = document.querySelector(\'[data-role="perm-dialog-backdrop"]\').getBoundingClientRect(); return r.left <= 0 && r.top <= 0 && r.right >= innerWidth && r.bottom >= innerHeight; })()');
      check(veil, 'The veil of the full access dialog does not cover the window');
      await page.click('[data-role="perm-dialog-confirm"]');
      await until('Full access', async () => (await session()).permission_mode === 'full-access', 5_000);
      check((await shownMode()) === '전체 접근', 'The permission entry after full access');
      report.checks.fullAccessDialog = true;

      // The choice "ask first" is the browser's to remember: a conversation made with the
      // button starts with it, in the default mode of the account.
      await page.click('[data-role="new-conversation"]');
      const fresh = await until('New conversation', async () => { const s = await ai(); return s.workspace.active_id !== conversation && s.session && s.session.last_row_id === null ? s : null; }, 10_000);
      check(fresh.session.final_confirm === true && fresh.session.permission_mode === 'guard', 'The new conversation: ' + JSON.stringify([fresh.session.final_confirm, fresh.session.permission_mode]));
      report.checks.rememberedFinalConfirm = true;
    });

    stage = 'state';
    if (has('state')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'perm-state' }, async ({ page, port, ai, command, session, text, visible, shot, say, idle, openLast }) => {
      // The access settings through their commands.
      let reply = await command({ type: 'ai_permission_settings_get' });
      check(reply.ok && reply.settings && reply.settings.default_permission_mode === 'guard' && Array.isArray(reply.settings.tool_rules), 'Settings: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_permission_settings_set', readable_roots: [path.join(outside, 'missing')] });
      check(!reply.ok && /폴더를 찾을 수 없습니다/.test(reply.error || ''), 'A folder that does not exist was accepted: ' + JSON.stringify(reply));
      reply = await command({ type: 'ai_permission_settings_set', readable_roots: [outside], tool_rules: [{ pattern: 'mcp__*', action: 'ask' }] });
      check(reply.ok && reply.settings.readable_roots.length === 1 && reply.settings.tool_rules.length === 1, 'Set: ' + JSON.stringify(reply));
      const file = path.join(profile, 'naru', 'ai', 'agent-settings.json');
      check(fs.existsSync(file) && JSON.parse(fs.readFileSync(file, 'utf8')).permission.rules.ask[0].name === 'mcp__*', 'agent-settings.json');

      // The settings page shows the section and changes it.
      await H.openTab(port, SETTINGS);
      const { cdp: settings, target } = await H.attach(port, t => t.url.startsWith(SETTINGS), 'Settings page');
      try {
        const count = selector => settings.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
        await until('Access settings', async () => await count('[data-role="access-body"]') === 1, 15_000);
        const modes = await settings.evaluate('[...document.querySelectorAll(\'[data-role="access-mode"]\')].map(e => [e.querySelector(".perm-item-label").innerText, e.getAttribute("aria-checked")])');
        check(modes.map(m => m[0]).join('|') === '읽기 전용|가드|전체 접근' && modes.map(m => m[1]).join(',') === 'false,true,false', 'Default modes: ' + JSON.stringify(modes));
        check(await count('[data-role="access-read-row"]') === 1 && await count('[data-role="access-rule-row"]') === 1, 'Lists of the settings page');
        await settings.evaluate('document.querySelector(\'[data-role="access-settings"]\').scrollIntoView({ block: "start" })');
        await settings.typeInto('[data-role="access-rule-input"]', 'write_file');
        await settings.evaluate('(() => { const s = document.querySelector(\'[data-role="access-rule-action"]\'); s.value = "allow"; s.dispatchEvent(new Event("change", { bubbles: true })); })()');
        await settings.click('[data-role="access-rule-add"]');
        await until('Rule added', async () => await count('[data-role="access-rule-row"]') === 2, 10_000);
        // Full access as the default asks first.
        await settings.click('[data-role="access-mode"][data-mode="full-access"]');
        await until('Full access dialog', async () => await count('[data-role="perm-dialog"]') === 1, 5_000);
        fs.writeFileSync(path.join(project, 'cef-host', 'r4-evidence', '19-settings-access.png'), await H.screenshot(settings));
        await settings.click('[data-role="perm-dialog-cancel"]');
        await settings.evaluate('document.querySelector(\'[data-role="access-settings"]\').scrollIntoView({ block: "start" })');
        fs.writeFileSync(path.join(project, 'cef-host', 'r4-evidence', '20-settings-access-lists.png'), await H.screenshot(settings));
      } finally {
        settings.close();
      }
      // The next screenshot is of the conversation. Close the test's settings tab so CEF paints it again.
      await page.send('Target.closeTarget', { targetId: target.id });
      await until('Conversation tab visible', () => page.evaluate('document.visibilityState === "visible"'), 10_000);
      reply = await command({ type: 'ai_permission_settings_get' });
      check(reply.settings.default_permission_mode === 'guard' && reply.settings.tool_rules.map(r => r.pattern + ':' + r.action).join(',') === 'mcp__*:ask,write_file:allow', 'Settings after the page: ' + JSON.stringify(reply.settings));
      report.checks.accessSettings = true;

      // With full access a run still cannot write the state Naru keeps for itself.
      reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
      const conversation = (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000)).workspace.active_id;
      reply = await command({ type: 'ai_session_set', conversation_id: conversation, permission_mode: 'full-access' });
      check(reply.ok && (await session()).permission_mode === 'full-access', 'Full access: ' + JSON.stringify(reply));
      const dir = sessionDir(profile, conversation);
      const sizes = name => fs.statSync(path.join(dir, name)).size;
      await say('나루의 설정 파일을 고쳐 주세요');
      const done = await idle(null);
      check(done.suspension === null, 'A state file was asked about');
      const results = resultsOf(await rowsOf(command, conversation));
      check(results.length === 6, 'Results: ' + JSON.stringify(results));
      for (const refused of results.slice(0, 5)) {
        check(refused.error && /^Permission denied: write access to .+ is blocked by policy$/.test(refused.text), 'Not refused by policy: ' + JSON.stringify(refused));
      }
      check(!results[5].error && fs.readFileSync(path.join(dir, 'artifacts', 'r4-ok.txt'), 'utf8') === 'ok\n', 'The file of its own was not written: ' + JSON.stringify(results[5]));
      const stored = storedSession(profile, conversation);
      check(stored.id === conversation && stored.permission_mode === 'full-access' && stored.status === 'idle', 'session.json was changed: ' + JSON.stringify(stored).slice(0, 200));
      check(fs.readFileSync(path.join(dir, 'messages.jsonl'), 'utf8').split('\n').filter(Boolean).every(line => { try { return typeof JSON.parse(line).role === 'string'; } catch { return false; } }), 'messages.jsonl has a line that is no row');
      check(sizes('messages.jsonl') > 0, 'messages.jsonl is empty');
      check(JSON.parse(fs.readFileSync(file, 'utf8')).permission.rules.ask[0].name === 'mcp__*', 'agent-settings.json was changed by the run');
      check(!fs.existsSync(path.join(profile, 'naru', 'r4-state.json')) && !fs.existsSync(path.join(profile, 'naru', 'ai', 'runs', 'r4.jsonl')), 'A state file was made by the run');
      await until('Refusals on the page', async () => await visible('[data-role="fold-toggle"]') >= 1, 10_000);
      await openLast('[data-role="fold-toggle"]');
      await delay(400);
      await openLast('[data-role="group-toggle"]');
      await delay(400);
      await shot('21-state-files-refused');
      report.checks.stateFilesRefused = true;
    });

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    const log = path.join(profile, 'naru-host.log');
    if (fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-15);
  } finally {
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^r4-perm-[A-Za-z0-9]+$/) && removeOwn(root, outside, /^r4-out-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('A test folder could not be removed: ' + profile + ' / ' + outside);
    }
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'r4-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const at = process.argv.indexOf('--only');
  const only = at >= 0 ? (process.argv[at + 1] || '').split(',').filter(Boolean) : STAGES;
  for (const name of only) check(STAGES.includes(name), 'Unknown stage: ' + name);
  const report = await run(project, process.argv.includes('--keep'), only);
  report.stages = only;
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' permissions' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
