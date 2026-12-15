'use strict';

// The screens of the built-in extension, captured as a fixed, numbered list for the UI overhaul
// (docs/CEF_UI_OVERHAUL.md, 8.1). Every stage of the overhaul runs this again; the page it
// builds puts the "before" picture, the picture of the latest stage and (where there is one)
// the Aside reference next to each other, so the user can answer by number.
//
// The debug bundle is driven over its debug port with the scripted model (NARU_TEST_RT_FIXTURE):
// no account, no network. Pictures are CDP captures with an emulated screen size and colour
// scheme, so no window is brought to the front and no real input is made.
//
//   node tests/cef-ui-gallery.cjs --stage <name> [--only a,b] [--keep]
//   node tests/cef-ui-gallery.cjs --index            only rebuild the page
//
// --stage  folder below cef-host/ui-evidence/ (the first run is "before")
// --only   launches to run: main, edit, approval, question, confirm, running, error, chips, kit, legacy
// Pictures: cef-host/ui-evidence/<stage>/NN-name-light.png and -dark.png (not tracked).
// Page: cef-host/ui-evidence/index.html (not tracked; it points at evidence/aside-ui/ in place).
const fs = require('node:fs');
const path = require('node:path');
const zlib = require('node:zlib');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const q = JSON.stringify;
const screenUrl = name => A.CONVERSATION.replace('conversation.html', name);
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_PICK_FOLDER'];
const WIDE = { width: 1280, height: 860 };
const PANEL = { width: 400, height: 860 };
const NARROW = { width: 720, height: 860 };
// The user's display runs at 150 %: pictures are taken at that density.
const SCALE = 1.5;

// number, name, what it shows, Aside reference (a file of evidence/aside-ui) or null.
// Numbers never change: a new screen gets the next free number.
const SCREENS = [
  ['01', 'newtab', '새 탭', null],
  ['02', 'chat-empty', '새 대화(빈 화면)', '01-new-chat.png'],
  ['03', 'chat-answer', '답이 끝난 대화(과정 접힘)', '10-run-final.png'],
  ['04', 'chat-process-open', '과정과 도구 줄을 편 대화', '10-run-13.png'],
  ['05', 'chat-diff', '파일 고치기(diff)', '10-run-final-crop.png'],
  ['06', 'chat-approval', '승인 카드', '10-run-30-approval-crop.png'],
  ['07', 'chat-question', '질문 카드', null],
  ['08', 'chat-confirm', '최종 확인 카드', null],
  ['09', 'chat-running', '답하는 중 + 대기 목록', '10-run-04.png'],
  ['10', 'chat-error', '오류로 끝난 실행', null],
  ['11', 'chat-chips', '입력창의 첨부 칩', null],
  ['12', 'chat-perm-menu', '권한 메뉴', '08-menu-permission-crop.png'],
  ['13', 'chat-add-menu', '추가(+) 메뉴', '07-menu-composer-options-crop.png'],
  ['14', 'sidepanel', '옆 패널', '06-side-panel-crop.png'],
  ['15', 'settings', '설정(전체)', null],
  ['16', 'tasks', '작업', null],
  ['17', 'routines', '루틴', null],
  ['18', 'chat-narrow', '좁은 창의 대화', null],
  ['19', 'chat-attached', '첨부를 보낸 대화', null],
  ['20', 'ui-kit', '부품 견본', null],
  ['21', 'ui-kit-menu', '부품 견본: 열린 메뉴', null],
  ['22', 'chat-model-menu', '모델 메뉴', '04-menu-model-crop.png'],
  ['23', 'chat-project-menu', '프로젝트 메뉴', '03-menu-project-crop.png'],
  ['24', 'chat-confirm-menu', '확인 방식 메뉴', '02-menu-confirmation.png'],
  ['25', 'chat-legacy', '옛 실행 구조의 입력창(스위치 없음)', null],
  ['26', 'sidepanel-add-menu', '옆 패널의 추가(+) 메뉴와 권한 하위 메뉴', null],
  ['27', 'chat-narrow-composer', '좁은 창의 입력창(쪽을 끝까지 내림)', null],
  ['28', 'chat-connect-notice', '계정 연결 안내와 알림 줄(시험에서 손으로 보이게 함)', null],
  ['29', 'chat-head-menu', '머리줄의 … 메뉴와 프로젝트 하위 메뉴', '10-run-final.png'],
  ['30', 'chat-rename', '제목을 그 자리에서 고치기', null],
  ['31', 'chat-list-filter', '사이드바의 거르기 메뉴', null],
  ['32', 'chat-search', '사이드바의 검색 칸을 편 화면', null],
  ['33', 'chat-sidebar-collapsed', '사이드바를 접은 화면', null],
  ['34', 'chat-narrow-sidebar', '좁은 창: 내용 위에 연 사이드바', null],
  ['35', 'chat-legacy-frame', '옛 실행 구조의 대화: 머리줄의 고르기 상자와 … 메뉴', null],
  ['36', 'chat-delete-confirm', '삭제 전에 묻는 줄', null],
  ['37', 'chat-long-title', '긴 제목: 머리줄과 목록에서 줄어든 모습', null],
  ['38', 'sidepanel-switcher-menu', '옆 패널: 대화 고르기 메뉴(맨 아래 설정)', null],
  ['39', 'settings-accounts', '설정: 계정·모델 절', null],
  ['40', 'settings-mcp', '설정: MCP 서버 절', null],
  ['41', 'settings-narrow', '설정: 좁은 창(절 목록이 위의 한 줄)', null],
];

