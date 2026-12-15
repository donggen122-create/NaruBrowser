'use strict';

// Account-free check of context and attachments on the agent runtime, through the real screen
// (docs/CEF_R5_CONTEXT.md 11 "실제 흐름" 1-12, steps R5-5 to R5-7), with the debug-only fixture
// provider (NARU_TEST_RT_FIXTURE). The composer of the side panel and of the conversation page
// is driven with CDP on the page target: DOM events, Input.* (mouse, keys, IME composition, drag
// events with real paths), DOM.setFileInputFiles and a ClipboardEvent made in the page. No real
// mouse or keyboard input is made, no window is brought to the front, no native dialog is
// opened (the folder window of Windows is answered by NARU_TEST_PICK_FOLDER in every run of the
// app) and the system clipboard is not touched. Both ends are judged: what the screen shows
// (chips, bubbles, the queued list) and what the core wrote (rows, attachments\, session.json,
// the staging folder).
//   panel    side panel beside a page: the automatic chip of the current tab and its message (1),
//            the chip removed (2), the chip following chrome.tabs (activated, updated, removed),
//            the chips of selected text (3) and a lassoed page region
//   files    side panel: every kind of chip in one message, files and an image (4), two files of
//            one name (5), a long paste (6), drop, what is refused (10), a refused message, the
//            limit of 32, a long message folded at 20 lines
//   page     conversation page: "@" and "열린 탭 추가…" (9), Korean composition while the menu is
//            open, the chip of a mentioned tab following that tab
//   queue    a run that takes long: a message with a file waits (7), one with a file alone, a
//            steering message with files
//   restart  after a restart the chips are drawn from the rows (11); the tab the panel is beside
//            and a mentioned tab reach the REPL of the session; a tab that was closed
//   folder   "폴더 첨부…" with a scripted folder window (8): the chip, the folder as one the session
//            may read (inside without a question, beside it the approval card), read-only mode, a
//            dropped folder, the two folder lists of the settings; after a restart the folder is
//            still read
//   media    a PDF printed by the app's own Chromium from a Korean page (Page.printToPDF) and an
//            image-only one, attached and read by the scripted model; images larger than a model
//            takes, scaled by the canvas of a hidden context. With --measure also the cost of the
//            scaler for a set of large images (cef-host/r5-evidence/scaler-measure.json)
//   legacy   the app without the switch: the composer of the old structure is as it was (12)
// After every run of the app naru-host.log has to end with "clean shutdown". Screenshots (CDP
// capture, no focus needed) go to cef-host/r5-evidence/.
//
//   node tests/cef-attach-live.cjs [--keep] [--measure] [--region-only | --only panel,files,page,queue,restart,folder,media,docx,pptx,xlsx,hwpx,legacy]
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const zlib = require('node:zlib');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_PICK_FOLDER'];
const STAGES = ['panel', 'files', 'page', 'queue', 'restart', 'folder', 'media', 'docx', 'pptx', 'xlsx', 'hwpx', 'legacy'];
const SIDEPANEL = A.CONVERSATION.replace('conversation.html', 'sidepanel.html');
const SETTINGS = A.CONVERSATION.replace('conversation.html', 'settings.html');
const TITLES = {
  1: 'R5 첫째 시험 페이지',
  2: 'R5 둘째 시험 페이지 - 칩 안에서 잘려야 하는 아주 긴 제목을 가진 문서입니다',
  3: 'R5 셋째 시험 페이지',
  4: 'R5 넷째 시험 페이지',
};
const SELECTED = 'The quick brown 여우 jumps over the lazy dog.';
const CURRENT_TIP = '보내면 이 탭의 제목과 주소가 AI에게 전달됩니다. 페이지 내용은 AI가 필요할 때 직접 읽습니다.';
const ANSWER = '첨부를 확인했습니다.';
const MEMO = '첫 줄\n둘째 줄\n';
// Exactly 5,000 UTF-16 units: the least a paste has to have to become a file.
const PASTED = ('붙여 넣은 긴 글의 첫 줄\n' + '가나다라마바사 아자차카타파하\n'.repeat(400)).slice(0, 5000);
const PASTED_PREVIEW = Array.from(PASTED.split(/\s+/).filter(Boolean).join(' ')).slice(0, 80).join('');
const FILE_GONE = '첨부한 파일을 찾을 수 없습니다. 다시 첨부해 주세요.';
const FOLDER_GONE = '첨부한 폴더를 찾을 수 없습니다. 다시 골라 주세요.';
const FOLDER_TIP = '이 대화에서 AI가 이 폴더의 파일을 읽을 수 있게 됩니다.';
const FOLDER_ANSWER = '폴더 첨부를 확인했습니다.';
const FOLDER_DROPPED = "폴더는 '추가' 메뉴의 '폴더 첨부'로 붙여 주세요.";
const UNSUPPORTED = '이미지, PDF, Word(.docx), PowerPoint(.pptx), Excel(.xlsx), 한글(.hwpx), 글·코드 파일을 첨부할 수 있습니다.';
const NOT_A_PDF = 'PDF 파일의 내용이 PDF 형식이 아닙니다.';
// The "+" menu of the composer: the permission mode and the project, then what can be attached.
const ADD_ITEMS = ['권한 가드', '프로젝트', '사진·파일 올리기', '폴더 첨부', '열린 탭 추가'];
const ATTACH_SETTINGS = { kinds: ['text', 'image', 'pdf', 'docx', 'pptx', 'xlsx', 'hwpx'], max_file_bytes: 32 * 1024 * 1024, max_items: 32, paste_chars: 5000 };
// What the model takes an image in (src/agent_rt/tools/mod.rs, ImageLimits::MODEL).
const IMAGE_LIMITS = { width: 2000, height: 2000, bytes: 4718592 };
// The Korean page the app prints to a PDF: what stands on it, block by block, in reading order.
const DOC_TITLE = '나루 브라우저 한글 PDF 시험';
const DOC_BLOCKS = [
  DOC_TITLE,
  '첫째 문단입니다. 한글과 English가 섞인 문장이며, 숫자 2026년 11월 15일과 기호(%, ₩1,234,567)도 들어 있습니다.',
  '둘째 문단은 줄이 바뀔 만큼 깁니다. 대한민국의 수도는 서울이고 가장 높은 산은 한라산입니다. 띄어쓰기가 그대로 나오는지, 글자가 깨지지 않는지, 줄의 순서가 지켜지는지를 봅니다. The quick brown fox jumps over the lazy dog.',
  '항목 하나',
  '항목 둘: mixed 텍스트',
  '이름', '값', '가격', '12,000원', '수량', '3개',
  '둘째 쪽',
  '한자 漢字와 가나 かな, 그리고 「낫표」와 “따옴표”가 있는 줄입니다.',
];
const SELECT = {
  prompt: '[data-role="prompt"]', send: '[data-role="send"]', chip: '[data-role="attach-chip"]', note: '[data-role="attach-note"]',
  add: '[data-role="attach-add"]', addMenu: '[data-role="attach-add-menu"]', addFile: '[data-role="attach-add-file"]',
  addFolder: '[data-role="attach-add-folder"]', addItems: '[data-role="attach-add-menu"] > .ui-menu-cell > [role="menuitem"]',
  addRegion: '[data-role="attach-add-region"]',
  addTabs: '[data-role="attach-add-tabs"]', fileInput: '[data-role="attach-file-input"]', tabMenu: '[data-role="tab-menu"]',
  tabOption: '[data-role="tab-option"]', tabEmpty: '[data-role="tab-menu-empty"]', error: '[data-role="error"]', composer: '[data-role="composer"]',
  queued: '[data-role="queued-item"]', dock: '[data-role="session-dock"]', newChat: '[data-role="new-conversation"]',
};
const q = value => JSON.stringify(value);
const oneLine = text => String(text).replace(/\s+/g, ' ').trim();
// The request line of the approval card as one text: what is asked and the whole of its target (a long path is
// shown shortened; the whole of it is the tooltip of the target).
const REQUEST_LINE = `(() => {
  const line = [...document.querySelectorAll('[data-role="approval-request"]')].find(e => e.getClientRects().length > 0);
  if (!line) return null;
  const action = line.querySelector('[data-role="approval-request-action"]'), target = line.querySelector('[data-role="approval-request-target"]');
  return (action ? action.innerText : '') + (target ? ' ' + target.getAttribute('title') : '');
})()`;
// What each waiting message reads as: its text and, when it says so, what is attached. The item itself also
// holds its number and the buttons that change it and take it out (docs/CEF_CUTOVER.md 2.2).
const QUEUED_LINES = '[...document.querySelectorAll(' + q(SELECT.queued) + ')].filter(e => e.getClientRects().length > 0)'
  + '.map(e => [...e.querySelectorAll(\'[data-role="queued-text"], [data-role="queued-attachments"]\')]'
  + '.filter(part => part.getClientRects().length > 0).map(part => part.textContent).join(""))';
const NL = String.fromCharCode(10); // the refusals of a note stand one on a line

// ---- test pages and files ---------------------------------------------------------------------

// The Korean document of the media stage: headings, paragraphs, a list, a table and a second page.
function documentPage() {
  const [title, first, second, itemA, itemB, thName, thValue, price, priceValue, count, countValue, pageTwo, last] = DOC_BLOCKS;
  return '<!doctype html><meta charset="utf-8"><title>R5 한글 문서</title><body style="font:16px \'Malgun Gothic\',sans-serif;margin:40px;line-height:1.6">'
    + '<h1>' + title + '</h1><p>' + first + '</p><p>' + second + '</p><ul><li>' + itemA + '</li><li>' + itemB + '</li></ul>'
    + '<table border="1" cellpadding="6" style="border-collapse:collapse"><tr><th>' + thName + '</th><th>' + thValue + '</th></tr>'
    + '<tr><td>' + price + '</td><td>' + priceValue + '</td></tr><tr><td>' + count + '</td><td>' + countValue + '</td></tr></table>'
    + '<h2 style="break-before:page">' + pageTwo + '</h2><p>' + last + '</p></body>';
}

// Pages with a paragraph, a text field and a password field. /page?n=<number> has the title TITLES[n].
// /doc is the Korean document, /scan a page that is nothing but a picture (as a scanned page is).
async function pages() {
  const scan = png(600, 800, [245, 245, 240], [225, 225, 215]);
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    const html = body => response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(body);
    if (request.method === 'GET' && url.pathname === '/doc') return html(documentPage());
    if (request.method === 'GET' && url.pathname === '/scan') return html('<!doctype html><meta charset="utf-8"><title>R5 scan</title><body style="margin:0"><img id="scan" src="/scan.png" style="width:100%"></body>');
    if (request.method === 'GET' && url.pathname === '/scan.png') return response.writeHead(200, { 'Content-Type': 'image/png', 'Cache-Control': 'no-store' }).end(scan);
    if (request.method !== 'GET' || url.pathname !== '/page') return response.writeHead(404).end();
    const title = TITLES[url.searchParams.get('n')] || 'R5 page';
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
      .end('<!doctype html><meta charset="utf-8"><title>' + title + '</title><body style="font:18px sans-serif">'
        + '<h1>' + title + '</h1><p id="text">' + SELECTED + '</p><input id="field" value="hello world">'
        + '<input id="secret" type="password" value="hunter2 secret"></body>');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const origin = 'http://127.0.0.1:' + server.address().port;
  return {
    origin, host: '127.0.0.1:' + server.address().port, page: n => origin + '/page?n=' + n,
    close: () => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); }),
  };
}

// A PNG of two colours (the upper half and the lower half), made here: no file of the project is used.
function png(width, height, top, bottom) {
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(zlib.crc32(body) >>> 0, body.length + 4);
    return out;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head[8] = 8; // bits of a channel
  head[9] = 2; // RGB
  const row = colour => { const line = Buffer.alloc(1 + width * 3); for (let x = 0; x < width; x++) line.set(colour, 1 + x * 3); return line; };
  const raw = Buffer.concat(Array.from({ length: height }, (_, y) => row(y < height / 2 ? top : bottom)));
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', head), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}

// A PNG of noise: it does not compress, so it is as heavy as its pixels.
function noisePng(width, height) {
  const crypto = require('node:crypto');
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type, 'latin1'), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0);
    body.copy(out, 4);
    out.writeUInt32BE(zlib.crc32(body) >>> 0, body.length + 4);
    return out;
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  head[8] = 8;
  head[9] = 2;
  const raw = crypto.randomBytes(height * (1 + width * 3));
  for (let y = 0; y < height; y++) raw[y * (1 + width * 3)] = 0; // no filter
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', head), chunk('IDAT', zlib.deflateSync(raw, { level: 1 })), chunk('IEND', Buffer.alloc(0))]);
}

// The folders of the folder stage: one to attach with a file in it, one beside it with a file the
// attached folder does not make readable, and two for the lists of the settings.
function makeFolders(dir) {
  const put = (name, content) => { const file = path.join(dir, name); fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, content); return file; };
  const folders = {
    dir, shared: path.join(dir, '자료'), beside: path.join(dir, '자료-beside'),
    inside: put(path.join('자료', 'inside.txt'), '폴더 안의 글\n둘째 줄\n'),
    outside: put(path.join('자료-beside', 'outside.txt'), '폴더 밖의 글\n'),
    readDir: path.join(dir, '읽기폴더'), writeDir: path.join(dir, '쓰기폴더'),
  };
  fs.mkdirSync(folders.readDir);
  fs.mkdirSync(folders.writeDir);
  return folders;
}

// The files the flows attach, in a folder of this test below .tools/smoke.
function makeFiles(dir) {
  const put = (name, content) => { const file = path.join(dir, name); fs.mkdirSync(path.dirname(file), { recursive: true }); fs.writeFileSync(file, content); return file; };
  const files = {
    dir,
    memo: put('메모.txt', MEMO),
    image: put('그림.png', png(160, 120, [220, 90, 60], [60, 110, 200])),
    image2: put('그림2.png', png(96, 96, [70, 160, 90], [240, 200, 80])),
    note: put('노트.md', '# 노트\n\n본문\n'),
    twinA: put(path.join('하나', '이름.txt'), '하나'),
    twinB: put(path.join('둘', '이름.txt'), '둘'),
    good: put('좋은파일.md', '# 좋은 파일\n'),
    zip: put('자료.zip', 'PK\u0003\u0004'),
    otherOffice: put('목록.xls', 'PK\u0003\u0004'),
    video: put('영상.mp4', 'ftyp'),
    fakePdf: put('가짜.pdf', 'PDF가 아닌 글\n'),
    empty: put('빈파일.txt', ''),
    dotfile: put('.env', 'KEY=1\n'),
    broken: put('깨진글.txt', Buffer.from([0xff, 0xfe, 0x00, 0x41])),
    longName: put('이름이 아주 아주 길어서 칩 안에 다 들어가지 않는 회의록 정리본 최종 수정.txt', '긴 이름\n'),
    folder: path.join(dir, '폴더'),
    many: Array.from({ length: 33 }, (_, n) => put(path.join('여럿', 'f' + String(n + 1).padStart(2, '0') + '.txt'), '파일 ' + (n + 1) + '\n')),
  };
  put(path.join('폴더', '안.txt'), '폴더 안\n');
  // One byte more than a message may carry in a file: 32 MiB + 1.
  files.big = path.join(dir, '큰파일.txt');
  const handle = fs.openSync(files.big, 'w');
  const block = Buffer.alloc(1024 * 1024, 97);
  for (let n = 0; n < 32; n++) fs.writeSync(handle, block);
  fs.writeSync(handle, Buffer.from('a'));
  fs.closeSync(handle);
  return files;
}

// ---- the app ----------------------------------------------------------------------------------

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const full = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo', ...env };
  for (const name of ENV_NAMES) if (!(name in env)) delete full[name];
  // The new agent runtime is the default (docs/CEF_CUTOVER.md, T7): a launch that does not ask for it
  // with NARU_AGENT_RT=1 is one of the old structure and says so.
  if (full.NARU_AGENT_RT === '1') delete full.NARU_AGENT_LEGACY; else full.NARU_AGENT_LEGACY = '1';
  // The folder window of Windows never opens in a run of this test: a pick no stage scripted is
  // one the user closed without a choice.
  full.NARU_TEST_PICK_FOLDER = env.NARU_TEST_PICK_FOLDER || '';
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

// What a screen shows of its composer chips and of the user bubbles (read in the page).
const CHIPS = `[...document.querySelectorAll('[data-role="attach-chip"]')].filter(e => e.getClientRects().length > 0).map(e => {
  const part = role => { const node = e.querySelector('[data-role="' + role + '"]'); return node ? node.textContent : ''; };
  const label = e.querySelector('[data-role="attach-label"]');
  const image = e.querySelector('[data-role="attach-thumb"]');
  const remove = e.querySelector('[data-role="attach-remove"]');
  const box = e.getBoundingClientRect();
  return { kind: e.getAttribute('data-kind'), status: e.getAttribute('data-status'), label: part('attach-label'), sub: part('attach-sub'), badge: part('attach-badge'),
    tip: e.getAttribute('title') || '', remove: remove ? remove.getAttribute('aria-label') : '',
    cut: !!label && label.scrollWidth > label.clientWidth, inside: box.left >= 0 && box.right <= document.documentElement.clientWidth + 0.5,
    thumb: image ? { blob: image.src.startsWith('blob:'), loaded: image.complete && image.naturalWidth > 0 } : null };
})`;
const BUBBLES = `[...document.querySelectorAll('[data-role="session-user"], [data-role="session-steering"]')].map(wrap => {
  const text = wrap.querySelector('[data-role="session-user-text"]');
  return { steering: wrap.getAttribute('data-role') === 'session-steering', state: wrap.getAttribute('data-steering-state') || '',
    text: text ? text.textContent : null, bubble: !!wrap.querySelector('.session-bubble'),
    chips: [...wrap.querySelectorAll('[data-role="session-chip"]')].map(e => {
      const label = e.querySelector('[data-role="session-chip-label"]');
      const sub = e.querySelector('.attach-sub');
      const link = e.querySelector('[data-role="session-chip-link"]');
      const image = e.querySelector('[data-role="session-chip-image"]');
      return { kind: e.getAttribute('data-kind'), label: label ? label.textContent : '', sub: sub ? sub.textContent : '', tip: e.getAttribute('title') || '',
        href: link ? link.getAttribute('href') : '', image: image ? { src: image.getAttribute('src'), loaded: image.complete && image.naturalWidth > 0 } : null };
    }) };
})`;

