'use strict';

// Account-free checks of the frame of the conversation page (docs/CEF_UI_OVERHAUL.md 6.2, 6.3,
// cef-host/extension/shell-frame.js) on the new agent runtime (NARU_AGENT_RT=1) with the debug-only
// fixture provider. One tab is driven through its page: DOM reads, clicks and keys sent to the page
// target over CDP. Never real mouse or keyboard input, never a window brought to the front.
//   empty      a conversation that has not begun: the wordmark, no header, the composer in the window
//   header     after the first answer: the title; rename in place (Enter saves, Escape drops, leaving
//              the field saves); the "…" menu by keyboard (arrows, submenu, Escape one level at a time);
//              프로젝트로 옮기기, 보관 / 보관 해제, 삭제 with its question
//   sidebar    the filter menu (보관함, a project), 새 대화 in the project of the filter, the search
//              field folded and unfolded, the sidebar folded away and remembered over a reload
//   narrow     a window of 700 px: the sidebar opens over the content and closes with Escape or a
//              choice; the page never scrolls and the composer stays in the window
//   panel      "옆 패널로 보내기" opens the side panel on this conversation; 설정 opens its tab
// After the run naru-host.log has to end with "clean shutdown".
// Screenshots (CDP capture) go to cef-host/u3-evidence/.
//
//   node tests/cef-frame-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER'];
const PAGE = name => A.CONVERSATION.replace('conversation.html', name + '.html');
// The state is asked for about twice a second, not faster.
const STATE_MS = 500;
const q = selector => JSON.stringify(selector);

const FIRST = '틀 시험 첫 메시지';
const NAME_ENTER = '엔터로 고친 이름';
const NAME_BLUR = '칸을 떠나며 고친 이름';
const PROJECT = '틀 시험 프로젝트';
const SEARCH_WORD = '아무도하지않은말';

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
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

// Removes a folder this test made: only directly below .tools/smoke, never a link.
function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