// `env.NARU_AGENT_RT === null`: the old runtime (no switch).
function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const full = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo', NARU_AGENT_RT: '1', ...env };
  for (const name of ENV_NAMES) if ((!(name in env) && name !== 'NARU_AGENT_RT') || env[name] === null) delete full[name];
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

// ---- pictures ------------------------------------------------------------------------

function crcChunk(type, data) {
  const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
  const head = Buffer.alloc(4); head.writeUInt32BE(data.length);
  const tail = Buffer.alloc(4); tail.writeUInt32BE(zlib.crc32(body) >>> 0);
  return Buffer.concat([head, body, tail]);
}
// A PNG of two colour bands (something to see in a thumbnail).
function bandsPng(width, height, top, bottom) {
  const row = colour => Buffer.concat([Buffer.from([0]), Buffer.concat(Array.from({ length: width }, () => Buffer.from(colour)))]);
  const raw = Buffer.concat(Array.from({ length: height }, (_, y) => row(y < height / 2 ? top : bottom)));
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0); header.writeUInt32BE(height, 4); header[8] = 8; header[9] = 2;
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), crcChunk('IHDR', header),
    crcChunk('IDAT', zlib.deflateSync(raw)), crcChunk('IEND', Buffer.alloc(0))]);
}

async function png(cdp, params) {
  const capture = () => cdp.send('Page.captureScreenshot', { format: 'png', ...params }, 20_000);
  let image;
  try { image = await capture(); } catch (error) {
    if (!/CDP timeout/.test(String(error && error.message))) throw error;
    image = await capture();
  }
  return Buffer.from(image.data, 'base64');
}

// One screen in both colour schemes. `full` grows the emulated screen to what the page scrolls.
// `prepare` runs once the screen has its size (a scroll position, for one).
async function capture(ctx, cdp, name, { size = WIDE, full = false, prepare = null } = {}) {
  const screen = SCREENS.find(item => item[1] === name);
  check(screen, 'Unknown screen: ' + name);
  const metrics = extra => cdp.send('Emulation.setDeviceMetricsOverride', { ...size, deviceScaleFactor: SCALE, mobile: false, ...extra });
  await metrics({});
  if (prepare) { await delay(200); await prepare(); }
  for (const theme of ['light', 'dark']) {
    await cdp.send('Emulation.setEmulatedMedia', { features: theme === 'dark' ? [{ name: 'prefers-color-scheme', value: 'dark' }] : [] });
    await delay(350);
    if (full) {
      const height = await cdp.evaluate(`(() => {
        const inner = [...document.querySelectorAll('*')].filter(e => e.scrollHeight > e.clientHeight + 4 && /(auto|scroll)/.test(getComputedStyle(e).overflowY))
          .map(e => e.scrollHeight - e.clientHeight);
        return Math.max(document.documentElement.scrollHeight, innerHeight + Math.max(0, ...inner));
      })()`);
      await metrics({ height: Math.min(Math.max(size.height, Math.ceil(height) + 24), 9000) });
      await delay(350);
    }
    const file = path.join(ctx.dir, screen[0] + '-' + name + '-' + theme + '.png');
    fs.writeFileSync(file, await png(cdp, {}));
    ctx.made.push(path.basename(file));
    if (full) await metrics({});
  }
  await cdp.send('Emulation.setEmulatedMedia', { features: [] });
}

// ---- one run of the app --------------------------------------------------------------