// One screen of the extension (the side panel or the conversation page) and what a user does on it.
function screenOf(cdp, shots) {
  const shown = selector => '[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0)';
  const key = async (name, code, vk, modifiers = 0) => {
    for (const type of ['rawKeyDown', 'keyUp']) await cdp.send('Input.dispatchKeyEvent', { type, key: name, code, windowsVirtualKeyCode: vk, modifiers });
  };
  const centre = selector => cdp.evaluate('(() => { const r = ' + shown(selector) + '[0].getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; })()');
  const screen = {
    cdp,
    evaluate: (expression, options) => cdp.evaluate(expression, options),
    count: selector => cdp.evaluate(shown(selector) + '.length'),
    text: selector => cdp.evaluate('(() => { const e = ' + shown(selector) + '[0]; return e ? e.innerText : null; })()'),
    texts: selector => cdp.evaluate(shown(selector) + '.map(e => e.innerText)'),
    attr: (selector, name) => cdp.evaluate('(() => { const e = ' + shown(selector) + '[0]; return e ? e.getAttribute(' + q(name) + ') : null; })()'),
    disabled: selector => cdp.evaluate('(() => { const e = ' + shown(selector) + '[0]; return e ? e.disabled === true : null; })()'),
    value: () => cdp.evaluate('document.querySelector(' + q(SELECT.prompt) + ').value'),
    chips: () => cdp.evaluate(CHIPS),
    bubbles: () => cdp.evaluate(BUBBLES),
    note: () => cdp.evaluate('(() => { const e = ' + shown(SELECT.note) + '[0]; return e ? e.textContent : ""; })()'),
    click: selector => cdp.click(selector),
    key,
    enter: (modifiers = 0) => key('Enter', 'Enter', 13, modifiers),
    // Text typed at the caret of the focused element (an `input` event, as typing makes).
    insert: text => cdp.send('Input.insertText', { text }),
    async ready() { await until('Composer ready', async () => await screen.count(SELECT.prompt + ':not([disabled])') === 1, 20_000); },
    // Replaces what the composer holds.
    async type(text) { await screen.ready(); await cdp.typeInto(SELECT.prompt, text); },
    async focus() {
      await screen.ready();
      await cdp.click(SELECT.prompt);
      await cdp.evaluate('(() => { const e = document.querySelector(' + q(SELECT.prompt) + '); e.focus(); e.setSelectionRange(e.value.length, e.value.length); })()');
    },
    async clear() { await cdp.evaluate('(() => { const e = document.querySelector(' + q(SELECT.prompt) + '); e.value = ""; e.dispatchEvent(new Event("input", { bubbles: true })); })()'); },
    async send() {
      await until('Send button', async () => await screen.count(SELECT.send + ':not([disabled])') === 1, 10_000);
      await cdp.click(SELECT.send);
    },
    async say(text) { await screen.type(text); await screen.send(); },
    // The files a user picks in the file dialog of "파일 첨부…", without the dialog.
    async pick(paths) {
      const found = await cdp.send('Runtime.evaluate', { expression: 'document.querySelector(' + q(SELECT.fileInput) + ')' });
      check(found.result && found.result.objectId, 'The file input of the composer is missing');
      await cdp.send('DOM.setFileInputFiles', { files: paths, objectId: found.result.objectId });
    },
    // Files (or folders) dragged over the composer and let go there: the drag events of the browser with real paths.
    async drop(paths) {
      const at = await centre(SELECT.composer);
      const data = { items: [], files: paths, dragOperationsMask: 1 };
      for (const type of ['dragEnter', 'dragOver']) await cdp.send('Input.dispatchDragEvent', { type, ...at, data });
      const marked = await cdp.evaluate('document.querySelector(' + q(SELECT.composer) + ').classList.contains("is-drop")');
      await cdp.send('Input.dispatchDragEvent', { type: 'drop', ...at, data });
      return marked;
    },
    // A paste into the composer: a ClipboardEvent with the data a clipboard would hold.
    paste: ({ text = '', image = null } = {}) => cdp.evaluate(`(() => {
      const data = new DataTransfer();
      if (${q(text)} !== '') data.setData('text/plain', ${q(text)});
      const image = ${q(image)};
      if (image) data.items.add(new File([Uint8Array.from(atob(image.base64), c => c.charCodeAt(0))], image.name, { type: 'image/png' }));
      const input = document.querySelector(${q(SELECT.prompt)});
      input.focus();
      const event = new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true });
      input.dispatchEvent(event);
      return { prevented: event.defaultPrevented, files: data.files.length };
    })()`),
    // The pointer leaves the screen and comes back over it.
    async pointerLeave() { await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: -20, y: -20 }); },
    async pointerEnter() {
      const at = await centre('[data-role="scroller"]');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: at.x, y: at.y });
    },
    async dark(on) {
      await cdp.send('Emulation.setEmulatedMedia', { features: on ? [{ name: 'prefers-color-scheme', value: 'dark' }] : [] });
      await delay(250);
    },
    // A screenshot of the screen, or of the part these elements take (with a margin, twice as large).
    async shot(name, selectors = null) {
      const params = { format: 'png' };
      if (selectors) {
        const clip = await cdp.evaluate(`(() => {
          const boxes = ${q(selectors)}.flatMap(s => [...document.querySelectorAll(s)]).filter(e => e.getClientRects().length > 0).map(e => e.getBoundingClientRect());
          if (!boxes.length) return null;
          const left = Math.max(0, Math.min(...boxes.map(b => b.left)) - 10), top = Math.max(0, Math.min(...boxes.map(b => b.top)) - 10);
          const right = Math.min(innerWidth, Math.max(...boxes.map(b => b.right)) + 10), bottom = Math.min(innerHeight, Math.max(...boxes.map(b => b.bottom)) + 10);
          return { x: left, y: top, width: right - left, height: bottom - top, scale: 2 };
        })()`);
        if (clip) params.clip = clip;
      }
      const image = await cdp.send('Page.captureScreenshot', params);
      const file = path.join(shots.dir, 'live-' + name + '.png');
      fs.writeFileSync(file, Buffer.from(image.data, 'base64'));
      shots.made.push(path.basename(file));
    },
  };
  return screen;
}

const chipOf = (screen, label, wanted) => until(label, async () => (await screen.chips()).find(wanted), 20_000, 150);
const noChip = (screen, label, unwanted) => until(label, async () => !(await screen.chips()).some(unwanted), 20_000, 150);
const lastBubble = (screen, label, wanted) => until(label, async () => { const bubble = (await screen.bubbles()).filter(b => !b.steering).at(-1); return bubble && wanted(bubble) ? bubble : null; }, 20_000, 150);

// One run of the app. The conversation page is opened at once; the side panel and web pages on demand.
async function withApp(ctx, env, body) {
  const { project, profile } = ctx;
  const port = await A.reservePort();
  const linesBefore = hostLog(profile).length;
  const record = startApp(project, profile, port, env);
  const open = [];
  let result;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    const attach = async (wanted, label, timeout = 20_000) => until(label, async () => {
      const target = (await H.listTargets(port)).find(item => item.webSocketDebuggerUrl && wanted(item));
      if (!target) return null;
      const cdp = await H.Cdp.connect(target.webSocketDebuggerUrl, port);
      open.push(cdp);
      return { cdp, target };
    }, timeout, 200);
    const extensionScreen = async (url, label) => {
      const { cdp } = await attach(item => item.url.startsWith(url), label);
      // Keys and focus reach the page without its window being in front of anything.
      await cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
      return screenOf(cdp, ctx.shots);
    };
    await H.openTab(port, A.CONVERSATION);
    const conv = await extensionScreen(A.CONVERSATION, 'Conversation page');
    const ai = async () => (await A.stateOf(conv.cdp)).ai;
    // The account and the models of the echo provider are reported a moment after the start: a
    // message sent before that is refused.
    const ready = await until('Echo provider', async () => {
      const s = await ai();
      return s.workspace && s.provider && s.model && (s.models || []).some(model => model.id === s.model)
        && (s.providers || []).some(item => item.provider === s.provider && item.connected) ? s : null;
    }, 30_000, 400);
    const command = body_ => A.commandOf(conv.cdp, body_);
    const session = async () => (await ai()).session || null;
    // Chromium brings back the tabs of the run before (and the host may open a start tab): every
    // run begins with this conversation page alone, once the number of tabs has stopped changing.
    const own = await conv.evaluate('chrome.tabs.getCurrent().then(tab => tab.id)');
    const counted = { last: -1, same: 0 };
    await until('Tabs of the start', async () => {
      const count = await conv.evaluate('chrome.tabs.query({}).then(tabs => tabs.length)');
      counted.same = count === counted.last ? counted.same + 1 : 0;
      counted.last = count;
      return counted.same >= 3;
    }, 20_000, 350);
    await conv.evaluate('chrome.tabs.query({}).then(tabs => chrome.tabs.remove(tabs.filter(tab => tab.id !== ' + own + ').map(tab => tab.id)))');
    await until('Conversation page alone', async () => await conv.evaluate('chrome.tabs.query({}).then(tabs => tabs.length)') === 1, 10_000, 200);
    const tabsApi = expression => conv.evaluate('chrome.tabs.query({}).then(async tabs => { ' + expression + ' })');
    let panel = null;
    const app = {
      port, conv, ai, command, session,
      SEND: { type: 'ai_send', provider: ready.provider, model: ready.model },
      lastRow: async () => { const s = await session(); return s ? s.last_row_id : null; },
      idle: (before = null) => until('Run finished', async () => {
        const s = await session();
        return s && s.status === 'idle' && s.last_row_id !== null && s.last_row_id !== before ? s : null;
      }, 90_000, 400),
      rows: async id => {
        const rows = [];
        let after = null;
        for (;;) {
          const reply = await command({ type: 'ai_session_rows', conversation_id: id, after, limit: 500 });
          check(reply.ok && Array.isArray(reply.rows), 'Rows: ' + JSON.stringify(reply).slice(0, 300));
          rows.push(...reply.rows);
          if (!reply.more || !reply.rows.length) return rows;
          after = reply.rows[reply.rows.length - 1].id;
        }
      },
      // A web page in a tab of its own (it becomes the active tab), with a debugger on it.
      web: async url => {
        await H.openTab(port, url);
        const { cdp } = await attach(item => item.type === 'page' && item.url === url, 'Test page ' + url);
        return cdp;
      },
      // The side panel of the window. chrome.sidePanel.open wants a user gesture: the debugger gives one.
      panel: async () => {
        if (panel) return panel;
        const opened = await conv.evaluate(`(async () => {
          try { const current = await chrome.windows.getCurrent(); await chrome.sidePanel.open({ windowId: current.id }); return ''; }
          catch (error) { return String(error && error.message || error); }
        })()`, { gesture: true });
        check(opened === '', 'chrome.sidePanel.open: ' + opened);
        panel = await extensionScreen(SIDEPANEL, 'Side panel');
        await until('Side panel connected', async () => await panel.count('[data-role="connection"]') === 0 && await panel.count(SELECT.prompt + ':not([disabled])') === 1, 20_000);
        return panel;
      },
      tabs: {
        // Makes a tab the active one of its window. The window is not brought to the front.
        activate: url => tabsApi('const tab = tabs.find(t => t.url.startsWith(' + q(url) + ')); if (!tab) return false; await chrome.tabs.update(tab.id, { active: true }); return true;'),
        remove: url => tabsApi('const tab = tabs.find(t => t.url.startsWith(' + q(url) + ')); if (!tab) return false; await chrome.tabs.remove(tab.id); return true;'),
        active: () => conv.evaluate('chrome.tabs.query({ active: true, currentWindow: true }).then(tabs => tabs[0] ? tabs[0].url : null)'),
      },
    };
    result = await body(app);
  } finally {
    for (const cdp of open) cdp.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
  const added = hostLog(profile).slice(linesBefore);
  check(added.length && /clean shutdown/.test(added[added.length - 1]), 'naru-host.log does not end with "clean shutdown": ' + added.slice(-3).join(' | '));
  // Whether the host opened its own window or Chromium had tabs first (then the side panel and the
  // service worker reach the host only through the request context the host keeps for them).
  const first = added.filter(line => /^first window (\(|skipped)/.test(line)).pop() || '';
  ctx.report.hostWindows.push(/skipped/.test(first) ? 'skipped (tabs were there first)' : first ? 'opened by the host' : 'unknown');
  return result;
}

const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');
const answerOf = rows => textOf(rows.filter(row => row.role === 'assistant').at(-1) || {});
const metadataOf = rows => rows.filter(row => row.role === 'user-message-metadata');
// The attachments of the message with this text ([] when no metadata row stands before it).
function attachedTo(rows, text) {
  const at = rows.findLastIndex(row => row.role === 'user' && textOf(row) === text);
  check(at >= 0, 'No user row "' + text + '": ' + rows.map(r => r.role).join(','));
  return at > 0 && rows[at - 1].role === 'user-message-metadata' ? rows[at - 1].attachments : [];
}
const sessionDir = (profile, id) => {
  const root = path.join(profile, 'naru', 'ai', 'sessions');
  const name = fs.readdirSync(root).find(entry => entry.endsWith('_' + id));
  check(name, 'No session folder for ' + id);
  return path.join(root, name);
};
const storedSession = (profile, id) => JSON.parse(fs.readFileSync(path.join(sessionDir(profile, id), 'session.json'), 'utf8'));
// Equal as JSON values, whatever the order of the keys.
const sorted = value => (Array.isArray(value) ? value.map(sorted)
  : value && typeof value === 'object' ? Object.fromEntries(Object.keys(value).sort().map(key => [key, sorted(value[key])])) : value);
const same = (a, b) => JSON.stringify(sorted(a)) === JSON.stringify(sorted(b));
const show = value => JSON.stringify(value);

// The tab of the test page with this address, as the core lists it.
async function tabAt(command, url) {
  return until('Tab in ai_context_tabs: ' + url, async () => {
    const reply = await command({ type: 'ai_context_tabs' });
    check(reply.ok && Array.isArray(reply.tabs), 'ai_context_tabs: ' + JSON.stringify(reply).slice(0, 300));
    return reply.tabs.find(tab => tab.url === url) || null;
  }, 20_000, 300);
}

// The conversation page has drawn this conversation as the one it shows. The state reaches a screen a moment
// after the answer to a command, and what is attached belongs to the conversation the screen shows.
const shownOn = (screen, id) => until('Conversation on the screen', () => screen.evaluate(
  '!!document.querySelector(' + q('[data-role="conversation-list"] li[data-id="' + id + '"] [aria-current="true"]') + ')'), 15_000, 150);

const selectText = web => web.evaluate('(() => { if (document.activeElement) document.activeElement.blur(); const r = document.createRange(); r.selectNodeContents(document.querySelector("#text")); const s = getSelection(); s.removeAllRanges(); s.addRange(r); })()');

// Removes a folder this test made: only directly below .tools/smoke, never a link.
function removeOwn(root, folder) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !/^r5-live-[A-Za-z0-9-]+$/.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

// ---- panel: the tab the side panel is beside, and what is selected there -------------------------

async function stagePanel(ctx) {
  const { fx, report, profile } = ctx;
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach' }, async app => {
    const { ai, command } = app;
    const [urlA, urlB, urlB2, urlC] = [fx.page(1), fx.page(2), fx.page(4), fx.page(3)];
    const webA = await app.web(urlA);
    const tabA = await tabAt(command, urlA);
    const panel = await app.panel();
    const current = c => c.kind === 'current-tab';
    if (ctx.regionOnly) {
      await chipOf(panel, 'Automatic chip of the current tab', c => current(c) && c.label === TITLES[1]);
      await checkRegion(app, panel, webA, report);
      return;
    }

    // What the side panel is told of its window.
    const active = await panel.evaluate('chrome.tabs.query({ active: true, currentWindow: true }).then(tabs => tabs.map(tab => [tab.url, tab.title]))');
    check(same(active, [[urlA, TITLES[1]]]), 'chrome.tabs.query from the side panel: ' + show(active));
    report.checks.panelSeesActiveTab = true;

    // (1) The tab the panel is beside is a chip without anything being pressed.
    const chip = await chipOf(panel, 'Automatic chip of the current tab', c => current(c) && c.label === TITLES[1]);
    check(chip.sub === fx.host && chip.tip === CURRENT_TIP && chip.remove === TITLES[1] + ' 문맥에서 빼기' && chip.inside, 'Chip of the current tab: ' + show(chip));
    check(await panel.disabled(SELECT.send) === true, 'A tab chip alone opens the send button');
    await panel.shot('01-panel-current-tab-chip');
    await panel.say('이 페이지를 봐 주세요');
    await app.idle();
    const id = (await ai()).workspace.active_id;
    let rows = await app.rows(id);
    const first = attachedTo(rows, '이 페이지를 봐 주세요');
    check(same(first.map(a => ({ ...a, id: 0 })), [{ id: 0, type: 'tab', name: TITLES[1], url: urlA, targetId: tabA.target_id, current: true }]), 'Attachments of the first message: ' + show(first));
    const record = storedSession(profile, id);
    check(record.active_tab === tabA.target_id && same(record.tabs.map(t => [t.target_id, t.ownership, t.source]), [[tabA.target_id, 'borrowed', 'attachment']]),
      'Tab table: ' + show([record.active_tab, record.tabs]));
    check(answerOf(rows) === [ANSWER, '', '- page: ' + TITLES[1] + ' ' + urlA].join('\n'), 'Answer to the first message:\n' + answerOf(rows));
    const bubble = await lastBubble(panel, 'Chip above the bubble', b => b.chips.length === 1);
    check(bubble.text === '이 페이지를 봐 주세요' && same(bubble.chips.map(c => [c.kind, c.label, c.sub, c.href]), [['tab', TITLES[1], fx.host, urlA]]), 'Bubble of the first message: ' + show(bubble));
    await until('Answer on the screen', async () => (await panel.text('[data-role="session-answer-text"]') || '').includes(TITLES[1]), 15_000);
    await chipOf(panel, 'The automatic chip after the message', c => current(c) && c.label === TITLES[1]);
    await panel.shot('02-panel-first-message');
    report.checks.currentTabMessage = true;

    // (2) The chip removed: the message goes without the tab, and the tab is not attached again.
    await panel.click(SELECT.chip + '[data-kind="current-tab"] [data-role="attach-remove"]');
    await noChip(panel, 'The chip is gone', current);
    let before = await app.lastRow();
    await panel.say('칩 없이 보냅니다');
    await app.idle(before);
    rows = await app.rows(id);
    check(metadataOf(rows).length === 1 && attachedTo(rows, '칩 없이 보냅니다').length === 0, 'A metadata row was written without a chip: ' + rows.map(r => r.role).join(','));
    check(answerOf(rows).trim() === ANSWER, 'Answer without attachments:\n' + answerOf(rows));
    // The tab changes its title: its chip stays away.
    await webA.evaluate('document.title = ' + q(TITLES[1] + ' (바뀜)'));
    await delay(1200);
    check(!(await panel.chips()).some(current), 'The removed chip came back when its tab was updated');
    report.checks.chipRemoved = true;

    // The chip follows the tabs of the window: another tab comes to the front.
    const webB = await app.web(urlB);
    const tabB = await tabAt(command, urlB);
    const long = await chipOf(panel, 'Chip of the tab that was opened', c => current(c) && c.label === TITLES[2]);
    check(long.cut && long.inside && long.sub === fx.host, 'A long title is not cut inside its chip: ' + show(long));
    check(await panel.evaluate('document.documentElement.scrollWidth <= document.documentElement.clientWidth'), 'The side panel scrolls sideways with a long title');
    await panel.shot('03-panel-long-title-chip', [SELECT.composer]);
    // onUpdated: the title, then the address.
    await webB.evaluate('document.title = "R5 둘째 (제목 바뀜)"');
    await chipOf(panel, 'Chip follows the title', c => current(c) && c.label === 'R5 둘째 (제목 바뀜)');
    await webB.evaluate('location.href = ' + q(urlB2));
    await chipOf(panel, 'Chip follows the address', c => current(c) && c.label === TITLES[4]);
    check((await tabAt(command, urlB2)).target_id === tabB.target_id, 'The tab got another target id by going to another page');
    // onActivated: back on the tab whose chip was removed, and on a page of the extension.
    await app.tabs.activate(urlA);
    await noChip(panel, 'No chip on the tab whose chip was removed', current);
    await app.tabs.activate(A.CONVERSATION);
    await delay(600);
    check(!(await panel.chips()).some(current), 'A page of the extension became a chip');
    await app.tabs.activate(urlB2);
    await chipOf(panel, 'Chip is back with its tab', c => current(c) && c.label === TITLES[4]);
    // onRemoved: the tab in front is closed.
    await app.web(urlC);
    await chipOf(panel, 'Chip of the third tab', c => current(c) && c.label === TITLES[3]);
    await app.tabs.remove(urlC);
    const frontUrl = await until('Another tab in front', async () => { const url = await app.tabs.active(); return url && url !== urlC ? url : null; }, 10_000, 200);
    if (frontUrl === urlB2) await chipOf(panel, 'Chip after the tab was closed', c => current(c) && c.label === TITLES[4]);
    else await noChip(panel, 'No chip after the tab was closed', current);
    report.notes.push('After the active tab was closed the browser put ' + (frontUrl === urlB2 ? 'the tab before it' : frontUrl) + ' in front.');
    await app.tabs.activate(urlB2);
    await chipOf(panel, 'Chip of the tab in front', c => current(c) && c.label === TITLES[4]);
    report.checks.chipFollowsTabs = true;

    // (3) What is selected in the page becomes a chip when the pointer comes into the panel.
    const selection = c => c.kind === 'selection';
    const count = Array.from(SELECTED).length;
    await panel.pointerLeave();
    await selectText(webB);
    await delay(300);
    check(!(await panel.chips()).some(selection), 'A selection chip without the pointer or the focus coming to the panel');
    await panel.pointerEnter();
    const picked = await chipOf(panel, 'Selection chip (pointer)', selection);
    check(picked.label === '선택한 글 · ' + count + '자' && picked.tip === SELECTED && picked.remove === '선택한 글 빼기' && picked.badge === '', 'Selection chip: ' + show(picked));
    check(same((await panel.chips()).map(c => c.kind), ['current-tab', 'selection']), 'Order of the chips: ' + show((await panel.chips()).map(c => c.kind)));
    await panel.shot('04-panel-selection-chip', [SELECT.composer]);
    before = await app.lastRow();
    await panel.say('선택한 글을 봐 주세요');
    await app.idle(before);
    rows = await app.rows(id);
    const third = attachedTo(rows, '선택한 글을 봐 주세요');
    check(same(third.map(a => [a.type, a.type === 'tab' ? a.targetId : a.sourceKind, a.type === 'tab' ? a.current : a.text]),
      [['tab', tabB.target_id, true], ['selection', 'document', SELECTED]]), 'Attachments with a selection: ' + show(third));
    // Not the first message any more: the tab is one the user pointed at. The selection is the sentence alone.
    check(answerOf(rows) === [ANSWER, '', '- tab 1: ' + tabB.target_id, '- selection 1: (document) ' + SELECTED].join('\n'), 'Answer with a selection:\n' + answerOf(rows));
    const selBubble = await lastBubble(panel, 'Bubble with a selection chip', b => b.chips.length === 2);
    check(same(selBubble.chips.map(c => [c.kind, c.label]), [['tab', TITLES[4]], ['selection', SELECTED]]), 'Bubble with a selection: ' + show(selBubble));
    // The text that was sent is not attached again while it stays selected ...
    await noChip(panel, 'The selection chip went with the message', selection);
    await panel.pointerLeave();
    await panel.pointerEnter();
    await delay(900);
    check(!(await panel.chips()).some(selection), 'The same selection was attached again after it was sent');
    // ... a selection inside a text field is read when the composer takes the focus ...
    await webB.evaluate('(() => { const i = document.querySelector("#field"); i.focus(); i.setSelectionRange(0, 5); })()');
    await panel.evaluate('document.querySelector(' + q(SELECT.prompt) + ').blur()');
    await panel.focus();
    const field = await chipOf(panel, 'Selection chip (focus)', selection);
    check(field.label === '선택한 글 · 5자' && field.tip === 'hello', 'Selection of a text field: ' + show(field));
    // ... and the selection of a password field is not: the chip is taken back.
    await webB.evaluate('(() => { const i = document.querySelector("#secret"); i.focus(); i.select(); })()');
    await panel.evaluate('document.querySelector(' + q(SELECT.prompt) + ').blur()');
    await panel.focus();
    await noChip(panel, 'No chip for a password field', selection);
    report.checks.selectionChip = true;
    await checkRegion(app, panel, webB, report);
    ctx.ids.panel = id;
  });
}