async function drive(project, profile, report) {
  const port = await A.reservePort();
  const record = startApp(project, profile, port, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'echo' });
  const open = [];
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    const page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    open.push(page);
    // Keys reach the page without its window being in front of anything.
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const ready = await until('Echo provider', async () => { const s = await ai(); return s.workspace && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(ready.agent_settings, 'The new runtime is not what new conversations run on: no ai.agent_settings');
    const command = body => A.commandOf(page, body);
    const session = async () => (await ai()).session || null;
    const visible = (selector, cdp = page) => cdp.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const text = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0); return e ? e.innerText : null; })()');
    const shown = (selector, count = 1, label = selector) => until(label, async () => await visible(selector) === count, 10_000, 150);
    // What has the focus: its data-role, and for a menu entry its id.
    const focused = () => page.evaluate('(() => { const e = document.activeElement; return e ? [e.getAttribute("data-role"), e.getAttribute("data-id"), e.getAttribute("aria-checked")].filter(v => v !== null).join("|") : ""; })()');
    const dir = path.join(project, 'cef-host', 'u3-evidence');
    fs.mkdirSync(dir, { recursive: true });
    const shot = async name => fs.writeFileSync(path.join(dir, name + '.png'), await H.screenshot(page));
    const key = (name, code, vk) => page.key(name, code, vk);
    // Enter as a keyboard gives it: with its character, which is what submits a form.
    const enter = async () => {
      await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, text: '\r' });
      await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    };
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
    };
    const conversation = async id => (await ai()).workspace.conversations.find(c => c.id === id) || null;
    const rowIds = () => page.evaluate('[...document.querySelectorAll(\'[data-role="conversation-list"] > li\')].map(li => li.getAttribute("data-id"))');
    const rowOf = id => '[data-role="conversation-list"] li[data-id="' + id + '"] [data-role="select"]';
    const menu = async entry => {
      await page.click('[data-role="conversation-menu-button"]');
      await shown('[data-role="conversation-menu"]');
      if (entry) await page.click('[data-role="conversation-menu"] [data-role="' + entry + '"]');
    };
    // The page fits its window: nothing scrolls but the transcript, and the composer is wholly on the screen.
    const fits = () => page.evaluate(`(() => {
      const c = document.querySelector('[data-role="composer"]').getBoundingClientRect();
      return { page: document.documentElement.scrollHeight <= innerHeight && document.documentElement.scrollWidth <= innerWidth, composer: c.top >= 0 && c.bottom <= innerHeight && c.left >= 0 && c.right <= innerWidth };
    })()`);

    // ---- empty: a conversation that has not begun
    let reply = await command({ type: 'ai_new_conversation', project_id: null });
    check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
    const id = (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000, STATE_MS)).workspace.active_id;
    await shown('[data-role="wordmark"]');
    check(await text('[data-role="wordmark"]') === '나루', 'Wordmark: ' + await text('[data-role="wordmark"]'));
    check(await visible('[data-role="title"]') === 0 && await visible('[data-role="conversation-menu-button"]') === 0 && await visible('[data-role="send-to-panel"]') === 0
      && await visible('[data-role="provider"]') === 0, 'An empty conversation shows something of the header');
    check(!(await page.evaluate('document.body.innerText')).includes('대화를 시작해 보세요'), 'The old hint of the empty conversation is still on the page');
    let layout = await fits();
    check(layout.page && layout.composer, 'The empty screen does not fit the window: ' + JSON.stringify(layout));
    check(await page.evaluate('document.querySelector(' + q(rowOf(id)) + ').getAttribute("aria-current")') === 'true', 'The new conversation is not the selected row');
    await shot('01-empty');
    report.checks.emptyScreen = true;

    // ---- header: appears with the first answer
    await say(FIRST);
    await until('Run finished', async () => { const s = await session(); return s && s.status === 'idle' && s.last_row_id !== null ? s : null; }, 60_000, STATE_MS);
    await shown('[data-role="title"]');
    check(await visible('[data-role="wordmark"]') === 0, 'The wordmark stays over a conversation that has begun');
    const named = (await conversation(id)).title;
    check(named && await text('[data-role="title"]') === named, 'Title of the header: ' + await text('[data-role="title"]') + ' / ' + named);
    check(await visible('[data-role="conversation-menu-button"]') === 1 && await visible('[data-role="send-to-panel"]') === 1, 'The menu button or the side panel button is missing');
    await shot('02-started');
    report.checks.headerAppears = true;

    // ---- rename in place: Enter saves
    await page.click('[data-role="title"]');
    await until('Rename field', async () => await focused() === 'title-input', 5_000, 100);
    check(await page.evaluate('document.querySelector(\'[data-role="title-input"]\').value') === named, 'The field does not start with the name');
    check(await visible('[data-role="title"]') === 0, 'The title shows next to its field');
    await page.typeInto('[data-role="title-input"]', NAME_ENTER);
    await shot('03-rename');
    await enter();
    await until('Renamed with Enter', async () => (await conversation(id)).title === NAME_ENTER, 10_000, STATE_MS);
    await shown('[data-role="title-input"]', 0);
    check(await text('[data-role="title"]') === NAME_ENTER && await focused() === 'title', 'After Enter: ' + await text('[data-role="title"]') + ' / focus ' + await focused());
    await until('Row renamed', async () => await text(rowOf(id)) === NAME_ENTER, 5_000, 150);
    // Escape drops what was typed
    await page.click('[data-role="title"]');
    await until('Rename field', async () => await focused() === 'title-input', 5_000, 100);
    await page.typeInto('[data-role="title-input"]', '버릴 이름');
    await key('Escape', 'Escape', 27);
    await shown('[data-role="title-input"]', 0);
    await delay(900);
    check((await conversation(id)).title === NAME_ENTER && await text('[data-role="title"]') === NAME_ENTER, 'Escape renamed the conversation: ' + (await conversation(id)).title);
    // leaving the field saves
    await page.click('[data-role="title"]');
    await until('Rename field', async () => await focused() === 'title-input', 5_000, 100);
    await page.typeInto('[data-role="title-input"]', NAME_BLUR);
    await page.click('[data-role="scroller"]');
    await until('Renamed by leaving the field', async () => (await conversation(id)).title === NAME_BLUR, 10_000, STATE_MS);
    await shown('[data-role="title-input"]', 0);
    report.checks.renameInPlace = true;

    // ---- "…" menu by keyboard: arrows, the submenu, Escape one level at a time
    await page.click('[data-role="conversation-menu-button"]');
    await shown('[data-role="conversation-menu"]');
    const entries = await page.evaluate('[...document.querySelectorAll(\'[data-role="conversation-menu"] > .ui-menu-cell > [role^="menuitem"]\')].map(e => e.getAttribute("data-role") + ":" + e.innerText.trim() + ":" + (e.getAttribute("aria-disabled") || "false"))');
    check(JSON.stringify(entries) === JSON.stringify(['rename:이름 바꾸기:false', 'assign:프로젝트로 옮기기:false', 'archive:보관:false', 'delete:삭제:false']), 'Entries of the menu: ' + JSON.stringify(entries));
    check(await focused() === 'rename|rename', 'Focus of the opened menu: ' + await focused());
    await key('ArrowDown', 'ArrowDown', 40);
    check(await focused() === 'assign|assign', 'After ArrowDown: ' + await focused());
    await key('ArrowRight', 'ArrowRight', 39);
    await shown('[data-role="assign-menu"]');
    check(await focused() === 'assign-option||true', 'Focus of the submenu (the project of now, "프로젝트 없음"): ' + await focused());
    await shot('04-menu-keyboard');
    await key('Escape', 'Escape', 27);
    await shown('[data-role="assign-menu"]', 0);
    check(await visible('[data-role="conversation-menu"]') === 1 && await focused() === 'assign|assign', 'Escape in the submenu: ' + await focused());
    await key('Escape', 'Escape', 27);
    await shown('[data-role="conversation-menu"]', 0);
    check(await focused() === 'conversation-menu-button', 'Focus after the menu closed: ' + await focused());
    // Enter on "이름 바꾸기" opens the field; Escape closes it
    await key('ArrowDown', 'ArrowDown', 40);
    await shown('[data-role="conversation-menu"]');
    await enter();
    await until('Rename field from the menu', async () => await focused() === 'title-input', 5_000, 100);
    await key('Escape', 'Escape', 27);
    await shown('[data-role="title-input"]', 0);
    report.checks.menuKeyboard = true;

    // ---- 프로젝트로 옮기기
    reply = await command({ type: 'ai_create_project', name: PROJECT, instructions: '' });
    check(reply.ok, 'Project: ' + JSON.stringify(reply));
    const project_ = (await until('Project', async () => (await ai()).workspace.projects.find(p => p.name === PROJECT), 10_000, STATE_MS));
    await until('Project in the menu', async () => await page.evaluate('!!document.querySelector(\'[data-role="assign-option"][data-id="' + project_.id + '"]\')'), 5_000, 150);
    await menu('assign');
    await shown('[data-role="assign-menu"]');
    await page.click('[data-role="assign-option"][data-id="' + project_.id + '"]');
    await until('Moved to the project', async () => (await conversation(id)).project_id === project_.id, 10_000, STATE_MS);
    await shown('[data-role="conversation-menu"]', 0);
    await until('Project button of the composer', async () => (await text('[data-role="project-button"]') || '').includes(PROJECT), 5_000, 150);
    report.checks.assignProject = true;

    // Archiving removes the open conversation. Its row in the archive can restore it in place.
    await menu('archive');
    await until('Archived', async () => { const s = await ai(); const c = s.workspace.conversations.find(x => x.id === id); return c && c.archived === true && s.workspace.active_id === null; }, 10_000, STATE_MS);
    await shown('[data-role="wordmark"]');
    check(await visible('[data-role="title"]') === 0 && await visible('[data-role="conversation-menu-button"]') === 0, 'The header of the archived conversation stays');
    await until('Row gone from the list', async () => !(await rowIds()).includes(id), 5_000, 150);
    await page.click('[data-role="list-filter"]');
    await shown('[data-role="list-filter-menu"]');
    await page.click('[data-role="list-view-option"][data-value="archived"]');
    await until('Row in the archive', async () => (await rowIds()).includes(id) && await text('[data-role="list-title"]') === '보관함', 5_000, 150);
    await shot('05-archived-list');
    await page.click('[data-role="conversation-list"] li[data-id="' + id + '"] [data-role="restore-archived-chat"]');
    await until('Archive empty', async () => (await rowIds()).length === 0 && await text('[data-role="list-status"]') === '보관된 대화가 없습니다.', 10_000, 150);
    await page.click('[data-role="list-filter"]');
    await shown('[data-role="list-filter-menu"]');
    await page.click('[data-role="list-view-option"][data-value="normal"]');
    await until('Row back', async () => (await rowIds()).includes(id) && await text('[data-role="list-title"]') === '대화', 5_000, 150);
    await page.click(rowOf(id));
    await until('On the screen again', async () => (await ai()).workspace.active_id === id, 10_000, STATE_MS);
    await shown('[data-role="title"]');
    check(await visible('[data-role="archived-badge"]') === 0, 'The mark of an archived conversation shows');
    report.checks.archive = true;

    // ---- the project filter, and 새 대화 in the project of the filter
    await page.click('[data-role="list-filter"]');
    await shown('[data-role="list-filter-menu"]');
    await page.click('[data-role="list-filter-menu"] [data-role="list-project"]');
    await shown('[data-role="list-project-menu"]');
    await page.click('[data-role="list-project-option"][data-id="' + project_.id + '"]');
    await until('Filtered by the project', async () => await text('[data-role="list-title"]') === '대화 · ' + PROJECT && JSON.stringify(await rowIds()) === JSON.stringify([id]), 5_000, 150);
    await page.click('[data-role="new-conversation"]');
    const second = await until('New conversation in the project', async () => { const s = await ai(); return s.workspace.active_id !== id && s.workspace.project_id === project_.id ? s.workspace.active_id : null; }, 10_000, STATE_MS);
    await shown('[data-role="wordmark"]');
    check(await visible('[data-role="title"]') === 0, 'The header of the conversation before stays over the new one');
    await page.click(rowOf(id));
    await until('First conversation again', async () => (await ai()).workspace.active_id === id, 10_000, STATE_MS);
    await shown('[data-role="title"]');
    await page.click('[data-role="list-filter"]');
    await shown('[data-role="list-filter-menu"]');
    await page.click('[data-role="list-filter-menu"] [data-role="list-project"]');
    await shown('[data-role="list-project-menu"]');
    await page.click('[data-role="list-project-option"][data-id=""]');
    await until('All projects', async () => await text('[data-role="list-title"]') === '대화', 5_000, 150);
    report.checks.listFilter = true;

    // ---- the search field: folded away, unfolded by its button, folded again (which ends the search)
    check(await visible('[data-role="search"]') === 0, 'The search field shows before its button is pressed');
    await page.click('[data-role="search-toggle"]');
    await until('Search field', async () => await focused() === 'search', 5_000, 100);
    await page.typeInto('[data-role="search"]', SEARCH_WORD);
    await until('Search answered', async () => (await ai()).workspace.query === SEARCH_WORD, 10_000, STATE_MS);
    await until('No rows', async () => (await rowIds()).length === 0 && await text('[data-role="list-status"]') === '검색에 일치하는 대화가 없습니다.', 5_000, 150);
    await key('Escape', 'Escape', 27);
    await until('Search ended with Escape', async () => (await ai()).workspace.query === '' && await visible('[data-role="search"]') === 0, 10_000, STATE_MS);
    await until('Rows back', async () => (await rowIds()).includes(id) && (await rowIds()).includes(second), 5_000, 150);
    await shown('[data-role="title"]');
    report.checks.searchFold = true;

    // ---- the sidebar folded away: remembered over a reload
    const reload = async () => {
      await page.evaluate('location.reload(); null');
      await delay(300);
      await until('Page again', () => page.evaluate('document.readyState === "complete" && !!document.querySelector(\'[data-role="shell"][data-state]:not([data-state="loading"])\')'), 20_000, 200);
      await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    };
    await page.click('[data-role="sidebar-collapse"]');
    await shown('[data-role="sidebar"]', 0);
    check(await visible('[data-role="sidebar-open"]') === 1 && await focused() === 'sidebar-open', 'The button that brings the sidebar back: ' + await focused());
    check(await page.evaluate('localStorage.getItem("naru.sidebar")') === 'collapsed', 'The choice was not stored');
    await shot('06-collapsed');
    await reload();
    check(await visible('[data-role="sidebar"]') === 0 && await visible('[data-role="sidebar-open"]') === 1, 'The folded sidebar came back with the reload');
    await shown('[data-role="title"]');
    await page.click('[data-role="sidebar-open"]');
    await shown('[data-role="sidebar"]');
    check(await visible('[data-role="sidebar-open"]') === 0 && await page.evaluate('localStorage.getItem("naru.sidebar")') === 'open', 'After the sidebar came back');
    await reload();
    check(await visible('[data-role="sidebar"]') === 1, 'The sidebar is folded away after the reload');
    report.checks.foldRemembered = true;

    // ---- narrow window
    await page.send('Emulation.setDeviceMetricsOverride', { width: 700, height: 800, deviceScaleFactor: 1, mobile: false });
    await shown('[data-role="sidebar"]', 0);
    await shown('[data-role="sidebar-open"]');
    layout = await fits();
    check(layout.page && layout.composer, 'The narrow window scrolls or cuts the composer: ' + JSON.stringify(layout));
    await shot('07-narrow');
    await page.click('[data-role="sidebar-open"]');
    await shown('[data-role="sidebar"]');
    const over = await page.evaluate(`(() => {
      const s = document.querySelector('[data-role="sidebar"]').getBoundingClientRect(), c = document.querySelector('[data-role="chat"]').getBoundingClientRect();
      const veil = document.querySelector('[data-role="sidebar-scrim"]').getBoundingClientRect();
      return { over: s.left === 0 && c.left === 0 && c.width === innerWidth && s.height === innerHeight, veil: veil.width === innerWidth && veil.height === innerHeight, inert: document.querySelector('[data-role="chat"]').inert };
    })()`);
    check(over.over && over.veil && over.inert, 'The sidebar of the narrow window does not lie over the content: ' + JSON.stringify(over));
    check(await focused() === 'new-conversation', 'Focus in the opened sidebar: ' + await focused());
    await shot('08-narrow-sidebar');
    await key('Escape', 'Escape', 27);
    await shown('[data-role="sidebar"]', 0);
    check(await focused() === 'sidebar-open', 'Focus after Escape: ' + await focused());
    // a choice closes it
    await page.click('[data-role="sidebar-open"]');
    await shown('[data-role="sidebar"]');
    await page.click(rowOf(second));
    await until('Second conversation', async () => (await ai()).workspace.active_id === second, 10_000, STATE_MS);
    await shown('[data-role="sidebar"]', 0);
    await page.click('[data-role="sidebar-open"]');
    await shown('[data-role="sidebar"]');
    await page.click(rowOf(id));
    await until('First conversation', async () => (await ai()).workspace.active_id === id, 10_000, STATE_MS);
    await shown('[data-role="sidebar"]', 0);
    layout = await fits();
    check(layout.page && layout.composer, 'The narrow window after the sidebar closed: ' + JSON.stringify(layout));
    check(await page.evaluate('localStorage.getItem("naru.sidebar")') === 'open', 'The narrow window changed what is remembered');
    await page.send('Emulation.clearDeviceMetricsOverride');
    await shown('[data-role="sidebar"]');
    report.checks.narrowWindow = true;

    // ---- 옆 패널로 보내기 opens the side panel on this conversation
    const targets = async prefix => (await H.listTargets(port)).filter(t => t.type === 'page' && t.url.startsWith(prefix)).length;
    await page.click('[data-role="send-to-panel"]');
    let panelNote = '';
    try {
      await until('Side panel', async () => await targets(PAGE('sidepanel')) === 1, 10_000, 200);
    } catch (error) {
      panelNote = await text('[data-role="frame-message"]') || 'no message on the page';
    }
    check(panelNote === '', 'The side panel did not open: ' + panelNote);
    const panel = (await H.attach(port, t => t.url.startsWith(PAGE('sidepanel')), 'Side panel')).cdp;
    open.push(panel);
    // The switcher of the panel is a button that shows the title of the conversation on the screen.
    const panelTitle = (await conversation(id)).title;
    await until('Side panel on this conversation',() => panel.evaluate('(() => { const s = document.querySelector(\'[data-role="switcher"]\'); return !!s && s.textContent.trim() === ' + q(panelTitle) + '; })()'), 15_000, 200);
    check(await visible('[data-role="frame-message"]') === 0, 'A message of failure shows although the panel opened');
    report.checks.sidePanel = true;
    // 닫기 of the panel header closes the panel (window.close() of the panel page).
    await panel.click('[data-role="close-panel"]');
    let panelClosed = true;
    try { await until('Side panel closed', async () => await targets(PAGE('sidepanel')) === 0, 5_000, 200); } catch { panelClosed = false; }
    check(panelClosed, 'The close button of the panel did not close it');
    report.checks.panelClose = true;
    // The panel takes its width from the page: from here on the page is given a wide screen again.
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1100, height: 800, deviceScaleFactor: 1, mobile: false });
    await shown('[data-role="sidebar"]');

    // ---- 삭제 asks first: Escape answers "취소", the button deletes
    await menu('delete');
    await shown('[data-role="confirm"]');
    check(await text('[data-role="confirm-text"]') === '이 대화와 모든 메시지를 삭제할까요?' && await focused() === 'confirm-no', 'The question: ' + await text('[data-role="confirm-text"]') + ' / focus ' + await focused());
    await shot('09-delete-question');
    await key('Escape', 'Escape', 27);
    await shown('[data-role="confirm"]', 0);
    await delay(900);
    check(await conversation(id) !== null, 'Escape deleted the conversation');
    await menu('delete');
    await shown('[data-role="confirm"]');
    await page.click('[data-role="confirm-yes"]');
    await until('Deleted', async () => await conversation(id) === null, 10_000, STATE_MS);
    await shown('[data-role="confirm"]', 0);
    await until('Row gone', async () => !(await rowIds()).includes(id), 5_000, 150);
    report.checks.deleteAsksFirst = true;

    // ---- 설정 of the sidebar opens its page in a tab (the last step: that tab comes to the front)
    await page.click('[data-role="open-settings-top"]');
    await until('Settings tab', async () => await targets(PAGE('settings')) === 1, 10_000, 200);
    report.checks.settingsRow = true;
  } finally {
    for (const cdp of open) cdp.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
  const lines = hostLog(profile);
  check(lines.length && /clean shutdown/.test(lines[lines.length - 1]), 'naru-host.log does not end with "clean shutdown": ' + lines.slice(-3).join(' | '));
}

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, notes: [] };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'u3-live-'));
  report.profile = profile;
  try {
    await drive(project, profile, report);
    report.status = 'passed';
  } catch (error) {
    report.failure = error instanceof CheckFailure ? error.message : 'Failed: ' + (error && error.stack || error);
    const log = path.join(profile, 'naru-host.log');
    if (fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-15);
  } finally {
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^u3-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('A test folder could not be removed: ' + profile);
    }
  }
  return report;
}

if (require.main === module) {
  (async () => {
    check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
    const project = fs.realpathSync(path.resolve(__dirname, '..'));
    const dir = path.join(project, 'cef-host', 'u3-evidence');
    fs.mkdirSync(dir, { recursive: true });
    const report = await run(project, process.argv.includes('--keep'));
    const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
    fs.writeFileSync(file, JSON.stringify(report, null, 2));
    console.log((report.status === 'passed' ? 'PASSED ' : 'FAILED ') + 'frame: ' + Object.keys(report.checks).join(', ')
      + (report.failure ? '\n' + report.failure : '') + '\n-> ' + path.relative(project, file));
    process.exit(report.status === 'passed' ? 0 : 1);
  })().catch(error => {
    console.log('FAILED ' + (error instanceof CheckFailure ? error.message : error && error.stack || error));
    process.exit(1);
  });
}