async function withApp(ctx, env, body) {
  const port = await A.reservePort();
  const record = startApp(ctx.project, env.NARU_AGENT_RT === null ? ctx.legacyProfile : ctx.profile, port, env);
  const open = [];
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    const attach = async (wanted, label) => {
      const { cdp } = await H.attach(port, wanted, label, 30_000);
      open.push(cdp);
      await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
      return cdp;
    };
    // An extension screen in a tab of its own.
    const tab = async file => {
      await H.openTab(port, screenUrl(file));
      return attach(item => item.url.startsWith(screenUrl(file)), file);
    };
    const conv = await tab('conversation.html');
    const ai = async () => (await A.stateOf(conv)).ai;
    const ready = await until('Scripted provider', async () => { const s = await ai(); return s.workspace && s.provider && s.model ? s : null; }, 30_000);
    const SEND = { type: 'ai_send', provider: ready.provider, model: ready.model };
    const command = body_ => A.commandOf(conv, body_);
    const session = async () => (await ai()).session || null;
    const visible = (selector, cdp = conv) => cdp.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const fresh = async () => {
      const reply = await command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + q(reply));
      return (await until('New session', async () => { const s = await ai(); return s.session && s.session.last_row_id === null ? s : null; }, 10_000)).workspace.active_id;
    };
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000);
      await conv.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000);
      await conv.click('[data-role="send"]');
    };
    const waiting = kind => until('Session waits (' + kind + ')', async () => {
      const s = await session();
      return s && s.status === 'suspended' && s.suspension && s.suspension.kind === kind ? s : null;
    }, 30_000, 100);
    const idle = (after = null) => until('Run finished', async () => {
      const s = await session();
      return s && s.status === 'idle' && !s.suspension && s.last_row_id !== null && s.last_row_id !== after ? s : null;
    }, 90_000, 200);
    // Opens every toggle of this kind that is laid out and closed (DOM clicks, no pointer).
    const openAll = (selector, cdp = conv) => cdp.evaluate('(() => { let n = 0; for (const t of document.querySelectorAll(' + q(selector)
      + ')) if (t.getClientRects().length > 0 && t.getAttribute("aria-expanded") !== "true") { t.click(); n += 1; } return n; })()');
    // A menu of the composer: opened, pictured, closed again. `sub`: [entry, panel] of a submenu to open first.
    const menu = async (button, panel, name, { sub = null, cdp = conv, size = WIDE } = {}) => {
      await until(button, async () => await visible(button + ':not([disabled])', cdp) === 1, 10_000);
      await cdp.click(button);
      await until(panel, async () => await visible(panel, cdp) === 1, 5_000);
      if (sub) {
        await cdp.click(sub[0]);
        await until(sub[1], async () => await visible(sub[1], cdp) === 1, 5_000);
      }
      await delay(250);
      await capture(ctx, cdp, name, { size });
      // Escape closes one level at a time.
      for (let i = 0; i < 3 && await visible(panel, cdp) !== 0; i += 1) { await cdp.key('Escape', 'Escape', 27); await delay(200); }
      await until(panel + ' closed', async () => await visible(panel, cdp) === 0, 5_000);
    };
    return await body({ port, conv, tab, attach, ai, command, session, visible, fresh, say, waiting, idle, openAll, menu, SEND });
  } finally {
    for (const cdp of open) cdp.close();
    const clean = await stopApp(record);
    if (!clean) ctx.notes.push('The app did not exit normally after: ' + (env.NARU_TEST_RT_FIXTURE || ''));
  }
}

const sessionDir = (profile, id) => {
  const root = path.join(profile, 'naru', 'ai', 'sessions');
  const name = fs.readdirSync(root).find(entry => entry.endsWith('_' + id));
  check(name, 'No session folder for ' + id);
  return path.join(root, name);
};

// ---- the launches --------------------------------------------------------------------