async function checkRegion(app, panel, web, report) {
  // Draw a closed lasso around the fixture paragraph in the active web tab.
  await panel.click(SELECT.add);
  await until('Page region in the attachment menu', async () => await panel.count(SELECT.addRegion) === 1);
  await panel.click(SELECT.addRegion);
  await until('Region overlay in the active web tab', () => web.evaluate('!!document.querySelector("[data-naru-region-picker]")'));
  const bounds = await web.evaluate(`(() => {
    const range = document.createRange();
    range.selectNodeContents(document.querySelector('#text'));
    const rect = range.getBoundingClientRect();
    return {
      left: Math.max(1, Math.floor(rect.left) - 4), top: Math.max(1, Math.floor(rect.top) - 4),
      right: Math.min(innerWidth - 1, Math.ceil(rect.right) + 4),
      bottom: Math.min(innerHeight - 1, Math.ceil(rect.bottom) + 4),
    };
  })()`);
  const { left, top, right, bottom } = bounds;
  check(right - left > 8 && bottom - top > 8, 'The fixture paragraph is outside the lasso viewport: ' + show(bounds));
  const pointer = (type, x, y, buttons) => web.send('Input.dispatchMouseEvent', {
    type, x, y, buttons, ...(type === 'mouseMoved' ? {} : { button: 'left', clickCount: 1 }),
  });
  await pointer('mousePressed', left, top, 1);
  await pointer('mouseMoved', right, top, 1);
  await pointer('mouseMoved', right, bottom, 1);
  await pointer('mouseMoved', left, bottom, 1);
  await pointer('mouseReleased', left, top, 0);
  const region = await chipOf(panel, 'Page region chip', chip => chip.kind === 'region');
  check(region.label === '선택한 영역' && region.tip.includes('선택한 영역의 요소'), 'Page region chip: ' + show(region));
  const before = await app.lastRow();
  await panel.say('선택한 영역을 봐 주세요');
  await app.idle(before);
  const id = (await app.ai()).workspace.active_id;
  const regionAttachments = attachedTo(await app.rows(id), '선택한 영역을 봐 주세요');
  const sentRegion = regionAttachments.find(item => item.type === 'selection' && item.selectionKind === 'region' && item.sourceKind === 'region');
  check(sentRegion?.elements?.some(element => element.selector === '#text' && element.text === SELECTED),
    'The sent region has no selected paragraph: ' + show(regionAttachments));
  await lastBubble(panel, 'The sent chip shows selected text', bubble => bubble.text === '선택한 영역을 봐 주세요'
    && bubble.chips.some(chip => chip.tip.includes(SELECTED)));
  report.checks.regionChip = true;
}

// ---- files: files, images, pasted text, what is refused ------------------------------------------

async function stageFiles(ctx) {
  const { fx, report, profile, files } = ctx;
  const staging = path.join(profile, 'naru', 'ai-staging');
  const staged = () => (fs.existsSync(staging) ? fs.readdirSync(staging) : []);
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach' }, async app => {
    const { ai, command } = app;
    const [urlA, urlB] = [fx.page(1), fx.page(2)];
    await app.web(urlB);
    const webA = await app.web(urlA);
    const [tabA, tabB] = [await tabAt(command, urlA), await tabAt(command, urlB)];
    const panel = await app.panel();
    const kinds = async () => (await panel.chips()).map(c => c.kind);
    const settled = label => until(label, async () => { const chips = await panel.chips(); return chips.every(c => c.status !== 'uploading') ? chips : null; }, 30_000, 150);
    const removeAll = async kind => {
      for (;;) {
        const left = await panel.evaluate('(() => { const b = document.querySelector(' + q(SELECT.chip + (kind ? '[data-kind="' + kind + '"]' : ':not([data-kind="current-tab"])') + ' [data-role="attach-remove"]') + '); if (!b) return false; b.click(); return true; })()');
        if (!left) return;
      }
    };
    check((await ai()).agent_settings && same((await ai()).agent_settings.attach, ATTACH_SETTINGS),
      'agent_settings.attach: ' + show((await ai()).agent_settings));
    // A conversation of its own, made with the button of the panel.
    if ((await ai()).workspace.active_id !== null) {
      const old = (await ai()).workspace.active_id;
      await panel.click(SELECT.newChat);
      await until('New conversation', async () => (await ai()).workspace.active_id !== old, 10_000, 300);
    }
    await chipOf(panel, 'Automatic chip', c => c.kind === 'current-tab' && c.label === TITLES[1]);
    check(staged().length === 0, 'The staging folder is not empty at the start: ' + staged().join(', '));

    // ---- every kind of chip in one message
    // "@" lists the other tab; Enter takes it.
    await panel.focus();
    await panel.insert('함께 볼 탭 @');
    await until('"@" menu', async () => await panel.count(SELECT.tabOption) === 1, 10_000);
    check(same(await panel.texts(SELECT.tabOption), [TITLES[2] + '\n' + fx.host]), '"@" menu of the panel: ' + show(await panel.texts(SELECT.tabOption)));
    const menuBox = await panel.evaluate(`(() => { const m = document.querySelector(${q(SELECT.tabMenu)}).getBoundingClientRect(), i = document.querySelector(${q(SELECT.prompt)}).getBoundingClientRect(); return { above: m.bottom <= i.top + 0.5, inside: m.left >= 0 && m.right <= innerWidth && m.top >= 0 }; })()`);
    check(menuBox.above && menuBox.inside, 'The tab list is not above the input: ' + show(menuBox));
    await panel.shot('05-panel-at-menu', [SELECT.composer, SELECT.tabMenu]);
    await panel.enter();
    await chipOf(panel, 'Chip of the mentioned tab', c => c.kind === 'tab' && c.label === TITLES[2]);
    check(await panel.value() === '함께 볼 탭 ' && await panel.count(SELECT.tabMenu) === 0, 'After a mention the input holds: ' + show(await panel.value()));
    await panel.clear();
    // The selection of the page.
    await panel.pointerLeave();
    await selectText(webA);
    await panel.pointerEnter();
    await chipOf(panel, 'Selection chip', c => c.kind === 'selection');
    // A long paste becomes a file.
    const pasted = await panel.paste({ text: PASTED });
    check(pasted.prevented === true, 'A paste of 5,000 characters was not taken over');
    let chip = await chipOf(panel, 'Chip of the pasted text', c => c.kind === 'pasted' && c.status === 'ready');
    check(chip.label === '붙여 넣은 글 · 5,000자' && chip.tip === PASTED_PREVIEW && chip.sub === '', 'Chip of a pasted text: ' + show(chip));
    check(await panel.value() === '', 'The pasted text is also in the input');
    // "추가" opens a menu above its button; "파일 첨부…" presses the file input.
    await panel.click(SELECT.add);
    await until('"추가" menu', async () => await panel.count(SELECT.addMenu) === 1, 5_000);
    check(same((await panel.texts(SELECT.addItems)).map(oneLine), [...ADD_ITEMS, '페이지 영역 선택']), 'Items of "추가": ' + show(await panel.texts(SELECT.addItems)));
    const addBox = await panel.evaluate(`(() => { const m = document.querySelector(${q(SELECT.addMenu)}).getBoundingClientRect(), b = document.querySelector(${q(SELECT.add)}).getBoundingClientRect(); return { above: m.bottom <= b.top, inside: m.left >= 0 && m.right <= innerWidth && m.top >= 0 }; })()`);
    check(addBox.above && addBox.inside, 'The "추가" menu is not above its button: ' + show(addBox));
    await panel.shot('06-panel-add-menu', [SELECT.composer, SELECT.addMenu]);
    // Without a user gesture the browser opens no file dialog: only the wiring is looked at.
    const pressed = await panel.evaluate(`(() => { let n = 0; const input = document.querySelector(${q(SELECT.fileInput)}); input.addEventListener('click', event => { n += 1; event.preventDefault(); }, { once: true }); document.querySelector(${q(SELECT.addFile)}).click(); return n; })()`);
    check(pressed === 1 && await panel.count(SELECT.addMenu) === 0, '"파일 첨부…" did not press the file input (' + pressed + ')');
    // (4) A text file and an image, as the file dialog hands them over.
    await panel.pick([files.memo, files.image]);
    await chipOf(panel, 'Chip of the image', c => c.kind === 'image' && c.status === 'ready');
    let chips = await settled('Uploads done');
    check(same(chips.map(c => c.kind), ['current-tab', 'tab', 'selection', 'pasted', 'text', 'image']), 'Order of the chips: ' + show(chips.map(c => c.kind)));
    const [memoChip, imageChip] = [chips[4], chips[5]];
    check(memoChip.label === '메모.txt' && memoChip.sub === '1KB' && memoChip.status === 'ready' && memoChip.remove === '메모.txt 첨부 빼기', 'Chip of a text file: ' + show(memoChip));
    check(imageChip.label === '그림.png' && imageChip.sub === '160×120' && imageChip.thumb && imageChip.thumb.blob && imageChip.thumb.loaded, 'Chip of an image: ' + show(imageChip));
    check(chips.every(c => c.inside), 'A chip leaves the panel: ' + show(chips.filter(c => !c.inside)));
    check(staged().length === 3, 'Staging folder with three uploads: ' + staged().join(', '));
    await panel.shot('07-panel-chip-row-all-kinds');
    await panel.shot('08-panel-chip-row-all-kinds-close', [SELECT.composer]);
    await panel.dark(true);
    await panel.shot('09-panel-chip-row-dark', [SELECT.composer]);
    await panel.click(SELECT.add);
    await until('"추가" menu', async () => await panel.count(SELECT.addMenu) === 1, 5_000);
    await panel.shot('10-panel-add-menu-dark', [SELECT.composer, SELECT.addMenu]);
    await panel.click(SELECT.add);
    await panel.dark(false);

    await panel.say('이 자료를 모두 봐 주세요');
    await app.idle();
    const id = (await ai()).workspace.active_id;
    let rows = await app.rows(id);
    let attached = attachedTo(rows, '이 자료를 모두 봐 주세요');
    check(same(attached.map(a => [a.type, a.type === 'selection' ? a.text : a.name]), [['tab', TITLES[1]], ['tab', TITLES[2]], ['selection', SELECTED], ['file', '붙여넣은-글.txt'], ['file', '메모.txt'], ['file', '그림.png']]),
      'Attachments of the message with everything: ' + show(attached));
    check(attached[0].current === true && attached[1].current === undefined && attached[1].targetId === tabB.target_id, 'Tabs of the message: ' + show(attached.slice(0, 2)));
    check(same(attached[3].pastedText, { characterCount: 5000, preview: PASTED_PREVIEW }) && attached[3].path === './attachments/붙여넣은-글.txt' && attached[3].mimeType === 'text/plain',
      'pastedText: ' + show(attached[3]));
    check(attached[4].path === './attachments/메모.txt' && attached[4].size === Buffer.byteLength(MEMO) && attached[5].path === './attachments/그림.png' && attached[5].mimeType === 'image/png',
      'Files of the message: ' + show(attached.slice(4)));
    const dir = sessionDir(profile, id);
    check(fs.readFileSync(path.join(dir, 'attachments', '붙여넣은-글.txt'), 'utf8') === PASTED && fs.readFileSync(path.join(dir, 'attachments', '메모.txt'), 'utf8') === MEMO
      && fs.readFileSync(path.join(dir, 'attachments', '그림.png')).equals(fs.readFileSync(files.image)), 'The files in attachments\\ are not what was sent');
    check(staged().length === 0, 'The staging folder is not empty after the message: ' + staged().join(', '));
    check(answerOf(rows) === [ANSWER, '',
      '- file 1: ./attachments/붙여넣은-글.txt => 붙여 넣은 긴 글의 첫 줄', '- file 2: ./attachments/메모.txt => 첫 줄', '- file 3: ./attachments/그림.png => image/png',
      '- page: ' + TITLES[1] + ' ' + urlA, '- tab 1: ' + tabB.target_id, '- selection 1: (document) ' + SELECTED].join('\n'), 'Answer to the message with everything:\n' + answerOf(rows));
    // The screen: the chips above the bubble, the image from the session folder.
    let bubble = await lastBubble(panel, 'Bubble with every chip', b => b.chips.length === 6 && b.chips[5].image && b.chips[5].image.loaded);
    check(same(bubble.chips.map(c => [c.kind, c.label]), [['tab', TITLES[1]], ['tab', TITLES[2]], ['selection', SELECTED], ['pasted', '붙여 넣은 글 · 5,000자'], ['file', '메모.txt'], ['file', '그림.png']]),
      'Chips above the bubble: ' + show(bubble.chips.map(c => [c.kind, c.label])));
    check(bubble.chips[5].image.src.includes('/v1/session-file?') && bubble.chips[5].href === bubble.chips[5].image.src && bubble.chips[3].tip === PASTED_PREVIEW, 'Image and pasted chips of the bubble: ' + show(bubble.chips.slice(3)));
    check(await panel.evaluate('document.documentElement.scrollWidth <= document.documentElement.clientWidth'), 'The panel scrolls sideways with chips above a bubble');
    chips = await panel.chips();
    check(same(chips.map(c => c.kind), ['current-tab']), 'Chips after the message: ' + show(chips.map(c => c.kind)));
    await panel.shot('11-panel-bubble-chips-image');
    await panel.dark(true);
    await panel.shot('12-panel-bubble-chips-dark');
    await panel.dark(false);
    report.checks.everyKindInOneMessage = true;
    // A screen fetches rows in pages. The row of the attachments can end one page and its message begin the next.
    const metaAt = rows.findIndex(row => row.role === 'user-message-metadata');
    const pageOne = await command({ type: 'ai_session_rows', conversation_id: id, after: metaAt > 0 ? rows[metaAt - 1].id : null, limit: 1 });
    check(pageOne.ok && pageOne.more === true && pageOne.rows.length === 1 && pageOne.rows[0].role === 'user-message-metadata', 'A page that ends with the metadata row: ' + show(pageOne).slice(0, 300));
    const pageTwo = await command({ type: 'ai_session_rows', conversation_id: id, after: pageOne.rows[0].id, limit: 1 });
    check(pageTwo.ok && pageTwo.rows.length === 1 && pageTwo.rows[0].role === 'user' && textOf(pageTwo.rows[0]) === '이 자료를 모두 봐 주세요', 'The page after the metadata row: ' + show(pageTwo).slice(0, 300));
    report.checks.rowsSplitOverPages = true;
    ctx.ids.files = id;

    // (5) Two files of one Korean name.
    await panel.pick([files.twinA, files.twinB]);
    await until('Two chips of one name', async () => (await panel.chips()).filter(c => c.label === '이름.txt' && c.status === 'ready').length === 2, 20_000, 150);
    let before = await app.lastRow();
    await panel.say('같은 이름의 파일 둘');
    await app.idle(before);
    rows = await app.rows(id);
    attached = attachedTo(rows, '같은 이름의 파일 둘').filter(a => a.type === 'file');
    check(attached.length === 2 && attached[0].path === './attachments/이름.txt' && attached[1].path === './attachments/이름-' + attached[1].id + '.txt' && /^[0-9a-f]{12}$/.test(attached[1].id),
      'Paths of two files of one name: ' + show(attached.map(a => a.path)));
    check(fs.readFileSync(path.join(dir, attached[0].path), 'utf8') === '하나' && fs.readFileSync(path.join(dir, attached[1].path), 'utf8') === '둘', 'The two files of one name are not what was sent');
    report.checks.sameName = true;

    // (6) Paste: 4,999 characters stay text, an image alone becomes a chip, an image with text stays text.
    await panel.clear();
    const under = await panel.paste({ text: PASTED.slice(0, 4999) });
    check(under.prevented === false && same(await kinds(), ['current-tab']), 'A paste of 4,999 characters: ' + show([under, await kinds()]));
    const pixel = { name: 'image.png', base64: fs.readFileSync(files.image2).toString('base64') };
    const both = await panel.paste({ text: '그림과 함께 온 글', image: pixel });
    check(both.files === 1 && both.prevented === false && same(await kinds(), ['current-tab']), 'A paste of an image with text: ' + show([both, await kinds()]));
    const alone = await panel.paste({ image: { ...pixel, name: '' } });
    check(alone.files === 1 && alone.prevented === true, 'A paste of an image alone: ' + show(alone));
    chip = await chipOf(panel, 'Chip of a pasted image', c => c.kind === 'image' && c.status === 'ready');
    check(chip.label === 'image.png' && chip.sub === '96×96' && chip.thumb.loaded && staged().length === 1, 'Chip of a pasted image: ' + show(chip));
    // The chip removed: what was uploaded for it is deleted.
    await removeAll('image');
    await until('Upload of a removed chip deleted', () => staged().length === 0, 10_000, 200);
    // A long paste alone is a message: the row has no text, the screen no empty bubble.
    await panel.paste({ text: PASTED });
    await chipOf(panel, 'Chip of the pasted text', c => c.kind === 'pasted' && c.status === 'ready');
    check(await panel.disabled(SELECT.send) === false, 'A pasted text alone does not open the send button');
    before = await app.lastRow();
    await panel.send();
    await app.idle(before);
    rows = await app.rows(id);
    const lastUser = rows.findLastIndex(row => row.role === 'user');
    check(textOf(rows[lastUser]) === '' && rows[lastUser - 1].role === 'user-message-metadata' && rows[lastUser - 1].attachments.some(a => a.pastedText && a.pastedText.characterCount === 5000),
      'The message of a pasted text alone: ' + show(rows.slice(lastUser - 1, lastUser + 1)));
    bubble = await lastBubble(panel, 'Chips without a bubble', b => b.chips.some(c => c.kind === 'pasted'));
    check(bubble.bubble === false && bubble.text === null, 'A message without text has a bubble: ' + show(bubble));
    await panel.shot('13-panel-attachment-only-message');
    report.checks.paste = true;

    // Drop: a file is attached, a folder is not: the page gets no path of it, so the note points at the menu.
    check(await panel.drop([files.note]) === true, 'The composer shows no drop mark while a file is dragged over it');
    await chipOf(panel, 'Chip of a dropped file', c => c.kind === 'text' && c.label === '노트.md' && c.status === 'ready');
    check(await panel.note() === '', 'A note after a file was dropped: ' + await panel.note());
    await panel.drop([files.folder, files.memo]);
    await chipOf(panel, 'Chip of the file dropped with a folder', c => c.label === '메모.txt' && c.status === 'ready');
    check(await panel.note() === FOLDER_DROPPED, 'Note after a folder was dropped: ' + await panel.note());
    check(!(await panel.chips()).some(c => c.kind === 'folder'), 'A dropped folder became a chip');
    await panel.shot('14-panel-folder-dropped', [SELECT.composer]);
    await removeAll();
    await until('Uploads of removed chips deleted', () => staged().length === 0, 10_000, 200);
    report.checks.drop = true;

    // (10) What is refused before anything is uploaded; what can be taken is attached.
    await panel.pick([files.zip, files.otherOffice, files.video, files.empty, files.dotfile, files.big, files.good]);
    await chipOf(panel, 'Chip of the one file that is taken', c => c.label === '좋은파일.md' && c.status === 'ready');
    const refusals = ['자료.zip: ' + UNSUPPORTED, '목록.xls: Excel 파일은 .xlsx 형식으로 저장한 뒤 첨부해 주세요.', '영상.mp4: 동영상은 아직 첨부할 수 없습니다.',
      '빈파일.txt: 비어 있는 파일입니다.', '.env: ' + UNSUPPORTED, '큰파일.txt: 파일은 32MB까지 첨부할 수 있습니다.'].join(NL);
    check(await panel.note() === refusals, 'Refusals:\n' + await panel.note() + '\n--- expected:\n' + refusals);
    check(same(await kinds(), ['current-tab', 'text']) && staged().length === 1, 'After the refusals: ' + show([await kinds(), staged()]));
    await panel.shot('15-panel-refusals');
    // A file the screen lets through and the core refuses: the reason stands in the chip, in full.
    await panel.pick([files.broken, files.longName]);
    chip = await chipOf(panel, 'Failed chip', c => c.status === 'failed');
    check(chip.label === '깨진글.txt' && !chip.cut && chip.sub === 'UTF-8로 읽히는 글 파일만 첨부할 수 있습니다.' && chip.tip === '깨진글.txt: ' + chip.sub && chip.inside, 'Failed chip: ' + show(chip));
    const reason = await panel.evaluate(`(() => { const s = document.querySelector('${SELECT.chip}[data-status="failed"] [data-role="attach-sub"]'); return { cut: s.scrollWidth > s.clientWidth + 1, lines: Math.round(s.getBoundingClientRect().height / parseFloat(getComputedStyle(s).lineHeight || '16')) }; })()`);
    check(reason.cut === false, 'The reason of a failed upload is cut: ' + show(reason));
    // A file that is named a PDF and is none: the screen goes by the name, the core by the first bytes.
    await panel.pick([files.fakePdf]);
    chip = await chipOf(panel, 'Failed chip of what is no PDF', c => c.label === '가짜.pdf' && c.status === 'failed');
    check(chip.sub === NOT_A_PDF && chip.tip === '가짜.pdf: ' + NOT_A_PDF && chip.inside, 'Chip of a file that is no PDF: ' + show(chip));
    await panel.click(SELECT.chip + '[data-kind="pdf"][data-status="failed"] [data-role="attach-remove"]');
    await noChip(panel, 'Chip of what is no PDF removed', c => c.label === '가짜.pdf');
    chip = await chipOf(panel, 'Chip of a long name', c => c.label.startsWith('이름이 아주') && c.status === 'ready');
    check(chip.cut && chip.inside && chip.tip === path.basename(files.longName), 'A long file name is not cut inside its chip: ' + show(chip));
    check((await ai()).error === '', 'A refused upload is in ai.error: ' + (await ai()).error);
    await panel.shot('16-panel-failed-chip', [SELECT.composer]);
    await panel.dark(true);
    await panel.shot('17-panel-failed-chip-dark', [SELECT.composer]);
    await panel.dark(false);
    report.checks.refusedFiles = true;

    // A message the core refuses keeps its chips and its text. The upload of 좋은파일.md is taken
    // away behind the screen, as it is when a first message failed after its files were moved.
    const lost = staged().find(entry => fs.existsSync(path.join(staging, entry, '좋은파일.md')));
    check(lost && (await command({ type: 'ai_attachment_discard', ids: [lost] })).ok, 'Could not discard the upload of 좋은파일.md');
    const chipsBefore = (await panel.chips()).map(c => [c.kind, c.label, c.status]);
    before = await app.lastRow();
    await panel.say('없어진 파일과 함께 보냅니다');
    await until('The refusal of the core on the screen', async () => await panel.text(SELECT.error) === FILE_GONE, 10_000);
    check(same((await panel.chips()).map(c => [c.kind, c.label, c.status]), chipsBefore) && await panel.value() === '없어진 파일과 함께 보냅니다' && await app.lastRow() === before,
      'A refused message lost its chips or its text: ' + show([await panel.chips(), await panel.value()]));
    await panel.shot('18-panel-refused-message');
    // With the chip of the lost file removed the same message goes.
    await panel.click(SELECT.chip + '[data-kind="text"][data-status="ready"] [data-role="attach-remove"]');
    await until('Chip of the lost file removed', async () => !(await panel.chips()).some(c => c.label === '좋은파일.md'), 5_000);
    await panel.send();
    await app.idle(before);
    rows = await app.rows(id);
    attached = attachedTo(rows, '없어진 파일과 함께 보냅니다');
    check(same(attached.map(a => [a.type, a.name]), [['tab', TITLES[1]], ['file', path.basename(files.longName)]]), 'The message after the lost file was removed: ' + show(attached.map(a => [a.type, a.name])));
    await until('The refusal is gone', async () => await panel.count(SELECT.error) === 0, 5_000);
    await removeAll();
    report.checks.refusedMessageKeepsChips = true;

    // The limit: 32 things in a message. The tab is one of them, so 31 of 33 files are taken.
    await panel.pick(files.many);
    chips = await until('31 files attached', async () => { const all = await panel.chips(); return all.filter(c => c.kind === 'text' && c.status === 'ready').length === 31 ? all : null; }, 60_000, 300);
    check(chips.length === 32 && chips.every(c => c.inside), 'Chips at the limit: ' + chips.length);
    // So many chips scroll inside the composer: the conversation keeps most of the panel.
    check(await panel.evaluate('document.querySelector(' + q(SELECT.composer) + ').getBoundingClientRect().height < innerHeight / 3'), 'The composer takes the panel with 32 chips');
    check(await panel.note() === ['f32.txt', 'f33.txt'].map(name => name + ': 첨부는 한 메시지에 32개까지 붙일 수 있습니다.').join(NL), 'Note at the limit: ' + await panel.note());
    await panel.shot('19-panel-32-chips');
    before = await app.lastRow();
    await panel.say('서른두 개를 보냅니다');
    await app.idle(before);
    rows = await app.rows(id);
    attached = attachedTo(rows, '서른두 개를 보냅니다');
    check(attached.length === 32 && attached.filter(a => a.type === 'file').length === 31 && staged().length === 0, 'A message at the limit: ' + attached.length + ' attachments, staged ' + staged().length);
    check(answerOf(rows).split('\n').filter(line => /^- file \d+: .* => 파일 \d+$/.test(line)).length === 31, 'The model did not read 31 files:\n' + answerOf(rows));
    report.checks.limit = true;

    // A message of more than 20 lines is cut; "더 보기" opens it and "접기" closes it again.
    const lines = Array.from({ length: 30 }, (_, n) => (n + 1) + '번째 줄입니다.').join('\n');
    await removeAll('current-tab');
    before = await app.lastRow();
    await panel.say(lines);
    await app.idle(before);
    await lastBubble(panel, 'Long bubble', b => b.text === lines);
    const fold = () => panel.evaluate(`(() => {
      const wrap = [...document.querySelectorAll('[data-role="session-user"]')].at(-1);
      const text = wrap.querySelector('[data-role="session-user-text"]'), more = wrap.querySelector('[data-role="session-user-more"]');
      // The text has 30 short lines: the height of all of it divided by 30 is the height of a line.
      return { more: more ? more.textContent : null, open: more ? more.getAttribute('aria-expanded') : null, lines: Math.round(text.clientHeight / (text.scrollHeight / 30)), cut: text.scrollHeight > text.clientHeight + 1 };
    })()`);
    let folded = await fold();
    check(folded.more === '더 보기' && folded.open === 'false' && folded.lines === 20 && folded.cut, 'A long message is not cut at 20 lines: ' + show(folded));
    await panel.evaluate(`[...document.querySelectorAll('[data-role="session-user"]')].at(-1).scrollIntoView({ block: 'end' })`);
    await panel.shot('20-panel-long-message-folded');
    await panel.evaluate(`[...document.querySelectorAll('[data-role="session-user-more"]')].at(-1).click()`);
    folded = await fold();
    check(folded.more === '접기' && folded.open === 'true' && folded.lines === 30 && !folded.cut, 'A long message did not open: ' + show(folded));
    await panel.evaluate(`[...document.querySelectorAll('[data-role="session-user"]')].at(-1).scrollIntoView({ block: 'start' })`);
    await panel.shot('21-panel-long-message-unfolded');
    await panel.evaluate(`[...document.querySelectorAll('[data-role="session-user-more"]')].at(-1).click()`);
    check((await fold()).more === '더 보기', '"접기" did not close the message again');
    report.checks.longMessage = true;
  });
}