const LAUNCHES = {
  // New tab, the empty conversation, the two menus, a whole run, the side panel and the other pages.
  async main(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'tools' }, async app => {
      // The start tab of the host is gone by now (a tab opened right after the start takes its
      // place, as a restored tab would): the same page in a tab of its own.
      const start = await app.tab('newtab.html');
      await until('New tab drawn', async () => await start.evaluate('document.body && document.body.innerText.length > 0'), 15_000);
      await capture(ctx, start, 'newtab');

      await app.fresh();
      await until('Composer', async () => await app.visible('[data-role="prompt"]:not([disabled])') === 1, 15_000);
      await capture(ctx, app.conv, 'chat-empty');
      // The "+" menu, and the same menu with its permission submenu open (the old permission button is gone).
      await app.menu('[data-role="attach-add"]', '[data-role="attach-add-menu"]', 'chat-add-menu');
      await app.menu('[data-role="attach-add"]', '[data-role="attach-add-menu"]', 'chat-perm-menu', { sub: ['[data-role="perm-button"]', '[data-role="perm-menu"]'] });
      await app.menu('[data-role="perm-final-button"]', '[data-role="perm-final-menu"]', 'chat-confirm-menu');
      await app.menu('[data-role="model-button"]', '[data-role="model-menu"]', 'chat-model-menu');
      // The notice of an account that is not connected and a line of the notes. The scripted provider is always
      // connected and nothing is refused here, so the two are shown by hand for the picture (their own text and
      // buttons, as the page made them) and hidden again.
      const forced = on => app.conv.evaluate('(() => { const hint = document.querySelector(\'[data-role="connect-hint"]\'), note = document.querySelector(\'[data-role="composer-note"]\'); hint.hidden = !' + on
        + '; note.hidden = !' + on + '; note.textContent = ' + on + ' ? "메시지는 256,000자까지 보낼 수 있습니다." : ""; return !hint.hidden; })()');
      check(await forced(true) === true, 'The connect notice could not be shown');
      await capture(ctx, app.conv, 'chat-connect-notice');
      await forced(false);
      // Two projects, the conversation in the first one: the project menu has something to show.
      const made = [];
      for (const name of ['분기 보고서', '여행 준비']) {
        const reply = await app.command({ type: 'ai_create_project', name, instructions: '' });
        check(reply.ok, 'Project: ' + q(reply));
        made.push((await app.ai()).workspace.projects.find(p => p.name === name));
      }
      // The project is chosen the way a user does it: the button of the tool row, then an entry of its menu.
      const pickProject = async id => {
        await until('Project button', async () => await app.visible('[data-role="project-button"]:not([disabled])') === 1, 10_000);
        await app.conv.click('[data-role="project-button"]');
        await until('Project menu', async () => await app.visible('[data-role="project-menu"]') === 1, 5_000);
        await app.conv.click('[data-role="project-menu"] [data-role="project-option"][data-id="' + id + '"]');
        await until('Project of the conversation', async () => ((await app.ai()).workspace.project_id || '') === id, 5_000);
        await until('Project menu closed', async () => await app.visible('[data-role="project-menu"]') === 0, 5_000);
      };
      await pickProject(made[0].id);
      await until('Project button', async () => await app.conv.evaluate('(() => { const b = document.querySelector(\'[data-role="project-button"]\'); return !!b && /분기 보고서/.test(b.innerText); })()'), 5_000);
      await app.menu('[data-role="project-button"]', '[data-role="project-menu"]', 'chat-project-menu');
      // Back to no project, so the screens that follow show what the "before" pictures show.
      await pickProject('');

      await app.say('노트 작업을 해 주세요');
      await app.idle();
      await delay(400);
      await capture(ctx, app.conv, 'chat-answer');

      // ---- the frame of a started conversation (U3): the header and the sidebar ----
      const shown = (selector, count = 1) => until(selector, async () => await app.visible(selector) === count, 5_000);
      // The "…" menu with its project submenu.
      await app.menu('[data-role="conversation-menu-button"]', '[data-role="conversation-menu"]', 'chat-head-menu',
        { sub: ['[data-role="conversation-menu"] [data-role="assign"]', '[data-role="assign-menu"]'] });
      // The title, renamed where it stands (Escape leaves the name as it is).
      await app.conv.click('[data-role="title"]');
      await shown('[data-role="title-input"]');
      await delay(200);
      await capture(ctx, app.conv, 'chat-rename');
      await app.conv.key('Escape', 'Escape', 27);
      await shown('[data-role="title-input"]', 0);
      // "삭제" asks first; the answer here is "취소".
      await app.conv.click('[data-role="conversation-menu-button"]');
      await shown('[data-role="conversation-menu"]');
      await app.conv.click('[data-role="conversation-menu"] [data-role="delete"]');
      await shown('[data-role="confirm"]');
      await delay(200);
      await capture(ctx, app.conv, 'chat-delete-confirm');
      await app.conv.click('[data-role="confirm-no"]');
      await shown('[data-role="confirm"]', 0);
      // The filter menu of the list with its project submenu.
      await app.menu('[data-role="list-filter"]', '[data-role="list-filter-menu"]', 'chat-list-filter',
        { sub: ['[data-role="list-filter-menu"] [data-role="list-project"]', '[data-role="list-project-menu"]'] });
      // The search field, unfolded and searching; its button folds it away again and ends the search.
      await app.conv.click('[data-role="search-toggle"]');
      await shown('[data-role="search"]');
      await app.conv.typeInto('[data-role="search"]', '노트');
      await until('Search answered', async () => (await app.ai()).workspace.query === '노트', 10_000);
      await delay(300);
      await capture(ctx, app.conv, 'chat-search');
      await app.conv.click('[data-role="search-toggle"]');
      await until('Search ended', async () => (await app.ai()).workspace.query === '' && await app.visible('[data-role="search"]') === 0, 10_000);
      // The sidebar folded away, and brought back with the button of the header.
      await app.conv.click('[data-role="sidebar-collapse"]');
      await shown('[data-role="sidebar"]', 0);
      await delay(200);
      await capture(ctx, app.conv, 'chat-sidebar-collapsed');
      await app.conv.click('[data-role="sidebar-open"]');
      await shown('[data-role="sidebar"]');

      // The narrow window: the page does not scroll (the composer stays in the window), the sidebar is hidden
      // and opens over the content. The pointer rests over the transcript, so no button is drawn as hovered.
      const park = () => app.conv.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 560, y: 420 });
      await park();
      await capture(ctx, app.conv, 'chat-narrow', { size: NARROW });
      const scrollPage = y => app.conv.evaluate('(() => { const e = document.scrollingElement; e.scrollTop = ' + y + ' < 0 ? e.scrollHeight : ' + y + '; return e.scrollTop; })()');
      await capture(ctx, app.conv, 'chat-narrow-composer', { size: NARROW, prepare: () => scrollPage(-1) });
      await scrollPage(0);
      await capture(ctx, app.conv, 'chat-narrow-sidebar', { size: NARROW, prepare: async () => {
        await app.conv.click('[data-role="sidebar-open"]');
        await shown('[data-role="sidebar"]');
        await park();
      } });
      await app.conv.click('[data-role="sidebar-collapse"]');
      await shown('[data-role="sidebar"]', 0);
      await app.conv.send('Emulation.setDeviceMetricsOverride', { ...WIDE, deviceScaleFactor: SCALE, mobile: false });
      await shown('[data-role="sidebar"]');
      await app.openAll('[data-role="fold-toggle"]');
      await delay(200);
      await app.openAll('[data-role="group-toggle"]');
      await app.openAll('[data-role="line-toggle"]');
      await delay(300);
      await capture(ctx, app.conv, 'chat-process-open', { full: true });

      // The side panel of the window, opened the way a user opens it: "옆 패널로 보내기" of the header (the press
      // is the user gesture chrome.sidePanel.open wants). If that does not bring the panel, the note says so and
      // the panel is opened through the API with the gesture of the debugger, so its pictures are still taken.
      const panelUp = () => H.listTargets(app.port).then(list => list.some(item => item.type === 'page' && item.url.startsWith(screenUrl('sidepanel.html'))));
      await app.conv.evaluate('document.querySelector(\'[data-role="scroller"]\').scrollTop = 0; null');
      await app.conv.click('[data-role="send-to-panel"]');
      let opened = '';
      try { await until('Side panel from the header button', panelUp, 10_000, 200); } catch {
        const said = await app.conv.evaluate('(() => { const m = document.querySelector(\'[data-role="frame-message"]\'); return m && !m.hidden ? m.textContent : ""; })()');
        ctx.notes.push('"옆 패널로 보내기" did not open the side panel' + (said ? ': ' + said : ''));
        opened = await app.conv.evaluate(`(async () => {
          try { const current = await chrome.windows.getCurrent(); await chrome.sidePanel.open({ windowId: current.id }); return ''; }
          catch (error) { return String(error && error.message || error); }
        })()`, { gesture: true });
      }
      if (opened === '') {
        const panel = await app.attach(item => item.url.startsWith(screenUrl('sidepanel.html')), 'Side panel');
        await until('Side panel connected', async () => await app.visible('[data-role="prompt"]:not([disabled])', panel) === 1, 20_000);
        await delay(400);
        await capture(ctx, panel, 'sidepanel', { size: PANEL });
        // In the narrow panel the permission submenu has no room beside the menu: it lies over it.
        await panel.send('Emulation.setDeviceMetricsOverride', { ...PANEL, deviceScaleFactor: SCALE, mobile: false });
        await app.menu('[data-role="attach-add"]', '[data-role="attach-add-menu"]', 'sidepanel-add-menu',
          { sub: ['[data-role="perm-button"]', '[data-role="perm-menu"]'], cdp: panel, size: PANEL });
        await app.menu('[data-role="switcher"]', '[data-role="switcher-menu"]', 'sidepanel-switcher-menu', { cdp: panel, size: PANEL });
      } else ctx.notes.push('Side panel not opened: ' + opened);

      for (const [file, name, full] of [['settings.html', 'settings', true], ['tasks.html', 'tasks', false], ['routines.html', 'routines', false]]) {
        const cdp = await app.tab(file);
        await until(file + ' drawn', async () => await cdp.evaluate('document.body && document.body.innerText.length > 20'), 15_000);
        await delay(900);
        await capture(ctx, cdp, name, { full });
        if (name !== 'settings') continue;
        // The other sections of the settings page, chosen by the address fragment, and the narrow window.
        for (const [hash, shot] of [['accounts', 'settings-accounts'], ['mcp', 'settings-mcp']]) {
          await cdp.evaluate('location.hash = ' + q('#' + hash) + '; null');
          await delay(700);
          await capture(ctx, cdp, shot, { full });
        }
        await cdp.evaluate('location.hash = "#access"; null');
        await delay(700);
        await capture(ctx, cdp, 'settings-narrow', { size: NARROW });
      }
    });
  },

  // The conversation of `main` after a restart: edit_file and its diff.
  async edit(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'edit' }, async app => {
      const before = await until('Session back', async () => { const s = await app.session(); return s && s.last_row_id !== null ? s : null; }, 15_000);
      await app.say('둘째 줄을 고쳐 주세요');
      await app.idle(before.last_row_id);
      await delay(300);
      await app.openAll('[data-role="fold-toggle"]');
      await delay(200);
      await app.openAll('[data-role="line-toggle"]');
      await delay(300);
      await capture(ctx, app.conv, 'chat-diff', { full: true });
    });
  },

  async approval(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'perm-write', NARU_TEST_RT_FIXTURE_DIR: ctx.outside }, async app => {
      await app.fresh();
      await app.say('밖에 있는 폴더에 파일 두 개를 써 주세요');
      await app.waiting('approval');
      await delay(500);
      await capture(ctx, app.conv, 'chat-approval');
    });
  },

  async question(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'perm-ask' }, async app => {
      await app.fresh();
      await app.say('보고서를 만들어 주세요');
      await app.waiting('ask-user-question');
      await delay(500);
      await capture(ctx, app.conv, 'chat-question');
    });
  },

  async confirm(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'perm-confirm' }, async app => {
      const conversation = await app.fresh();
      // "먼저 묻기" on, the way a user turns it on: the button of the tool row and its menu.
      await until('Confirm-mode button', async () => await app.visible('[data-role="perm-final-button"]:not([disabled])') === 1, 10_000);
      await app.conv.click('[data-role="perm-final-button"]');
      await until('Menu', async () => await app.visible('[data-role="perm-final-menu"]') === 1, 5_000);
      await app.conv.click('[data-role="perm-final"][data-value="ask"]');
      await until('Final confirmation on', async () => { const s = await app.session(); return s && s.final_confirm === true; }, 5_000);
      await until('Menu closed', async () => await app.visible('[data-role="perm-final-menu"]') === 0, 5_000);
      // The picture the scripted model names as its artifact.
      fs.writeFileSync(path.join(sessionDir(ctx.profile, conversation), 'tmp', 'r4-confirm.png'), bandsPng(480, 300, [230, 236, 245], [250, 250, 250]));
      await app.say('메일을 보내 주세요');
      await app.waiting('action-confirmation');
      await delay(600);
      await capture(ctx, app.conv, 'chat-confirm');
    });
  },

  async running(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'slow' }, async app => {
      await app.fresh();
      await app.say('천천히 답해 주세요');
      await until('Streaming', async () => { const s = await app.session(); return s && s.status === 'running' && s.live && s.live.parts.some(p => p.type === 'text' && p.text.length > 60); }, 30_000, 100);
      const reply = await app.command({ ...app.SEND, prompt: '끝나면 요약도 해 주세요' });
      check(reply.ok && reply.queued === true, 'Queued send: ' + q(reply));
      await until('Queued item', async () => await app.visible('[data-role="queued-item"]') === 1, 5_000);
      await capture(ctx, app.conv, 'chat-running');
      await app.command({ type: 'ai_cancel' });
      await until('Stopped', async () => { const s = await app.session(); return s && s.status !== 'running'; }, 15_000);
    });
  },

  async error(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'fail', NARU_TEST_RT_RETRY_MS: '50' }, async app => {
      await app.fresh();
      await app.say('이 요청은 실패합니다');
      await until('Errored', async () => { const s = await app.session(); return s && s.status === 'errored' ? s : null; }, 60_000, 100);
      await delay(400);
      await capture(ctx, app.conv, 'chat-error');
      // A name far longer than the header and the row of the list: both cut it short with "…".
      const id = (await app.ai()).workspace.active_id;
      const long = '분기 보고서 초안을 검토하고 부서별 의견을 모아 다음 주 회의 전까지 정리해 달라는 아주 긴 제목의 대화';
      const reply = await app.command({ type: 'ai_rename_conversation', id, title: long });
      check(reply.ok, 'Rename: ' + q(reply));
      await until('Long title', async () => await app.conv.evaluate('(() => { const t = document.querySelector(\'[data-role="title"]\'); return !!t && t.textContent === ' + q(long) + '; })()'), 5_000);
      await capture(ctx, app.conv, 'chat-long-title', { size: { width: 900, height: 860 } });
      const fits = await app.conv.evaluate(`(() => {
        const box = s => document.querySelector(s).getBoundingClientRect();
        const title = box('[data-role="title"]'), menu = box('[data-role="conversation-menu-button"]'), panel = box('[data-role="send-to-panel"]');
        const row = box('[data-role="conversation-list"] [aria-current="true"]'), side = box('[data-role="sidebar"]');
        return { head: title.right <= menu.left + 1 && menu.right <= panel.left + 1 && panel.right <= innerWidth, row: row.right <= side.right, page: document.documentElement.scrollWidth <= innerWidth };
      })()`);
      check(fits.head && fits.row && fits.page, 'A long title pushes the header or the list apart: ' + q(fits));
    });
  },

  async chips(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'attach' }, async app => {
      await app.fresh();
      const files = path.join(ctx.outside, 'files');
      fs.mkdirSync(files, { recursive: true });
      const note = path.join(files, '회의 메모.md');
      const table = path.join(files, '예산.csv');
      const picture = path.join(files, '화면 그림.png');
      fs.writeFileSync(note, '# 회의 메모\n\n- 첫째 안건\n- 둘째 안건\n');
      fs.writeFileSync(table, '항목,금액\n간식,12000\n교통,8000\n');
      fs.writeFileSync(picture, bandsPng(640, 400, [222, 88, 58], [58, 110, 200]));
      await until('Composer', async () => await app.visible('[data-role="prompt"]:not([disabled])') === 1, 15_000);
      const found = await app.conv.send('Runtime.evaluate', { expression: 'document.querySelector(\'[data-role="attach-file-input"]\')' });
      check(found.result && found.result.objectId, 'The file input of the composer is missing');
      await app.conv.send('DOM.setFileInputFiles', { files: [note, table, picture], objectId: found.result.objectId });
      await until('Three chips', async () => await app.visible('[data-role="attach-chip"]') === 3, 20_000);
      await delay(600);
      await capture(ctx, app.conv, 'chat-chips');
      await app.say('이 자료를 봐 주세요');
      await app.idle();
      await delay(400);
      await capture(ctx, app.conv, 'chat-attached');
    });
  },
  // The old runtime (no switch) in a profile of its own: its composer sits in the same box and nothing of the
  // new tool row shows; the header keeps its provider and model selects.
  async legacy(ctx) {
    await withApp(ctx, { NARU_AGENT_RT: null }, async app => {
      const before = await app.ai();
      check(!before.agent_settings && !before.session, 'The old runtime reports agent settings or a session');
      const reply = await app.command({ type: 'ai_new_conversation', project_id: null });
      check(reply.ok, 'New conversation: ' + q(reply));
      await app.say('옛 구조의 대화입니다');
      await until('Echo answer', async () => { const s = await app.ai(); return !s.running && (s.messages || []).length >= 2 ? s : null; }, 30_000, 300);
      await app.conv.typeInto('[data-role="prompt"]', '이어서 묻는 글');
      await delay(400);
      await capture(ctx, app.conv, 'chat-legacy');
      // The same conversation in the frame: the selects in the header, and the "…" menu with "비우기".
      check(await app.visible('[data-role="chat-head"] [data-role="provider"]') === 1 && await app.visible('[data-role="chat-head"] [data-role="model"]') === 1,
        'The provider and model selects of the old runtime are not in the header');
      await app.menu('[data-role="conversation-menu-button"]', '[data-role="conversation-menu"]', 'chat-legacy-frame');
    });
  },

  // The component kit (ui-kit.html): the whole page, then its live menu opened.
  async kit(ctx) {
    await withApp(ctx, { NARU_TEST_RT_FIXTURE: 'tools' }, async app => {
      const kit = await app.tab('ui-kit.html');
      await until('Kit drawn', async () => await kit.evaluate('document.querySelectorAll("#kit > section").length >= 9'), 15_000);
      await delay(600);
      await capture(ctx, kit, 'ui-kit', { full: true });
      const live = '[data-role="kit-live-menu"]';
      await kit.evaluate('document.querySelector(' + q(live) + ').scrollIntoView({ block: "center" })');
      await delay(300);
      await kit.click(live);
      await until('Live menu open', async () => await app.visible('.ui-kit-live [data-role="menu"]', kit) === 1, 5_000);
      await delay(300);
      await capture(ctx, kit, 'ui-kit-menu');
    });
  },
};

// ---- the page ------------------------------------------------------------------------

const esc = text => String(text).replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));

function buildIndex(project) {
  const root = path.join(project, 'cef-host', 'ui-evidence');
  fs.mkdirSync(root, { recursive: true });
  const stages = fs.readdirSync(root, { withFileTypes: true }).filter(entry => entry.isDirectory()).map(entry => entry.name)
    .sort((a, b) => (a === 'before' ? -1 : b === 'before' ? 1 : a.localeCompare(b, 'en', { numeric: true })));
  const later = stages.filter(stage => stage !== 'before');
  const aside = path.join(project, 'evidence', 'aside-ui');
  const has = (stage, file) => fs.existsSync(path.join(root, stage, file));
  const cell = (title, src) => src
    ? `<figure><figcaption>${esc(title)}</figcaption><a href="${esc(src)}" target="_blank"><img loading="lazy" src="${esc(src)}" alt="${esc(title)}"></a></figure>`
    : `<figure class="none"><figcaption>${esc(title)}</figcaption><div>없음</div></figure>`;
  const rows = SCREENS.map(([number, name, label, reference]) => {
    const themes = ['light', 'dark'].map(theme => {
      const file = number + '-' + name + '-' + theme + '.png';
      const after = [...later].reverse().find(stage => has(stage, file));
      const cells = [cell('전', has('before', file) ? 'before/' + file : null), cell(after ? '후 · ' + after : '후', after ? after + '/' + file : null)];
      if (theme === 'light') cells.push(cell('Aside', reference && fs.existsSync(path.join(aside, reference)) ? '../../evidence/aside-ui/' + reference : null));
      return `<div class="pair" data-theme="${theme}">${cells.join('')}</div>`;
    }).join('');
    return `<section id="s${number}"><h2><span>${number}</span> ${esc(label)} <code>${esc(name)}</code></h2>${themes}</section>`;
  }).join('\n');
  const html = `<!doctype html>
<html lang="ko"><head><meta charset="utf-8"><title>나루 UI 갤러리</title>
<style>
  body { margin: 0; font: 15px/1.5 "Segoe UI", "Malgun Gothic", sans-serif; background: #f4f4f2; color: #1f1f1f; }
  header { position: sticky; top: 0; z-index: 1; display: flex; gap: 16px; align-items: center; padding: 12px 24px; background: #fff; border-bottom: 1px solid #e3e3e0; }
  header h1 { font-size: 17px; margin: 0; }
  header p { margin: 0; color: #6b6b6b; font-size: 13px; }
  header label { margin-left: auto; font-size: 13px; }
  nav { padding: 12px 24px 0; font-size: 13px; display: flex; flex-wrap: wrap; gap: 4px 12px; }
  nav a { color: #1a5fb4; text-decoration: none; }
  section { margin: 24px; padding: 16px; background: #fff; border-radius: 14px; }
  h2 { font-size: 16px; margin: 0 0 12px; }
  h2 span { display: inline-block; min-width: 32px; padding: 0 8px; border-radius: 999px; background: #1f1f1f; color: #fff; text-align: center; }
  h2 code { font-size: 12px; color: #8f8f8f; font-weight: 400; }
  .pair { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; align-items: start; }
  .pair[data-theme="dark"] { margin-top: 12px; grid-template-columns: repeat(2, minmax(0, 1fr)); }
  body.only-light .pair[data-theme="dark"], body.only-dark .pair[data-theme="light"] { display: none; }
  figure { margin: 0; }
  figcaption { font-size: 12px; color: #6b6b6b; margin-bottom: 4px; }
  img { display: block; width: 100%; border: 1px solid #e3e3e0; border-radius: 8px; }
  .none div { display: grid; place-items: center; height: 120px; border: 1px dashed #d0d0cc; border-radius: 8px; color: #8f8f8f; font-size: 13px; }
</style></head>
<body>
<header><h1>나루 UI 갤러리</h1><p>단계: ${esc(stages.join(' → ') || '없음')} · 번호로 답해 주세요(예: "4번 반려: …"). 그림을 누르면 크게 열립니다.</p>
<label>보기 <select id="themes"><option value="">밝은·어두운</option><option value="only-light">밝은 테마만</option><option value="only-dark">어두운 테마만</option></select></label></header>
<nav>${SCREENS.map(([number, , label]) => `<a href="#s${number}">${number} ${esc(label)}</a>`).join('')}</nav>
${rows}
<script>document.getElementById('themes').addEventListener('change', event => { document.body.className = event.target.value; });</script>
</body></html>
`;
  fs.writeFileSync(path.join(root, 'index.html'), html);
  return path.join(root, 'index.html');
}