// ---- page: the conversation page, "@" and "열린 탭 추가…" -----------------------------------------

async function stagePage(ctx) {
  const { fx, report, profile } = ctx;
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach' }, async app => {
    const { ai, command, conv } = app;
    const urls = [fx.page(1), fx.page(2), fx.page(3)];
    const webA = await app.web(urls[0]);
    await app.web(urls[1]);
    await app.web(urls[2]);
    const tabs = [];
    for (const url of urls) tabs.push(await tabAt(command, url));
    check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'ai_new_conversation');
    await app.tabs.activate(A.CONVERSATION);
    await conv.ready();
    await shownOn(conv, (await ai()).workspace.active_id);
    const options = () => conv.evaluate(`[...document.querySelectorAll(${q(SELECT.tabOption)})].map(e => ({ title: e.querySelector('[data-role="tab-option-title"]').textContent, host: e.querySelector('[data-role="tab-option-host"]').textContent, active: e.classList.contains('is-active') }))`);
    const menuOf = async (label, titles) => {
      let last = null;
      try {
        return await until(label, async () => { last = await options(); return same(last.map(o => o.title), titles) ? last : null; }, 10_000, 150);
      } catch (error) {
        throw new CheckFailure(error.message + ': the list shows ' + show(last && last.map(o => o.title)) + ', the input holds ' + show(await conv.value()));
      }
    };
    // The conversation page is no page beside a tab: it has no automatic chip.
    await delay(800);
    check((await conv.chips()).length === 0, 'The conversation page has a chip without anything being attached: ' + show(await conv.chips()));

    // (9) "@" lists the open tabs; typing narrows the list; the arrows move, Enter takes.
    await conv.focus();
    const inputTop = () => conv.evaluate('Math.round(document.querySelector(' + q(SELECT.prompt) + ').getBoundingClientRect().top)');
    const topBefore = await inputTop();
    await conv.insert('@');
    let list = await menuOf('"@" menu with every tab', [TITLES[1], TITLES[2], TITLES[3]]);
    check(list.every(o => o.host === fx.host) && same(list.map(o => o.active), [true, false, false]), '"@" menu: ' + show(list));
    const box = await conv.evaluate(`(() => { const m = document.querySelector(${q(SELECT.tabMenu)}).getBoundingClientRect(), i = document.querySelector(${q(SELECT.prompt)}).getBoundingClientRect(); return { above: m.bottom <= i.top + 0.5, inside: m.top >= 0 }; })()`);
    check(box.above && box.inside && await inputTop() === topBefore, 'The tab list is not above the input, or it moved the input: ' + show([box, topBefore, await inputTop()]));
    await conv.shot('30-page-at-menu', [SELECT.composer, SELECT.tabMenu]);
    await conv.dark(true);
    await conv.shot('31-page-at-menu-dark', [SELECT.composer, SELECT.tabMenu]);
    await conv.dark(false);
    await conv.key('ArrowDown', 'ArrowDown', 40);
    await conv.key('ArrowDown', 'ArrowDown', 40);
    await conv.key('ArrowUp', 'ArrowUp', 38);
    check(same((await options()).map(o => o.active), [false, true, false]), 'The arrows did not move in the list: ' + show(await options()));
    await conv.insert('셋');
    await menuOf('List narrowed by what is typed', [TITLES[3]]);
    await conv.enter();
    await chipOf(conv, 'Chip of the tab taken with Enter', c => c.kind === 'tab' && c.label === TITLES[3]);
    check(await conv.value() === '' && await conv.count(SELECT.tabMenu) === 0, 'After Enter the input holds: ' + show(await conv.value()));

    // Korean composition while the list is open: the keys belong to the IME until the syllable is done.
    const rowBefore = await app.lastRow();
    await conv.insert('비교: @');
    await menuOf('"@" menu in the middle of a text', [TITLES[1], TITLES[2]]);
    await conv.cdp.send('Input.imeSetComposition', { text: 'ㄷ', selectionStart: 1, selectionEnd: 1 });
    await conv.cdp.send('Input.imeSetComposition', { text: '둘', selectionStart: 1, selectionEnd: 1 });
    await menuOf('List narrowed while a syllable is composed', [TITLES[2]]);
    // The listener is in place before a key is sent (an evaluation that was only started could lose the first key).
    await conv.evaluate(`(() => { window.__composingKeys = new Promise(resolve => { const got = []; const input = document.querySelector(${q(SELECT.prompt)}); const on = event => { got.push([event.key, event.isComposing, event.keyCode]); if (got.length === 2) { input.removeEventListener('keydown', on, true); resolve(got); } }; input.addEventListener('keydown', on, true); setTimeout(() => resolve(got), 3000); }); return null; })()`);
    await conv.key('Enter', 'Enter', 13);
    await conv.key('Process', 'Enter', 229);
    const keys = await conv.evaluate('window.__composingKeys');
    check(keys.length === 2 && keys.every(k => k[1] === true), 'Keys during a composition are not marked as composing: ' + show(keys));
    await delay(300);
    check(await conv.value() === '비교: @둘' && same((await conv.chips()).map(c => c.label), [TITLES[3]]) && await app.lastRow() === rowBefore,
      'Enter during a composition took a tab or sent the message: ' + show([await conv.value(), (await conv.chips()).map(c => c.label)]));
    await conv.insert('둘'); // the syllable is done
    await menuOf('List after the composition', [TITLES[2]]);
    check(await conv.value() === '비교: @둘', 'After the composition the input holds: ' + show(await conv.value()));
    await conv.key('Tab', 'Tab', 9);
    await chipOf(conv, 'Chip of the tab taken with Tab', c => c.kind === 'tab' && c.label === TITLES[2]);
    check(await conv.value() === '비교: ', 'After Tab the input holds: ' + show(await conv.value()));
    report.checks.mentionWithComposition = true;

    // Esc closes the list and it stays closed for that "@".
    await conv.insert('@');
    await menuOf('"@" menu again', [TITLES[1]]);
    await conv.key('Escape', 'Escape', 27);
    await until('List closed with Esc', async () => await conv.count(SELECT.tabMenu) === 0, 5_000);
    await conv.insert('첫');
    await delay(400);
    check(await conv.count(SELECT.tabMenu) === 0 && await conv.value() === '비교: @첫', 'The list came back after Esc: ' + show(await conv.value()));
    await conv.clear();

    // "추가" → "열린 탭 추가…" opens the same list; a click takes a tab.
    await conv.click(SELECT.add);
    await until('"추가" menu', async () => await conv.count(SELECT.addMenu) === 1, 5_000);
    await conv.shot('32-page-add-menu', [SELECT.composer, SELECT.addMenu]);
    await conv.click(SELECT.addTabs);
    await menuOf('List of "열린 탭 추가…"', [TITLES[1]]);
    await conv.shot('33-page-add-tabs-list', [SELECT.composer, SELECT.tabMenu]);
    await conv.click(SELECT.tabOption);
    await chipOf(conv, 'Chip of the tab taken with a click', c => c.kind === 'tab' && c.label === TITLES[1]);
    // With every tab attached the list says so.
    await conv.focus();
    await conv.insert('@');
    await until('Empty list', async () => await conv.text(SELECT.tabEmpty) === '멘션할 수 있는 탭이 없습니다.', 5_000);
    await conv.shot('34-page-mention-chips', [SELECT.composer, SELECT.tabMenu]);
    await conv.clear();
    // The chip of a mentioned tab follows that tab: its title, and its end.
    await webA.evaluate('document.title = "R5 첫째 (제목 바뀜)"');
    await chipOf(conv, 'Mention chip follows the title', c => c.kind === 'tab' && c.label === 'R5 첫째 (제목 바뀜)');
    await app.tabs.remove(urls[0]);
    await noChip(conv, 'Mention chip of a closed tab is gone', c => c.label === 'R5 첫째 (제목 바뀜)');
    check(same((await conv.chips()).map(c => [c.kind, c.label]), [['tab', TITLES[3]], ['tab', TITLES[2]]]), 'Chips before the message: ' + show((await conv.chips()).map(c => [c.kind, c.label])));
    report.checks.mentionChipFollowsTab = true;

    // Two tabs, no page the conversation is beside.
    await conv.say('이 탭들을 비교해 주세요');
    await app.idle();
    const id = (await ai()).workspace.active_id;
    const rows = await app.rows(id);
    const attached = attachedTo(rows, '이 탭들을 비교해 주세요');
    check(same(attached.map(a => ({ ...a, id: 0 })), [tabs[2], tabs[1]].map(tab => ({ id: 0, type: 'tab', name: tab.title, url: tab.url, targetId: tab.target_id }))), 'Attachments of two mentions: ' + show(attached));
    check(answerOf(rows) === [ANSWER, '', '- tab 1: ' + tabs[2].target_id, '- tab 2: ' + tabs[1].target_id].join('\n'), 'Answer to two mentions:\n' + answerOf(rows));
    const record = storedSession(profile, id);
    check(record.active_tab === tabs[2].target_id && same(record.tabs.map(t => [t.target_id, t.ownership, t.source]), [tabs[2], tabs[1]].map(tab => [tab.target_id, 'borrowed', 'attachment'])),
      'Tab table: ' + show([record.active_tab, record.tabs]));
    const bubble = await lastBubble(conv, 'Bubble with two tab chips', b => b.chips.length === 2);
    check(same(bubble.chips.map(c => [c.kind, c.label, c.sub, c.href]), [['tab', TITLES[3], fx.host, urls[2]], ['tab', TITLES[2], fx.host, urls[1]]]), 'Bubble of two mentions: ' + show(bubble));
    await conv.shot('35-page-bubble-tabs');
    report.checks.twoMentions = true;

    // The longest message: 256,000 characters (about 768 KiB of Korean in the command) go through the
    // screen and the command route of the host; one more is refused by the screen before anything is sent.
    const fill = count => conv.evaluate(`(() => { const e = document.querySelector(${q(SELECT.prompt)}); e.value = '가'.repeat(${count}); e.dispatchEvent(new Event('input', { bubbles: true })); return e.value.length; })()`);
    let before = await app.lastRow();
    check(await fill(256001) === 256001, 'Could not fill the composer');
    await conv.send();
    await until('Refusal of a message that is too long', async () => await conv.text('[data-role="composer-note"]') === '메시지는 256,000자까지 보낼 수 있습니다.', 5_000);
    check(await app.lastRow() === before && (await conv.value()).length === 256001, 'A message of 256,001 characters was sent or lost');
    await fill(256000);
    await conv.send();
    await app.idle(before);
    const longRows = await app.rows(id);
    const longRow = longRows.findLast(row => row.role === 'user');
    check(textOf(longRow).length === 256000 && answerOf(longRows).trim() === ANSWER, 'The message of 256,000 characters: ' + textOf(longRow).length + ' characters arrived');
    const folded = await until('Bubble of the longest message', () => conv.evaluate(`(() => { const wrap = [...document.querySelectorAll('[data-role="session-user"]')].at(-1); const more = wrap && wrap.querySelector('[data-role="session-user-more"]'); const text = wrap && wrap.querySelector('[data-role="session-user-text"]'); return more && text && text.textContent.length === 256000 ? { more: more.textContent, cut: text.scrollHeight > text.clientHeight + 1 } : null; })()`), 20_000, 300);
    check(folded.more === '더 보기' && folded.cut, 'The longest message is not folded: ' + show(folded));
    report.checks.longestMessage = true;
  });
}

// ---- queue: messages with files while a run goes on ----------------------------------------------

async function stageQueue(ctx) {
  const { report, profile, files } = ctx;
  const staging = path.join(profile, 'naru', 'ai-staging');
  const staged = () => (fs.existsSync(staging) ? fs.readdirSync(staging) : []);
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'slow' }, async app => {
    const { ai, command, conv, session } = app;
    check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'ai_new_conversation');
    await app.tabs.activate(A.CONVERSATION);
    await conv.say('천천히 답해 주세요');
    await until('Run started', async () => { const s = await session(); return s && s.status === 'running'; }, 20_000, 300);
    const id = (await ai()).workspace.active_id;
    const dir = sessionDir(profile, id);

    // (7) A file is attached while the answer runs; Enter puts the message into the queue.
    await conv.pick([files.memo]);
    await chipOf(conv, 'Chip while a run goes on', c => c.label === '메모.txt' && c.status === 'ready');
    await conv.type('대기 메시지');
    check(await conv.text(SELECT.send) === '대기열에 추가', 'Send button while a run goes on: ' + await conv.text(SELECT.send));
    await conv.enter();
    await until('Queued message', async () => same(await conv.evaluate(QUEUED_LINES), ['대기 메시지 · 첨부 1개']), 10_000);
    let s = await session();
    check(same(s.queued.map(item => [item.text, item.attachments]), [['대기 메시지', [{ type: 'file', name: '메모.txt' }]]]), 'session.queued: ' + show(s.queued));
    check((await conv.chips()).length === 0 && await conv.value() === '', 'The composer kept the queued message');
    // The file is in the session folder from the moment the message waits.
    check(fs.readFileSync(path.join(dir, 'attachments', '메모.txt'), 'utf8') === MEMO && staged().length === 0, 'The file of a queued message is not in the session folder');
    // A file alone waits as "첨부가 있는 메시지".
    await conv.pick([files.image]);
    await chipOf(conv, 'Chip of the image', c => c.label === '그림.png' && c.status === 'ready');
    check(await conv.text(SELECT.send) === '대기열에 추가', 'Send button with a chip and no text: ' + await conv.text(SELECT.send));
    await conv.focus();
    await conv.enter();
    await until('Queued message of a file alone', async () => same(await conv.evaluate(QUEUED_LINES), ['대기 메시지 · 첨부 1개', '첨부가 있는 메시지']), 10_000);
    await conv.shot('40-page-queued-list', [SELECT.dock, SELECT.composer]);
    await conv.dark(true);
    await conv.shot('41-page-queued-list-dark', [SELECT.dock, SELECT.composer]);
    await conv.dark(false);
    report.checks.queuedWithFiles = true;

    // Ctrl+Enter steers: the bubble shows at once, with its chips.
    await conv.pick([files.note, files.image2]);
    await until('Chips of the steering message', async () => (await conv.chips()).filter(c => c.status === 'ready').length === 2, 20_000, 150);
    await conv.type('끼어들기 메시지');
    await conv.enter(2);
    const steering = () => conv.bubbles().then(list => list.filter(b => b.steering));
    let steer = await until('Steering bubble', async () => { const list = await steering(); return list.length === 1 && list[0].chips.length === 2 ? list[0] : null; }, 10_000);
    // The message cuts the model call that is going on (docs/CEF_R9_SESSIONS.md 3, "즉시 끼어들기"): it waits for an
    // instant only, so the bubble is either still waiting or already written, and the list of the session likewise.
    check(steer.text === '끼어들기 메시지' && (steer.state === 'pending' || steer.state === 'consumed') && same(steer.chips.map(c => [c.kind, c.label]), [['file', '노트.md'], ['file', '그림2.png']]), 'Steering bubble: ' + show(steer));
    s = await session();
    check(s.steering.length === 0 || (s.steering.length === 1 && same(s.steering[0].attachments, [{ type: 'file', name: '노트.md' }, { type: 'file', name: '그림2.png' }])), 'session.steering: ' + show(s.steering));
    // A second one with nothing attached: its rows follow those of the first without a row of attachments between them.
    await conv.type('한 번 더 끼어듭니다');
    await conv.enter(2);
    await until('Second steering bubble', async () => { const list = await steering(); return list.length === 2 && list[1].text === '한 번 더 끼어듭니다' && list[1].chips.length === 0; }, 10_000);
    const showSteering = () => conv.evaluate(`document.querySelector('[data-role="session-steering"]').scrollIntoView({ block: 'center' })`);
    await showSteering();
    await conv.shot('42-page-steering-bubble-waiting', ['[data-role="session-steering"]']);

    // When the model call ends the steering message is written: its row carries the files.
    const rowsWith = (label, wanted, timeout) => until(label, async () => { const rows = await app.rows(id); return wanted(rows) ? rows : null; }, timeout, 1000);
    let rows = await rowsWith('Steering rows', list => list.filter(row => row.role === 'steering').length === 2 && list.some(row => row.role === 'user' && textOf(row) === '한 번 더 끼어듭니다'), 60_000);
    const steerRow = rows.find(row => row.role === 'steering');
    check(same((steerRow.attachments || []).map(a => [a.type, a.name, a.path]), [['file', '노트.md', './attachments/노트.md'], ['file', '그림2.png', './attachments/그림2.png']]), 'Steering row: ' + show(steerRow));
    check(same(attachedTo(rows, '끼어들기 메시지').map(a => a.name), ['노트.md', '그림2.png']) && attachedTo(rows, '한 번 더 끼어듭니다').length === 0, 'The model was not told of the files of the steering message');
    // The screen draws both from the rows: the first with its files (the image from the session folder), the second without any.
    const written = await until('Steering bubbles with the image', async () => { const list = await steering(); return list.length === 2 && list[0].chips.length === 2 && list[0].chips[1].image && list[0].chips[1].image.loaded ? list : null; }, 20_000);
    check(written.every(b => b.state === 'consumed') && written[1].chips.length === 0 && written[1].text === '한 번 더 끼어듭니다', 'Steering bubbles after they were written: ' + show(written));
    report.checks.steeringWithFiles = true;

    // When the run would end the first waiting message goes, with its file.
    rows = await rowsWith('The queued message was sent', list => list.some(row => row.role === 'user' && textOf(row) === '대기 메시지'), 90_000);
    const sent = attachedTo(rows, '대기 메시지');
    check(same(sent.map(a => [a.type, a.name, a.path]), [['file', '메모.txt', './attachments/메모.txt']]), 'Attachments of the message that waited: ' + show(sent));
    await until('One message still waits', async () => same(await conv.evaluate(QUEUED_LINES), ['첨부가 있는 메시지']), 10_000);
    const bubble = await lastBubble(conv, 'Bubble of the message that waited', b => b.text === '대기 메시지');
    check(same(bubble.chips.map(c => [c.kind, c.label]), [['file', '메모.txt']]), 'Bubble of the message that waited: ' + show(bubble));
    report.checks.queuedMessageSent = true;

    // The user stops the run; what still waits stays, with its file.
    check(await conv.text(SELECT.send) === '중지', 'Send button with nothing typed while a run goes on: ' + await conv.text(SELECT.send));
    await conv.click(SELECT.send);
    await until('Run stopped', async () => { const now = await session(); return now && now.status === 'interrupted'; }, 20_000, 300);
    const record = storedSession(profile, id);
    check(record.queued_messages.length === 1 && same(record.queued_messages[0].attachments.map(a => [a.type, a.name, a.path]), [['file', '그림.png', './attachments/그림.png']]),
      'session.json queued_messages: ' + show(record.queued_messages));
    // The conversation is long by now: it scrolls inside its own area, and the composer stays where it is.
    const layout = await conv.evaluate(`(() => { const s = document.querySelector('[data-role="scroller"]'), c = document.querySelector('[data-role="composer"]').getBoundingClientRect(); return { page: document.documentElement.scrollHeight <= innerHeight, scrolls: s.scrollHeight > s.clientHeight, composer: c.bottom <= innerHeight }; })()`);
    check(layout.page && layout.scrolls && layout.composer, 'A long conversation pushes the composer off the screen: ' + show(layout));
    await showSteering();
    await delay(300);
    await conv.shot('43-page-steering-bubble-written', ['[data-role="session-steering"]']);
    await conv.shot('44-page-long-conversation');
    report.checks.longConversationLayout = true;
    ctx.ids.queue = id;
  });
}

// ---- restart: what is drawn from the rows, and tabs through the real engine -----------------------

async function stageRestart(ctx) {
  const { fx, report, profile } = ctx;
  check(ctx.ids.files && ctx.ids.queue, 'The files and queue stages did not run');
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach-tab' }, async app => {
    const { ai, command, conv } = app;
    // (11) The conversation that was stopped: the steering bubble and the message that still waits.
    check((await command({ type: 'ai_select_conversation', id: ctx.ids.queue })).ok, 'ai_select_conversation');
    await app.tabs.activate(A.CONVERSATION);
    const steered = () => conv.bubbles().then(list => list.find(x => x.steering));
    await until('Steering bubble from the rows', async () => { const b = await steered(); return b && b.chips.length === 2; }, 20_000);
    await conv.evaluate(`document.querySelector('[data-role="session-steering"]').scrollIntoView({ block: 'center' })`);
    const steer = await until('Image of the steering message', async () => { const b = await steered(); return b && b.chips[1].image && b.chips[1].image.loaded ? b : null; }, 20_000);
    check(steer.text === '끼어들기 메시지' && same(steer.chips.map(c => c.label), ['노트.md', '그림2.png']), 'Steering bubble after a restart: ' + show(steer));
    await until('Waiting message after a restart', async () => same(await conv.evaluate(QUEUED_LINES), ['첨부가 있는 메시지']), 10_000);
    await conv.shot('50-page-after-restart-queue');
    // The conversation with every kind of chip.
    check((await command({ type: 'ai_select_conversation', id: ctx.ids.files })).ok, 'ai_select_conversation');
    const everything = () => conv.bubbles().then(list => list.find(x => x.text === '이 자료를 모두 봐 주세요'));
    await until('Chips from the rows', async () => { const b = await everything(); return b && b.chips.length === 6; }, 20_000);
    // The preview of an image is fetched when its bubble comes into view.
    await conv.evaluate(`[...document.querySelectorAll('[data-role="session-user"]')][0].scrollIntoView({ block: 'start' })`);
    const drawn = await until('Image of the first message', async () => { const b = await everything(); return b && b.chips[5].image && b.chips[5].image.loaded ? b : null; }, 20_000);
    check(same(drawn.chips.map(c => [c.kind, c.label]), [['tab', TITLES[1]], ['tab', TITLES[2]], ['selection', SELECTED], ['pasted', '붙여 넣은 글 · 5,000자'], ['file', '메모.txt'], ['file', '그림.png']]),
      'Chips after a restart: ' + show(drawn.chips.map(c => [c.kind, c.label])));
    const all = await conv.bubbles();
    check(all.some(b => b.chips.length === 32) && all.some(b => b.bubble === false && b.chips.some(c => c.kind === 'pasted')), 'The other bubbles of the conversation lost their chips');
    await conv.shot('51-page-after-restart-chips');
    await conv.dark(true);
    await conv.shot('52-page-after-restart-chips-dark');
    await conv.dark(false);
    report.checks.chipsAfterRestart = true;

    // The tab the panel is beside and a mentioned tab, through the real engine: the REPL of the
    // session finds both by what the screen sent.
    const [urlA, urlB, urlC] = [fx.page(1), fx.page(2), fx.page(3)];
    await app.web(urlB);
    await app.web(urlA);
    const [tabA, tabB] = [await tabAt(command, urlA), await tabAt(command, urlB)];
    const panel = await app.panel();
    let old = (await ai()).workspace.active_id;
    await panel.click(SELECT.newChat);
    await until('New conversation', async () => (await ai()).workspace.active_id !== old, 10_000, 300);
    await chipOf(panel, 'Automatic chip', c => c.kind === 'current-tab' && c.label === TITLES[1]);
    await panel.focus();
    await panel.insert('@둘째');
    await until('"@" menu', async () => await panel.count(SELECT.tabOption) === 1, 10_000);
    await panel.enter();
    await chipOf(panel, 'Chip of the mentioned tab', c => c.kind === 'tab' && c.label === TITLES[2]);
    await panel.say('이 탭들을 확인해 주세요');
    await app.idle();
    let id = (await ai()).workspace.active_id;
    let rows = await app.rows(id);
    let repl = rows.find(row => row.role === 'toolResult' && row.toolName === 'repl');
    check(repl && repl.isError === false, 'repl result: ' + show(repl && [repl.isError, textOf(repl)]));
    for (const line of ['page: ' + urlA, 'tab ' + tabB.target_id + ': ' + urlB, 'tabs: 2']) {
      check(textOf(repl).split('\n').includes(line), 'The REPL did not print "' + line + '":\n' + textOf(repl));
    }
    report.checks.replFindsTabsOfTheScreen = true;

    // A tab that is closed while its chip waits: the chip goes with it.
    await app.web(urlC);
    const tabC = await tabAt(command, urlC);
    await app.tabs.activate(urlA);
    old = id;
    await panel.click(SELECT.newChat);
    await until('New conversation', async () => (await ai()).workspace.active_id !== old, 10_000, 300);
    await chipOf(panel, 'Automatic chip', c => c.kind === 'current-tab' && c.label === TITLES[1]);
    await panel.focus();
    await panel.insert('@셋째');
    await until('"@" menu', async () => await panel.count(SELECT.tabOption) === 1, 10_000);
    await panel.enter();
    await chipOf(panel, 'Chip of the third tab', c => c.kind === 'tab' && c.label === TITLES[3]);
    await panel.clear();
    await app.tabs.remove(urlC);
    await noChip(panel, 'Chip of the closed tab is gone', c => c.kind === 'tab' && c.label === TITLES[3]);
    // A message that names the closed tab all the same (sent in the moment the tab closes): the
    // run goes on, and the model is told what it cannot find.
    const sent = await command({ ...app.SEND, prompt: '닫힌 탭도 확인해 주세요', attachments: [
      { type: 'tab', target_id: tabA.target_id, name: tabA.title, url: tabA.url, current: true },
      { type: 'tab', target_id: tabC.target_id, name: tabC.title, url: tabC.url },
    ] });
    check(sent.ok === true, 'ai_send with a closed tab: ' + show(sent));
    await app.idle();
    id = (await ai()).workspace.active_id;
    rows = await app.rows(id);
    repl = rows.find(row => row.role === 'toolResult' && row.toolName === 'repl');
    check(repl, 'No repl result for the message with a closed tab');
    const printed = textOf(repl);
    check(printed.split('\n').includes('page: ' + urlA), 'The REPL lost the page with a closed tab in the message:\n' + printed);
    const record = storedSession(profile, id);
    report.closedTab = { replError: repl.isError, printed: printed.split('\n').slice(0, 8), tabTable: record.tabs.map(t => [t.target_id === tabC.target_id ? 'closed tab' : 'open tab', t.ownership, t.source]) };
    const bubble = await lastBubble(panel, 'Bubble with the closed tab', b => b.chips.length === 2);
    check(bubble.chips[1].label === TITLES[3] && bubble.chips[1].href === urlC, 'Chip of the closed tab above the bubble: ' + show(bubble.chips));
    await panel.shot('53-panel-closed-tab-message');
    report.checks.closedTab = true;
  });
}

// ---- folder: "폴더 첨부…", the folder as one the session may read, the settings ----------------------

const samePath = (a, b) => String(a).toLowerCase() === String(b).toLowerCase();
const toolResults = rows => rows.filter(row => row.role === 'toolResult');

async function stageFolder(ctx) {
  const { report, profile, folders } = ctx;
  // What the folder window "answers", pick after pick; after the list every pick is closed without a choice.
  const picks = ['', folders.shared, folders.shared, folders.shared, folders.readDir, folders.writeDir, ''].join('|');
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach-folder', NARU_TEST_PICK_FOLDER: picks }, async app => {
    const { ai, command, conv, session } = app;
    check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'ai_new_conversation');
    await app.tabs.activate(A.CONVERSATION);
    await conv.ready();
    await shownOn(conv, (await ai()).workspace.active_id);
    const folderChips = async () => (await conv.chips()).filter(c => c.kind === 'folder');
    const openMenu = async () => { await conv.click(SELECT.add); await until('"추가" menu', async () => await conv.count(SELECT.addMenu) === 1, 5_000); };

    // (8) "추가" has "폴더 첨부…" between the file and the tabs.
    await openMenu();
    check(same((await conv.texts(SELECT.addItems)).map(oneLine), ADD_ITEMS), 'Items of "추가": ' + show(await conv.texts(SELECT.addItems)));
    await conv.shot('70-page-add-menu-folder', [SELECT.composer, SELECT.addMenu]);
    // The window is closed without a choice: nothing is attached and nothing is said.
    await conv.click(SELECT.addFolder);
    await until('"추가" menu closed', async () => await conv.count(SELECT.addMenu) === 0, 5_000);
    await delay(700);
    check((await conv.chips()).length === 0 && await conv.note() === '' && await conv.disabled(SELECT.send) === true, 'After a folder window without a choice: ' + show([await conv.chips(), await conv.note()]));
    // A folder is chosen: a chip with its name; the path and what attaching means are its tip.
    await openMenu();
    await conv.click(SELECT.addFolder);
    let chip = await chipOf(conv, 'Folder chip', c => c.kind === 'folder');
    check(chip.label === '자료' && chip.tip === folders.shared + '\n' + FOLDER_TIP && chip.sub === '' && chip.remove === '자료 첨부 빼기' && chip.inside && chip.status === 'ready',
      'Folder chip: ' + show(chip));
    check(await conv.disabled(SELECT.send) === false, 'A folder alone does not open the send button');
    await conv.shot('71-page-folder-chip', [SELECT.composer]);
    await conv.dark(true);
    await conv.shot('72-page-folder-chip-dark', [SELECT.composer]);
    await conv.dark(false);
    // The same folder again is still one chip.
    await openMenu();
    await conv.click(SELECT.addFolder);
    await delay(700);
    check((await folderChips()).length === 1, 'The same folder twice: ' + show(await folderChips()));
    // A folder that is dropped gives the page no path: the note says where a folder is attached.
    await conv.drop([folders.beside]);
    await until('Note after a dropped folder', async () => await conv.note() === FOLDER_DROPPED, 10_000);
    check((await folderChips()).length === 1 && (await conv.chips()).length === 1, 'A dropped folder changed the chips: ' + show(await conv.chips()));
    await conv.shot('73-page-folder-dropped', [SELECT.composer]);

    // The message: the file in the folder is read without a question, the file beside it is asked about.
    await conv.say('이 폴더를 봐 주세요');
    const waiting = await until('Approval for the file beside the folder', async () => { const s = await session(); return s && s.status === 'suspended' && s.suspension ? s : null; }, 60_000, 400);
    const id = (await ai()).workspace.active_id;
    check(waiting.suspension.kind === 'approval' && same(waiting.suspension.request, { type: 'file', op: 'read', path: folders.outside }), 'What the session asks about: ' + show(waiting.suspension));
    let rows = await app.rows(id);
    let results = toolResults(rows);
    check(results.length === 1 && results[0].isError === false && textOf(results[0]) === '폴더 안의 글\n둘째 줄', 'The file in the folder: ' + show(results.map(r => [r.isError, textOf(r)])));
    await until('Approval card', async () => await conv.count('[data-role="approval-card"]') === 1, 10_000);
    check(await conv.evaluate(REQUEST_LINE) === '읽기 ' + folders.outside, 'Request line of the card: ' + await conv.evaluate(REQUEST_LINE));
    const bubble = await lastBubble(conv, 'Bubble with the folder chip', b => b.text === '이 폴더를 봐 주세요' && b.chips.length === 1);
    check(same(bubble.chips.map(c => [c.kind, c.label, c.tip, c.href]), [['directory', '자료', folders.shared, '']]), 'Folder chip above the bubble: ' + show(bubble.chips));
    check((await conv.chips()).length === 0, 'The folder chip stayed in the composer after the message');
    await conv.shot('74-page-folder-bubble-and-approval');
    check((await command({ type: 'ai_session_resolve', conversation_id: id, suspension_id: waiting.suspension.id, response: { verdict: 'deny', always: false } })).ok, 'ai_session_resolve');
    await app.idle();
    rows = await app.rows(id);
    const attached = attachedTo(rows, '이 폴더를 봐 주세요');
    check(attached.length === 1 && attached[0].type === 'directory' && attached[0].name === '자료' && samePath(attached[0].path, folders.shared) && /^[0-9a-f]{12}$/.test(attached[0].id),
      'The folder of the message: ' + show(attached));
    results = toolResults(rows);
    check(results.length === 2 && results[1].isError === true, 'The file beside the folder after "거절": ' + show(results.map(r => [r.isError, textOf(r).slice(0, 120)])));
    const answer = answerOf(rows);
    check(answer.startsWith([FOLDER_ANSWER, '', '- folder: ' + attached[0].path, '- inside: 폴더 안의 글', '- outside: '].join('\n')) && !answer.includes('폴더 밖의 글'), 'Answer about the folder:\n' + answer);
    let record = storedSession(profile, id);
    check(record.permission_mode === 'guard' && record.permission.file.readable_roots.length === 1 && samePath(record.permission.file.readable_roots[0], folders.shared)
      && record.permission.file.writable_roots.length === 0, 'session.json permission: ' + show(record.permission));
    await conv.shot('75-page-folder-answer');
    report.folder = { path: attached[0].path, deniedOutside: textOf(results[1]).split('\n')[0] };
    report.checks.folderAttached = true;
    ctx.ids.folder = id;

    // A folder nobody picked is no attachment.
    const unknown = await command({ ...app.SEND, prompt: '없는 폴더', attachments: [{ type: 'directory', id: '000000000000' }] });
    check(unknown.ok === false && unknown.error === FOLDER_GONE, 'ai_send with an id that was not picked: ' + show(unknown));
    // A session that only reads: the folder is read there too, and what is beside it is refused without a question.
    const picked = await command({ type: 'ai_pick_folder' });
    check(picked.ok && picked.folder && picked.folder.name === '자료' && samePath(picked.folder.path, folders.shared) && /^[0-9a-f]{12}$/.test(picked.folder.id), 'ai_pick_folder: ' + show(picked));
    check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'ai_new_conversation');
    const reader = (await ai()).workspace.active_id;
    check(reader !== id && (await command({ type: 'ai_session_set', conversation_id: reader, permission_mode: 'read-only' })).ok, 'ai_session_set read-only');
    const sent = await command({ ...app.SEND, prompt: '읽기 전용에서도 읽어 주세요', attachments: [{ type: 'directory', id: picked.folder.id }] });
    check(sent.ok === true, 'ai_send with a folder in read-only mode: ' + show(sent));
    await until('Run of the read-only session', async () => {
      const s = await session();
      check(!(s && s.status === 'suspended'), 'A read-only session asks about a file: ' + show(s && s.suspension));
      return s && s.status === 'idle' && s.last_row_id !== null;
    }, 90_000, 400);
    rows = await app.rows(reader);
    results = toolResults(rows);
    check(results.length === 2 && results[0].isError === false && textOf(results[0]).startsWith('폴더 안의 글') && results[1].isError === true,
      'Reads of a read-only session: ' + show(results.map(r => [r.isError, textOf(r).slice(0, 120)])));
    record = storedSession(profile, reader);
    check(record.permission_mode === 'read-only' && samePath(record.permission.file.readable_roots[0], folders.shared) && record.permission.file.writable_roots.length === 0,
      'session.json of the read-only session: ' + show([record.permission_mode, record.permission]));
    report.folder.readOnlyOutside = textOf(results[1]).split('\n')[0];
    report.checks.folderInReadOnly = true;

    // The settings: both folder lists take a folder from the same window; the typed path is folded away under the button.
    const settings = screenOf(await app.web(SETTINGS), ctx.shots);
    await settings.cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    await until('Access settings', async () => await settings.count('[data-role="access-body"]') === 1, 20_000);
    await settings.evaluate(`document.querySelector('[data-role="access-read"]').scrollIntoView({ block: 'start' })`);
    const listed = name => settings.texts('[data-role="access-' + name + '-row"] code');
    for (const name of ['read', 'write']) {
      const row = await settings.evaluate(`(() => { const typed = document.querySelector('[data-role="access-${name}-typed"]'); return [typed.tagName, typed.open, [...typed.querySelectorAll('input, button')].map(e => e.getAttribute('data-role'))]; })()`);
      check(row[0] === 'DETAILS' && row[1] === false && same(row[2], ['access-' + name + '-input', 'access-' + name + '-add']) && await settings.text('[data-role="access-' + name + '-pick"]') === '폴더 더하기…',
        'The folder button and the folded path of the ' + name + ' list: ' + show(row));
    }
    await settings.click('[data-role="access-read-pick"]');
    await until('Read folder from the window', async () => { const rows_ = await listed('read'); return rows_.length === 1 && samePath(rows_[0], folders.readDir); }, 10_000);
    await settings.click('[data-role="access-write-pick"]');
    await until('Write folder from the window', async () => { const rows_ = await listed('write'); return rows_.length === 1 && samePath(rows_[0], folders.writeDir); }, 10_000);
    let stored = await command({ type: 'ai_permission_settings_get' });
    check(stored.ok && stored.settings.readable_roots.length === 1 && samePath(stored.settings.readable_roots[0], folders.readDir)
      && stored.settings.writable_roots.length === 1 && samePath(stored.settings.writable_roots[0], folders.writeDir), 'The stored folder lists: ' + show(stored.settings));
    // The page is scrolled: the whole of what shows is taken (a clip is counted from the top of the document).
    await settings.shot('76-settings-folder-lists');
    await settings.dark(true);
    await settings.shot('77-settings-folder-lists-dark');
    await settings.dark(false);
    // The window closed without a choice: nothing changes and nothing is said.
    await settings.click('[data-role="access-read-pick"]');
    await delay(700);
    check((await listed('read')).length === 1 && await settings.count('[data-role="access-error-read"]') === 0, 'After a folder window without a choice: ' + show(await listed('read')));
    // A typed path still goes.
    await settings.evaluate(`document.querySelector('[data-role="access-read-typed"]').open = true`);
    await settings.cdp.typeInto('[data-role="access-read-input"]', folders.shared);
    await settings.click('[data-role="access-read-add"]');
    await until('Typed folder added', async () => (await listed('read')).length === 2, 10_000);
    // The account is left as it was.
    stored = await command({ type: 'ai_permission_settings_set', readable_roots: [], writable_roots: [] });
    check(stored.ok && stored.settings.readable_roots.length === 0 && stored.settings.writable_roots.length === 0, 'Could not empty the folder lists: ' + show(stored));
    report.checks.settingsFolderWindow = true;
  });

  // (11) After a restart the chip is drawn from the rows and the folder is still one the session reads.
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach-folder' }, async app => {
    const { command, conv, session } = app;
    const id = ctx.ids.folder;
    check((await command({ type: 'ai_select_conversation', id })).ok, 'ai_select_conversation');
    await app.tabs.activate(A.CONVERSATION);
    await until('Folder chip from the rows', async () => { const b = (await conv.bubbles()).find(x => x.text === '이 폴더를 봐 주세요'); return b && b.chips.length === 1 && b.chips[0].kind === 'directory' && b.chips[0].label === '자료'; }, 20_000);
    const before = toolResults(await app.rows(id)).length;
    // No folder is attached to this message: the scripted model goes on with the one of before.
    await conv.say('다시 읽어 주세요');
    const waiting = await until('Approval after a restart', async () => { const s = await session(); return s && s.status === 'suspended' && s.suspension ? s : null; }, 60_000, 400);
    const results = toolResults(await app.rows(id));
    check(results.length === before + 1 && results.at(-1).isError === false && textOf(results.at(-1)).startsWith('폴더 안의 글'), 'The folder after a restart: ' + show(results.slice(before).map(r => [r.isError, textOf(r).slice(0, 120)])));
    check(same(waiting.suspension.request, { type: 'file', op: 'read', path: ctx.folders.outside }), 'What is asked after a restart: ' + show(waiting.suspension.request));
    check((await command({ type: 'ai_session_resolve', conversation_id: id, suspension_id: waiting.suspension.id, response: { verdict: 'deny', always: false } })).ok, 'ai_session_resolve');
    await app.idle();
    const record = storedSession(profile, id);
    check(record.permission.file.readable_roots.length === 1 && samePath(record.permission.file.readable_roots[0], ctx.folders.shared), 'session.json after a restart: ' + show(record.permission));
    await conv.shot('78-page-folder-after-restart');
    report.checks.folderAfterRestart = true;
  });
}