// ---- run -----------------------------------------------------------------------------

// Removes a folder this script made: only directly below .tools/smoke, never a link.
function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

async function run(project, stage, only, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const ctx = {
    project, made: [], notes: [], failed: [],
    profile: fs.mkdtempSync(path.join(root, 'ui-gallery-')),
    legacyProfile: fs.mkdtempSync(path.join(root, 'ui-gallery-')),
    outside: fs.mkdtempSync(path.join(root, 'ui-out-')),
    dir: path.join(project, 'cef-host', 'ui-evidence', stage),
  };
  fs.mkdirSync(ctx.dir, { recursive: true });
  try {
    for (const name of Object.keys(LAUNCHES)) {
      if (only.length && !only.includes(name)) continue;
      // `edit` continues the conversation of `main`.
      if (name === 'edit' && only.length && !only.includes('main')) { ctx.notes.push('edit skipped: it needs main in the same run'); continue; }
      try {
        await LAUNCHES[name](ctx);
        console.log('ok   ' + name);
      } catch (error) {
        ctx.failed.push(name);
        console.log('FAIL ' + name + ': ' + (error && error.message || error));
      }
    }
  } finally {
    if (!keep) {
      for (const [folder, pattern] of [[ctx.profile, /^ui-gallery-/], [ctx.legacyProfile, /^ui-gallery-/], [ctx.outside, /^ui-out-/]]) {
        if (!removeOwn(root, folder, pattern)) ctx.notes.push('Not removed: ' + folder);
      }
    } else ctx.notes.push('Kept: ' + ctx.profile + ' and ' + ctx.legacyProfile);
  }
  const index = buildIndex(project);
  for (const note of ctx.notes) console.log('note ' + note);
  const wanted = SCREENS.length * 2;
  console.log((ctx.failed.length ? 'FAILED ' : 'DONE ') + 'stage=' + stage + ' pictures=' + ctx.made.length + (only.length ? '' : '/' + wanted)
    + (ctx.failed.length ? ' failed=' + ctx.failed.join(',') : '') + ' -> ' + path.relative(project, index));
  return ctx.failed.length ? 1 : 0;
}

if (require.main === module) {
  const args = process.argv.slice(2);
  const value = name => { const at = args.indexOf(name); return at >= 0 ? args[at + 1] : null; };
  const project = path.dirname(__dirname);
  if (args.includes('--index')) {
    console.log('DONE ' + path.relative(project, buildIndex(project)));
  } else {
    const stage = value('--stage');
    if (!stage || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,30}$/.test(stage)) {
      console.log('usage: node tests/cef-ui-gallery.cjs --stage <name> [--only a,b] [--keep] | --index');
      process.exit(2);
    }
    const only = (value('--only') || '').split(',').map(item => item.trim()).filter(Boolean);
    const unknown = only.filter(name => !(name in LAUNCHES));
    if (unknown.length) { console.log('unknown launch: ' + unknown.join(',')); process.exit(2); }
    run(project, stage, only, args.includes('--keep')).then(code => process.exit(code), error => {
      console.log('FAILED ' + (error instanceof CheckFailure ? error.message : error && error.stack || error));
      process.exit(1);
    });
  }
}

module.exports = { SCREENS, LAUNCHES, buildIndex };