// ---- media: PDFs printed by the app, and images larger than a model takes ----------------------------

// Whether `block` stands in `text`, and how: as it is, or only when white space is not looked at.
const spaceless = text => text.replace(/\s+/g, '');
function foundIn(text, block) {
  if (text.includes(block)) return 'exact';
  if (text.replace(/\s+/g, ' ').includes(block)) return 'across lines';
  return spaceless(text).includes(spaceless(block)) ? 'spacing differs' : 'missing';
}
const jpegSize = bytes => {
  // The frame header (SOF0..SOF15 but DHT, JPG and DAC) holds the height and the width.
  for (let at = 2; at + 9 < bytes.length;) {
    if (bytes[at] !== 0xff) return null;
    const marker = bytes[at + 1];
    const length = bytes.readUInt16BE(at + 2);
    if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker)) return { width: bytes.readUInt16BE(at + 7), height: bytes.readUInt16BE(at + 5) };
    at += 2 + length;
  }
  return null;
};

// A document produced only for this test. Windows' ZIP writer packs normal WordprocessingML parts.
async function stageDocx(ctx) {
  const directory=path.join(ctx.filesDir,'word-source');
  for(const sub of ['word','_rels','docProps']) fs.mkdirSync(path.join(directory,sub),{recursive:true});
  const rel='http://schemas.openxmlformats.org/officeDocument/2006/relationships';
  const types='http://schemas.openxmlformats.org/package/2006/content-types';
  const w='http://schemas.openxmlformats.org/wordprocessingml/2006/main';
  const intro='여행 준비';
  const detail='오후 두 시 출발';
  const metadata='작성 속성 전용 시험값';
  fs.writeFileSync(path.join(directory,'[Content_Types].xml'),'<Types xmlns="'+types+'"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>');
  fs.writeFileSync(path.join(directory,'_rels','.rels'),'<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="'+rel+'/officeDocument" Target="word/document.xml"/></Relationships>');
  fs.writeFileSync(path.join(directory,'word','document.xml'),'<w:document xmlns:w="'+w+'"><w:body><w:p><w:r><w:t xml:space="preserve">여행 </w:t></w:r><w:r><w:t>준비</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>'+detail+'</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>');
  fs.writeFileSync(path.join(directory,'docProps','core.xml'),'<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>'+metadata+'</dc:creator></cp:coreProperties>');
  const file=path.join(ctx.filesDir,'여행 계획.docx');
  packDocument(directory,file,['[Content_Types].xml','word/document.xml','_rels/.rels','docProps/core.xml']);
  await checkDocumentUpload(ctx,file,[intro,detail],[metadata]);
  ctx.report.checks.wordTextAttachment={filePicker:true,koreanParagraphAndTable:true,metadataExcluded:true,onlyPlainTextStored:true,readByLocalFixture:true};
}

const { packDocument, packFixtureParts, buildPptxFixture, buildXlsxFixture } = require('./helpers/cef-document-fixture.cjs');

async function checkDocumentUpload(ctx,file,expected,excluded) {
  await withApp(ctx,{NARU_AGENT_RT:'1',NARU_TEST_RT_FIXTURE:'attach'},async app=>{
    check((await app.command({type:'ai_new_conversation',project_id:null})).ok,'Could not create attachment fixture conversation');
    await app.tabs.activate(A.CONVERSATION);
    await app.conv.ready();
    const id=(await app.ai()).workspace.active_id;
    await shownOn(app.conv,id);
    await app.conv.pick([file]);
    const chip=await chipOf(app.conv,'Document attachment finished',c=>['ready','failed'].includes(c.status) && c.label===path.basename(file));
    check(chip.status==='ready','Document attachment refused: '+chip.sub);
    const prompt='선택한 문서의 본문을 읽어 주세요';
    await app.conv.say(prompt);
    await app.idle();
    const rows=await app.rows(id);
    const attachments=attachedTo(rows,prompt);
    check(attachments.length===1 && attachments[0].type==='file' && attachments[0].mimeType.startsWith('text/plain'),'Document source was not attached as plain text');
    const dir=path.join(sessionDir(ctx.profile,id),'attachments');
    const names=fs.readdirSync(dir);
    check(names.length===1 && names[0].endsWith('.txt'),'The original Office archive or extra files were staged');
    const text=fs.readFileSync(path.join(dir,names[0]),'utf8');
    let offset=0;
    for (const item of expected) {
      const pos=text.indexOf(item,offset);
      check(pos>=offset,'Missing or out-of-order text: '+item);
      offset=pos+item.length;
    }
    check(excluded.every(item=>!text.includes(item)), 'Excluded document part was attached');
    const read=toolResults(rows).find(r=>r.toolName==='read_file' && !r.isError);
    check(read && JSON.stringify(read.content).includes(expected.at(-1)),'Local fixture could not read the attached text');
  });
}


async function stagePptx(ctx) {
  const sample = buildPptxFixture(ctx.filesDir);
  await checkDocumentUpload(ctx, sample.file, sample.visible, sample.hidden);
  ctx.report.checks.slideTextAttachment={orderedByPresentation:true,hiddenSlideAndNotesExcluded:true,onlyPlainTextStored:true,readByLocalFixture:true};
}

async function stageXlsx(ctx) {
  const sample = buildXlsxFixture(ctx.filesDir);
  await checkDocumentUpload(ctx, sample.file, sample.visible, sample.hidden);
  ctx.report.checks.spreadsheetTextAttachment={formattedDateAndPlainNumber:true,workbookOrder:true,sharedAndInlineStrings:true,cachedFormulaValue:true,hiddenRowsAndSheetsExcluded:true,onlyPlainTextStored:true,readByLocalFixture:true};
}

async function stageHwpx(ctx) {
  const paragraph = text => '<hp:p><hp:run><hp:t>' + text + '</hp:t></hp:run></hp:p>';
  const section = body => '<hs:sec xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section" xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph">' + body + '</hs:sec>';
  const contents = name => 'Contents/' + name + '.xml';
  const entries = ['header', 'section0', 'section1'];
  const items = entries.map(id => '<opf:item id="' + id + '" href="' + contents(id) + '" media-type="application/xml"/>');
  const spine = ['header', 'section1', 'section0'].map(id => '<opf:itemref idref="' + id + '"/>');
  const parts = {
    mimetype: 'application/hwp+zip',
    'Contents/content.hpf': '<opf:package xmlns:opf="http://www.idpf.org/2007/opf/"><opf:manifest>' + items.join('') +
      '</opf:manifest><opf:spine>' + spine.join('') + '</opf:spine></opf:package>',
    'Contents/header.xml': '<header>서식 설명 시험값</header>',
    'Contents/section1.xml': section(paragraph('회의 첫 문단')),
    'Contents/section0.xml': section('<hp:p><hp:run><hp:tbl><hp:tr><hp:tc><hp:subList>' +
      paragraph('한글 표의 값') + '</hp:subList></hp:tc></hp:tr></hp:tbl></hp:run></hp:p>'),
    'Preview/PrvText.txt': '미리보기 전용 문장',
  };
  const file = packFixtureParts(ctx.filesDir, '회의 자료.hwpx', parts);
  await checkDocumentUpload(ctx, file, ['회의 첫 문단', '한글 표의 값'], ['서식 설명 시험값', '미리보기 전용 문장']);
  const sample = process.env.NARU_TEST_HWPXLIB_TABLE;
  if (sample) {
    // Optional published hwpxlib Table.hwpx interoperability fixture; never use an arbitrary local document.
    const digest = require('node:crypto').createHash('sha256').update(fs.readFileSync(sample)).digest('hex');
    check(digest === 'af13702617b11bc080d4c069578fcb3b6a7aa6142590cacc72507cbd6324ea41', 'Unexpected HWPX interoperability fixture');
    await checkDocumentUpload(ctx, sample, ['C반 기말고사', '날짜', '이름', '국어', '영어', '수학', '개똥이', '89', '65', '78'], []);
  }
  ctx.report.checks.hwpxTextAttachment = { documentOrder: true, bodyTable: true, metadataExcluded: true, onlyPlainTextStored: true, hwpxlibTable: !!sample };
}

async function stageMedia(ctx) {
  const { fx, report, profile, files } = ctx;
  const media = {
    korean: path.join(files.dir, '한글문서.pdf'), scanned: path.join(files.dir, '스캔.pdf'),
    wide: path.join(files.dir, '넓은그림.png'), heavy: path.join(files.dir, '무거운그림.png'),
  };
  // Wider than a model takes; and as wide as it takes, with more bytes than it takes.
  fs.writeFileSync(media.wide, png(5000, 3000, [220, 90, 60], [60, 110, 200]));
  fs.writeFileSync(media.heavy, noisePng(1900, 1500));
  await withApp(ctx, { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE: 'attach' }, async app => {
    const { ai, command, conv } = app;
    check(same((await ai()).agent_settings.attach, ATTACH_SETTINGS), 'agent_settings.attach: ' + show((await ai()).agent_settings));
    // The PDFs are made by the app's own Chromium, as "PDF로 저장" of the print dialog makes them.
    const print = async (url, ready) => {
      const web = await app.web(url);
      await until('Page to print', () => web.evaluate(ready), 20_000);
      const made = await web.send('Page.printToPDF', { printBackground: true }, 60_000);
      return Buffer.from(made.data, 'base64');
    };
    fs.writeFileSync(media.korean, await print(fx.origin + '/doc', 'document.fonts.status === "loaded" && !!document.querySelector("table")'));
    fs.writeFileSync(media.scanned, await print(fx.origin + '/scan', '(() => { const i = document.querySelector("#scan"); return i.complete && i.naturalWidth > 0; })()'));
    for (const file of [media.korean, media.scanned]) check(fs.readFileSync(file).subarray(0, 5).toString('latin1') === '%PDF-', 'Page.printToPDF made no PDF: ' + file);
    report.media = { files: Object.fromEntries(Object.entries(media).map(([name, file]) => [name, fs.statSync(file).size])) };

    check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'ai_new_conversation');
    await app.tabs.activate(A.CONVERSATION);
    await conv.ready();
    await shownOn(conv, (await ai()).workspace.active_id);
    check(/(^|,)\.pdf(,|$)/.test(await conv.attr(SELECT.fileInput, 'accept') || await conv.evaluate('document.querySelector(' + q(SELECT.fileInput) + ').getAttribute("accept")')), 'The file dialog does not offer PDF');
    await conv.pick([media.korean, media.scanned, media.wide, media.heavy]);
    const chips = await until('Uploads done', async () => { const all = await conv.chips(); return all.length === 4 && all.every(c => c.status === 'ready') ? all : null; }, 60_000, 200);
    check(same(chips.map(c => [c.kind, c.label]), [['pdf', '한글문서.pdf'], ['pdf', '스캔.pdf'], ['image', '넓은그림.png'], ['image', '무거운그림.png']]), 'Chips of the PDFs and the images: ' + show(chips.map(c => [c.kind, c.label, c.sub])));
    check(chips[2].sub === '5000×3000' && chips[3].sub === '1900×1500' && /^\d+(\.\d)?(KB|MB)$/.test(chips[0].sub) && chips.every(c => c.inside), 'Sizes on the chips: ' + show(chips.map(c => c.sub)));
    await conv.shot('80-page-pdf-and-large-image-chips', [SELECT.composer]);
    await conv.dark(true);
    await conv.shot('81-page-pdf-and-large-image-chips-dark', [SELECT.composer]);
    await conv.dark(false);
    const started = Date.now();
    await conv.say('이 문서와 그림을 봐 주세요');
    await app.idle();
    report.media.seconds = Math.round((Date.now() - started) / 100) / 10;
    const id = (await ai()).workspace.active_id;
    const dir = sessionDir(profile, id);
    const rows = await app.rows(id);
    const attached = attachedTo(rows, '이 문서와 그림을 봐 주세요');
    check(same(attached.map(a => [a.type, a.name, a.mimeType, a.path]), [['file', '한글문서.pdf', 'application/pdf', './attachments/한글문서.pdf'], ['file', '스캔.pdf', 'application/pdf', './attachments/스캔.pdf'],
      ['file', '넓은그림.png', 'image/png', './attachments/넓은그림.png'], ['file', '무거운그림.png', 'image/png', './attachments/무거운그림.png']]), 'Attachments of the message: ' + show(attached));
    check(fs.readFileSync(path.join(dir, 'attachments', '한글문서.pdf')).equals(fs.readFileSync(media.korean)), 'The PDF in attachments\\ is not what was sent');
    // The results in the order of the files: the calls are named after their place in the message.
    const results = toolResults(rows).sort((a, b) => String(a.toolCallId).localeCompare(String(b.toolCallId), 'en', { numeric: true }));
    check(results.length === 4 && results.every(r => r.toolName === 'read_file'), 'read_file results: ' + show(results.map(r => [r.toolCallId, r.isError])));
    const [korean, scanned, wide, heavy] = results;

    // The Korean PDF: every block of the page is looked for in what came out.
    const text = textOf(korean);
    const blocks = DOC_BLOCKS.map(block => ({ block, found: foundIn(text, block) }));
    const order = DOC_BLOCKS.map(block => spaceless(text).indexOf(spaceless(block)));
    report.media.korean = { isError: korean.isError, details: korean.details, text, blocks, inOrder: order.every((at, n) => at >= 0 && (n === 0 || at > order[n - 1])) };
    check(korean.isError === false && text.startsWith('--- Page 1 ---\n') && text.includes('\n--- Page 2 ---\n'), 'Text of the Korean PDF:\n' + text);
    check(blocks.every(item => item.found !== 'missing'), 'Blocks of the page that are not in the text of the PDF: ' + show(blocks.filter(item => item.found === 'missing')) + '\n' + text);
    check(report.media.korean.inOrder, 'The blocks of the page are not in their order in the text of the PDF:\n' + text);
    check(text.indexOf('둘째 쪽') > text.indexOf('--- Page 2 ---') && text.indexOf(DOC_TITLE) < text.indexOf('--- Page 2 ---'), 'The pages of the PDF are mixed up:\n' + text);
    check(!/�/.test(text) && korean.details.pdf.pages === 2 && korean.details.pdf.pagesFailed === 0, 'The Korean PDF has broken characters or failed pages: ' + show(korean.details.pdf));
    report.checks.koreanPdfRead = true;

    // The page that is nothing but a picture: no text, and the result says what that most likely means.
    report.media.scanned = { isError: scanned.isError, details: scanned.details, text: textOf(scanned) };
    check(scanned.isError === false && textOf(scanned).startsWith('[No text could be extracted from this PDF.') && scanned.details.pdf.noText === true, 'Result for the image-only PDF: ' + show(report.media.scanned));
    report.checks.imageOnlyPdf = true;

    // The images: scaled down to what a model takes, or encoded again; the note says what happened.
    const image = (row, name) => {
      const part = (row.content || []).find(p => p.type === 'image');
      check(row.isError === false && part && /^tmp\/read-file-[^/]+\.jpg$/.test(part.path) && part.mimeType === 'image/jpeg', 'Image result of ' + name + ': ' + show([row.isError, textOf(row), part]));
      const bytes = fs.readFileSync(path.join(dir, part.path));
      const size = jpegSize(bytes);
      check(bytes[0] === 0xff && bytes[1] === 0xd8 && size && size.width <= IMAGE_LIMITS.width && size.height <= IMAGE_LIMITS.height && bytes.length <= IMAGE_LIMITS.bytes,
        'The file of ' + name + ' is not a JPEG within the limits: ' + show([size, bytes.length]));
      return { note: textOf(row), details: row.details, size, bytes: bytes.length };
    };
    const wideImage = image(wide, '넓은그림.png');
    check(same(wideImage.size, { width: 2000, height: 1200 }) && wideImage.note.split('\n')[1] === '[The image was scaled down: original 5000x3000, shown 2000x1200. Multiply coordinates in the shown image by 2.500 to get coordinates in the original.]'
      && wideImage.details.image.scaled === true && wideImage.details.image.originalWidth === 5000 && wideImage.details.image.originalHeight === 3000, 'The wide image: ' + show(wideImage));
    const heavyImage = image(heavy, '무거운그림.png');
    check(same(heavyImage.size, { width: 1900, height: 1500 }) && heavyImage.note.split('\n')[1] === '[The image was encoded again to fit the size limit; its dimensions are unchanged (1900x1500).]', 'The heavy image: ' + show(heavyImage));
    report.media.images = { wide: wideImage, heavy: heavyImage };
    check(answerOf(rows) === [ANSWER, '', '- file 1: ./attachments/한글문서.pdf => --- Page 1 ---', '- file 2: ./attachments/스캔.pdf => ' + textOf(scanned).split('\n')[0],
      '- file 3: ./attachments/넓은그림.png => image/jpeg', '- file 4: ./attachments/무거운그림.png => image/jpeg'].join('\n'), 'Answer about the PDFs and the images:\n' + answerOf(rows));
    report.checks.largeImagesScaled = true;

    // The screen: four chips above the bubble, the images from the session folder (the files as they were sent).
    const bubble = await lastBubble(conv, 'Bubble with the PDFs and the images', b => b.chips.length === 4 && b.chips[2].image && b.chips[2].image.loaded && b.chips[3].image && b.chips[3].image.loaded);
    check(same(bubble.chips.map(c => [c.kind, c.label]), [['file', '한글문서.pdf'], ['file', '스캔.pdf'], ['file', '넓은그림.png'], ['file', '무거운그림.png']]), 'Chips above the bubble: ' + show(bubble.chips.map(c => [c.kind, c.label])));
    await conv.shot('82-page-pdf-and-large-image-answer');
    report.checks.mediaOnScreen = true;

    if (ctx.measure) await measureScaler(ctx, app, id);
  });
}

// ---- the cost of the scaler (only with --measure) ----------------------------------------------------

// A GIF of one frame without compression: codes of nine bits, the table cleared before it could grow.
function plainGif(width, height) {
  const header = Buffer.alloc(13);
  header.write('GIF89a', 0, 'latin1');
  header.writeUInt16LE(width, 6);
  header.writeUInt16LE(height, 8);
  header[10] = 0xf7; // a table of 256 colours
  const palette = Buffer.alloc(768);
  for (let n = 0; n < 256; n++) palette.set([n, (n * 7) & 255, 255 - n], n * 3);
  const descriptor = Buffer.alloc(10);
  descriptor[0] = 0x2c;
  descriptor.writeUInt16LE(width, 5);
  descriptor.writeUInt16LE(height, 7);
  const out = [];
  let bits = 0, held = 0;
  const put = code => { bits |= code << held; held += 9; while (held >= 8) { out.push(bits & 255); bits >>>= 8; held -= 8; } };
  const total = width * height;
  for (let n = 0; n < total; n++) {
    if (n % 250 === 0) put(256); // clear
    put(((n % width) * 255 / width + Math.floor(n / width) * 3) & 255);
  }
  put(257); // end
  if (held > 0) out.push(bits & 255);
  const data = Buffer.from(out);
  const blocks = [];
  for (let at = 0; at < data.length; at += 255) { const part = data.subarray(at, at + 255); blocks.push(Buffer.from([part.length]), part); }
  return Buffer.concat([header, palette, descriptor, Buffer.from([8]), ...blocks, Buffer.from([0, 0x3b])]);
}

async function measureScaler(ctx, app, id) {
  const { fx, report, files, profile } = ctx;
  const { conv } = app;
  // The images are made by a canvas in a page of the test and saved here, piece by piece.
  const maker = await app.web(fx.page(1));
  await maker.evaluate(`globalThis.makeImage = async (w, h, kind, type) => {
    const c = new OffscreenCanvas(w, h), x = c.getContext('2d');
    if (kind === 'plain') { x.fillStyle = '#3a7'; x.fillRect(0, 0, w, h); }
    else {
      const g = x.createLinearGradient(0, 0, w, h); g.addColorStop(0, '#234'); g.addColorStop(0.5, '#e84'); g.addColorStop(1, '#4ae');
      x.fillStyle = g; x.fillRect(0, 0, w, h);
      let s = 12345; const r = () => (s = (s * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff;
      for (let i = 0, n = Math.min(60000, Math.round(w * h / 1500)); i < n; i++) { x.fillStyle = 'rgb(' + Math.floor(r() * 255) + ',' + Math.floor(r() * 255) + ',' + Math.floor(r() * 255) + ')'; x.fillRect(r() * w, r() * h, 4 + r() * 60, 4 + r() * 60); }
    }
    globalThis.made = await c.convertToBlob({ type, quality: 0.92 });
    return globalThis.made.size;
  }; 'ok'`);
  const save = async (file, width, height, kind, type) => {
    const size = await maker.send('Runtime.evaluate', { expression: `makeImage(${width}, ${height}, '${kind}', '${type}')`, awaitPromise: true, returnByValue: true }, 180_000).then(r => r.result.value);
    const handle = fs.openSync(file, 'w');
    for (let at = 0; at < size; at += 3 * 1024 * 1024) {
      const piece = await maker.evaluate(`made.slice(${at}, ${at + 3 * 1024 * 1024}).arrayBuffer().then(b => new Uint8Array(b).toBase64())`);
      fs.writeSync(handle, Buffer.from(piece, 'base64'));
    }
    fs.closeSync(handle);
    return size;
  };
  const cases = [
    ['png-4000x3000.png', 4000, 3000, 'busy', 'image/png'], ['jpeg-4000x3000.jpg', 4000, 3000, 'busy', 'image/jpeg'], ['webp-4000x3000.webp', 4000, 3000, 'busy', 'image/webp'],
    ['gif-2400x1800.gif', 2400, 1800, 'gif', 'image/gif'],
    ['png-8000x6000.png', 8000, 6000, 'busy', 'image/png'], ['jpeg-12000x9000.jpg', 12000, 9000, 'busy', 'image/jpeg'],
    ['png-16384x16384-plain.png', 16384, 16384, 'plain', 'image/png'], ['jpeg-16384x16384.jpg', 16384, 16384, 'busy', 'image/jpeg'],
    ['jpeg-30000x2000.jpg', 30000, 2000, 'busy', 'image/jpeg'], ['jpeg-2000x30000.jpg', 2000, 30000, 'busy', 'image/jpeg'],
  ];
  const measured = [];
  const dir = sessionDir(profile, id);
  await app.tabs.activate(A.CONVERSATION);
  for (const [name, width, height, kind, type] of cases) {
    const file = path.join(files.dir, name);
    const row = { name, megapixels: Math.round(width * height / 1e5) / 10 };
    try {
      if (kind === 'gif') fs.writeFileSync(file, plainGif(width, height)); else await save(file, width, height, kind, type);
      row.inputBytes = fs.statSync(file).size;
      await conv.pick([file]);
      const uploaded = await until('Upload of ' + name, async () => { const all = await conv.chips(); return all.length === 1 && all[0].status !== 'uploading' ? all : null; }, 120_000, 200);
      check(uploaded[0].status === 'ready', 'The upload was refused: ' + uploaded[0].sub);
      const before = await app.lastRow();
      const started = Date.now();
      await conv.say('측정: ' + name);
      await app.idle(before);
      row.turnMs = Date.now() - started;
      const result = toolResults(await app.rows(id)).at(-1);
      const part = (result.content || []).find(p => p.type === 'image');
      row.isError = result.isError;
      row.note = textOf(result).split('\n').slice(0, 2).join(' | ').slice(0, 300);
      row.scaleMs = result.details && result.details.scaleMs;
      row.scaleError = result.details && result.details.scaleError;
      if (part) { const bytes = fs.readFileSync(path.join(dir, part.path)); row.output = { path: part.path, mimeType: part.mimeType, bytes: bytes.length, size: part.mimeType === 'image/jpeg' ? jpegSize(bytes) : null }; }
    } catch (error) {
      row.failure = String(error && error.message || error).slice(0, 300);
      // Whatever is left in the composer goes before the next image.
      await conv.evaluate(`document.querySelectorAll('[data-role="attach-chip"] [data-role="attach-remove"]').forEach(b => b.click())`).catch(() => {});
    }
    measured.push(row);
    console.log('measure ' + JSON.stringify(row));
  }
  report.scaler = measured;
  fs.writeFileSync(path.join(ctx.shots.dir, 'scaler-measure.json'), JSON.stringify({ tool: 'tests/cef-attach-live.cjs --measure', when: new Date().toISOString(),
    note: 'scaleMs is the whole of one read_file scaling in the debug bundle: a hidden context made, the image sent in pieces, decoded, drawn, encoded as JPEG, read back, the context closed.',
    rows: measured }, null, 2) + '\n');
}

// ---- legacy: without the switch --------------------------------------------------------------

async function stageLegacy(ctx) {
  const { report } = ctx;
  const legacy = { ...ctx, profile: ctx.legacyProfile };
  await withApp(legacy, {}, async app => {
    const { ai, command, conv } = app;
    const before = await ai();
    check(!before.agent_settings && !before.session, 'The old structure reports agent settings or a session: ' + show([before.agent_settings, before.session]));
    await app.tabs.activate(A.CONVERSATION);
    await conv.ready();
    // (12) Nothing of the new composer shows; the attach buttons of the old structure do.
    check(await conv.count('[data-role="attach-add-control"]') === 0 && await conv.count(SELECT.chip) === 0 && await conv.count('[data-role="attach-area"]') === 0, 'A part of the new composer shows without the switch');
    check(await conv.count('[data-role="attach-group"]') === 1 && await conv.count('[data-role="attach-file"]') === 1, 'The attach buttons of the old structure are missing');
    check(await conv.attr(SELECT.prompt, 'maxlength') === '8000', 'maxlength of the old composer: ' + await conv.attr(SELECT.prompt, 'maxlength'));
    await conv.focus();
    await conv.insert('@');
    await delay(500);
    check(await conv.count(SELECT.tabMenu) === 0, '"@" opens the tab list without the switch');
    await conv.say('옛 구조의 대화입니다');
    await until('Echo answer', async () => { const s = await ai(); return !s.running && (s.messages || []).length >= 2 ? s : null; }, 30_000, 400);
    const after = await ai();
    check(!after.session && after.messages[0].role === 'user' && after.messages[0].text === '옛 구조의 대화입니다', 'The old conversation: ' + show(after.messages));
    // What the new composer sends is refused here.
    const refused = await command({ type: 'ai_send', provider: after.provider, model: after.model, prompt: '첨부', attachments: [{ type: 'selection', source_kind: 'document', text: 'x' }] });
    check(refused.ok === false && refused.error === '이 대화에서는 이 첨부를 쓸 수 없습니다.', 'ai_send with attachments in the old structure: ' + show(refused));
    await conv.shot('60-page-legacy-composer');
    report.checks.legacyUnchanged = true;
  });
}

// ---- runner --------------------------------------------------------------------------------------

async function run(project, keep, only, measure, regionOnly) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, notes: [], stages: [], hostWindows: [] };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const shots = { dir: path.join(project, 'cef-host', 'r5-evidence'), made: [] };
  fs.mkdirSync(shots.dir, { recursive: true });
  const ctx = {
    project, report, shots, ids: {},
    profile: fs.mkdtempSync(path.join(root, 'r5-live-')),
    measure, regionOnly,
  };
  report.profile = ctx.profile;
  if (!regionOnly) {
    ctx.legacyProfile = fs.mkdtempSync(path.join(root, 'r5-live-legacy-'));
    ctx.filesDir = fs.mkdtempSync(path.join(root, 'r5-live-files-'));
    ctx.foldersDir = fs.mkdtempSync(path.join(root, 'r5-live-folders-'));
    ctx.files = makeFiles(ctx.filesDir);
    ctx.folders = makeFolders(ctx.foldersDir);
  }
  ctx.fx = await pages();
  const stages = { panel: stagePanel, files: stageFiles, page: stagePage, queue: stageQueue, restart: stageRestart, folder: stageFolder, media: stageMedia, docx: stageDocx, pptx: stagePptx, xlsx: stageXlsx, hwpx: stageHwpx, legacy: stageLegacy };
  let stage = '';
  try {
    for (stage of STAGES) {
      if (!only.includes(stage)) continue;
      const started = Date.now();
      await stages[stage](ctx);
      report.stages.push({ stage, seconds: Math.round((Date.now() - started) / 1000) });
    }
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : String(error && error.stack || error) };
  } finally {
    await ctx.fx.close();
    report.screenshots = shots.made;
    if (!keep && report.status === 'passed') {
      const removed = [ctx.profile, ctx.legacyProfile, ctx.filesDir, ctx.foldersDir].filter(Boolean).map(folder => removeOwn(root, folder));
      report.cleanup = removed.every(Boolean) ? 'removed' : 'refused';
    } else {
      report.cleanup = 'kept';
    }
  }
  return report;
}

async function main() {
  const args = process.argv.slice(2);
  const onlyIndex = args.indexOf('--only');
  const regionOnly = args.includes('--region-only');
  check(!regionOnly || onlyIndex < 0, '--region-only cannot be combined with --only');
  const only = regionOnly ? ['panel'] : onlyIndex >= 0 ? (args[onlyIndex + 1] || '').split(',').filter(Boolean) : STAGES;
  for (const name of only) check(STAGES.includes(name), 'Unknown stage: ' + name);
  check(process.platform === 'win32' && typeof WebSocket === 'function' && typeof zlib.crc32 === 'function', 'Windows and Node.js 22.2+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const report = await run(project, args.includes('--keep'), only, args.includes('--measure'), regionOnly);
  const dir = path.join(project, 'cef-host', 'r5-evidence');
  const file = path.join(dir, 'live-' + report.started.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify({ tool: 'tests/cef-attach-live.cjs', node: process.version, ...report }, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' ' + Object.keys(report.checks).join(', ')
    + (report.failure ? '\n[' + report.failure.stage + '] ' + report.failure.message : '')
    + '\nstages: ' + report.stages.map(item => item.stage + ' ' + item.seconds + 's').join(', ')
    + '\nscreenshots: ' + report.screenshots.length + '\nprofile: ' + report.cleanup + '\n-> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
}

main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : error);
  process.exitCode = 1;
});
