'use strict';

// Account-free check of the core side of attachments on the agent runtime
// (docs/CEF_R5_CONTEXT.md 9.1, steps R5-1 and R5-2), with the debug-only fixture provider
// (NARU_TEST_RT_FIXTURE). Everything goes through the routes and commands of the core, called
// from the conversation page with CDP: POST /v1/attach-file, ai_send with attachments,
// ai_context_tabs, ai_context_selection, ai_attachment_discard, ai_session_rows. Nothing of the
// composer is used, no real mouse or keyboard input is made and no window is brought to the
// front. The screen has its own test (tests/cef-attach-live.cjs).
//   attach   uploads (text, image, pasted text, two files of one name, 32 MiB and one byte
//            more, a kind that is refused), the tab list and the selection of a tab, one message
//            with all of it -> rows, files in attachments\, the staging folder, the answer of
//            the scripted model that read every file, the tab table of the session
//   tabs     after a restart the upload that was never sent is gone; a message with the tab the
//            panel is beside and a tab the user pointed at -> the REPL of the session finds both
// After every run of the app naru-host.log has to end with "clean shutdown".
//
//   node tests/cef-attach-core-live.cjs [--keep] [--only attach,tabs]
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS'];
const STAGES = ['attach', 'tabs'];
const PAGE_TITLE = 'R5 core page';
const PAGE_TEXT = 'The quick brown 여우 jumps over the lazy dog.';
const MEMO = '첫 줄\n둘째 줄\n';
const PASTED = '붙여 넣은   긴 글의\n첫 문단 ' + '가'.repeat(100) + '\n끝';
// A 1x1 PNG.
const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';
const MAX_FILE_BYTES = 32 * 1024 * 1024;

// A page with a paragraph, a text field and a password field.
async function pages() {
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    if (request.method !== 'GET' || url.pathname !== '/page') return response.writeHead(404).end();
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
      .end('<!doctype html><meta charset="utf-8"><title>' + PAGE_TITLE + '</title><body style="font:18px sans-serif">'
        + '<p id="text">' + PAGE_TEXT + '</p><input id="field" value="hello world"><input id="secret" type="password" value="hunter2 secret">'
        + '</body>');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return {
    origin: 'http://127.0.0.1:' + server.address().port,
    close: () => new Promise(resolve => { server.close(resolve); server.closeAllConnections(); }),
  };
}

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

// One run of the app with the conversation page attached: the page is only where the calls to
// the core are made from.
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
    const ai = async () => (await A.stateOf(page)).ai;
    // The account and the models of the echo provider are reported a moment after the start.
    const ready = await until('Echo provider', async () => {
      const s = await ai();
      return s.workspace && s.provider && s.model && (s.models || []).some(model => model.id === s.model)
        && (s.providers || []).some(item => item.provider === s.provider && item.connected) ? s : null;
    }, 30_000);
    const SEND = { type: 'ai_send', provider: ready.provider, model: ready.model };
    const command = body_ => A.commandOf(page, body_);
    // POST /v1/attach-file: `bytes` is a JavaScript expression that makes the body in the page.
    const upload = (name, type, bytes, pasted = false) => page.evaluate(`(async () => {
      const headers = { 'content-type': ${JSON.stringify(type)}, 'x-naru-file-name': encodeURIComponent(${JSON.stringify(name)}) };
      if (${pasted}) headers['x-naru-pasted-text'] = '1';
      const started = performance.now();
      const reply = await fetch(${JSON.stringify(A.API + '/v1/attach-file')}, { method: 'POST', cache: 'no-store', headers, body: ${bytes} });
      let json = null;
      try { json = await reply.json(); } catch { /* not JSON */ }
      return { status: reply.status, json, ms: Math.round(performance.now() - started) };
    })()`);
    const idle = (after = null) => until('Run finished', async () => {
      const s = (await ai()).session;
      return s && s.status === 'idle' && s.last_row_id !== null && (after === null || s.last_row_id !== after) ? s : null;
    }, 90_000, 50);
    result = await body({ page, port, ai, command, upload, idle, SEND });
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
const sessionDir = (profile, id) => {
  const root = path.join(profile, 'naru', 'ai', 'sessions');
  const name = fs.readdirSync(root).find(entry => entry.endsWith('_' + id));
  check(name, 'No session folder for ' + id);
  return path.join(root, name);
};
const storedSession = (profile, id) => JSON.parse(fs.readFileSync(path.join(sessionDir(profile, id), 'session.json'), 'utf8'));
const text = value => 'new TextEncoder().encode(' + JSON.stringify(value) + ')';
// Equal as JSON values, whatever the order of the keys.
const sorted = value => (Array.isArray(value) ? value.map(sorted)
  : value && typeof value === 'object' ? Object.fromEntries(Object.keys(value).sort().map(key => [key, sorted(value[key])])) : value);
const same = (a, b) => JSON.stringify(sorted(a)) === JSON.stringify(sorted(b));

// The tab of the test page with this address, as the core lists it.
async function tabAt(command, url) {
  return until('Tab in ai_context_tabs: ' + url, async () => {
    const reply = await command({ type: 'ai_context_tabs' });
    check(reply.ok && Array.isArray(reply.tabs), 'ai_context_tabs: ' + JSON.stringify(reply).slice(0, 300));
    return reply.tabs.find(tab => tab.url === url) || null;
  }, 20_000, 200);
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

async function run(project, keep, only) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {}, notes: [], measured: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'r5-core-'));
  report.profile = profile;
  const staging = path.join(profile, 'naru', 'ai-staging');
  const staged = () => (fs.existsSync(staging) ? fs.readdirSync(staging) : []);
  const has = name => only.includes(name);
  const fx = await pages();
  let stage = 'attach';
  try {
    if (has('attach')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'attach' }, async ({ page, port, ai, command, upload, idle, SEND }) => {
      // What a screen is told a message may carry.
      const before = await ai();
      check(before.agent_settings && same(before.agent_settings.attach,
        { kinds: ['text', 'image', 'pdf', 'docx', 'pptx', 'xlsx', 'hwpx'], max_file_bytes: MAX_FILE_BYTES, max_items: 32, paste_chars: 5000 }),
      'agent_settings.attach: ' + JSON.stringify(before.agent_settings));
      check(before.workspace.active_id === null, 'A conversation exists before the first message');

      // ---- uploads
      const memo = await upload('메모.txt', 'text/plain', text(MEMO));
      check(memo.status === 200 && memo.json && memo.json.ok === true, 'Upload of a text file: ' + JSON.stringify(memo));
      const memoFile = memo.json.attachment;
      check(memoFile && /^[0-9a-f]{12}$/.test(memoFile.id) && same({ ...memoFile, id: 0 },
        { id: 0, name: '메모.txt', mime_type: 'text/plain', size: Buffer.byteLength(MEMO), kind: 'text' }),
      'Attachment of a text file: ' + JSON.stringify(memoFile));
      check(fs.readFileSync(path.join(staging, memoFile.id, '메모.txt'), 'utf8') === MEMO, 'The upload is not in the staging folder');

      const png = await upload('pixel.png', 'image/png', 'Uint8Array.from(atob(' + JSON.stringify(PNG) + '), c => c.charCodeAt(0))');
      const pngFile = png.json && png.json.attachment;
      check(png.status === 200 && pngFile && pngFile.kind === 'image' && pngFile.mime_type === 'image/png'
        && pngFile.width === 1 && pngFile.height === 1 && pngFile.size === Buffer.from(PNG, 'base64').length,
      'Attachment of an image: ' + JSON.stringify(png));

      const pasted = await upload('붙여넣은-글.txt', 'text/plain', text(PASTED), true);
      const pastedFile = pasted.json && pasted.json.attachment;
      const preview = Array.from(PASTED.split(/\s+/).join(' ')).slice(0, 80).join('');
      check(pasted.status === 200 && pastedFile && same(pastedFile.pasted_text, { character_count: PASTED.length, preview }),
        'Attachment of a pasted text: ' + JSON.stringify(pasted));

      const twins = [];
      for (const content of ['하나', '둘']) {
        const reply = await upload('이름.txt', 'text/plain', text(content));
        check(reply.status === 200 && reply.json.ok, 'Upload of 이름.txt: ' + JSON.stringify(reply));
        twins.push(reply.json.attachment.id);
      }
      check(staged().length === 5, 'Staging folder: ' + staged().join(', '));
      report.checks.uploads = true;

      // ---- the limit: 32 MiB is taken, one byte more is not
      const big = await upload('큰 파일.txt', 'text/plain', 'new Uint8Array(' + MAX_FILE_BYTES + ').fill(97)');
      report.measured.upload32MiB = { status: big.status, ok: big.json && big.json.ok, ms: big.ms };
      check(big.status === 200 && big.json && big.json.ok === true && big.json.attachment.size === MAX_FILE_BYTES,
        'A file of 32 MiB was not taken: ' + JSON.stringify({ status: big.status, json: big.json, ms: big.ms }));
      const bigPath = path.join(staging, big.json.attachment.id, '큰 파일.txt');
      check(fs.statSync(bigPath).size === MAX_FILE_BYTES, 'The 32 MiB upload did not arrive whole: ' + fs.statSync(bigPath).size);
      const over = await upload('큰 파일.txt', 'text/plain', 'new Uint8Array(' + (MAX_FILE_BYTES + 1) + ').fill(97)');
      report.measured.uploadOver = { status: over.status, error: over.json && over.json.error, ms: over.ms };
      check(over.status === 413 && over.json && over.json.ok === false && over.json.error === '파일은 32MB까지 첨부할 수 있습니다.',
        'One byte more than 32 MiB: ' + JSON.stringify(over));
      const dropped = await command({ type: 'ai_attachment_discard', ids: [big.json.attachment.id, 'ffffffffffff'] });
      check(dropped.ok && !fs.existsSync(path.dirname(bigPath)) && staged().length === 5, 'Discard: ' + JSON.stringify(dropped) + ' ' + staged().join(', '));
      // A PDF is one by its name and by how it begins.
      const fake = await upload('보고서.pdf', 'application/pdf', text('PDF가 아닌 글'));
      check(fake.status === 200 && fake.json.ok === false && fake.json.error === 'PDF 파일의 내용이 PDF 형식이 아닙니다.', 'A file that is named a PDF and is none: ' + JSON.stringify(fake));
      const pdf = await upload('보고서.pdf', 'text/plain', text('%PDF-1.7'));
      check(pdf.status === 200 && pdf.json.ok === true && pdf.json.attachment.kind === 'pdf' && pdf.json.attachment.mime_type === 'application/pdf', 'A PDF: ' + JSON.stringify(pdf));
      check((await command({ type: 'ai_attachment_discard', ids: [pdf.json.attachment.id] })).ok && staged().length === 5, 'Discard of the PDF: ' + staged().join(', '));
      check((await ai()).error === '', 'A refused upload is in ai.error: ' + (await ai()).error);
      report.checks.uploadLimit = true;

      // ---- the tabs a message may name, and the selection of one
      const pageUrl = fx.origin + '/page';
      await H.openTab(port, pageUrl);
      const tab = await tabAt(command, pageUrl);
      check(tab.title === PAGE_TITLE && typeof tab.target_id === 'string' && tab.target_id, 'Tab: ' + JSON.stringify(tab));
      const listed = (await command({ type: 'ai_context_tabs' })).tabs;
      check(listed.every(item => /^https?:/.test(item.url) && !item.url.startsWith('https://naru-')), 'A page of the browser is listed: ' + JSON.stringify(listed));
      const web = (await H.attach(port, t => t.url === pageUrl, 'Test page')).cdp;
      const selectionOf = async () => {
        const reply = await command({ type: 'ai_context_selection', target_id: tab.target_id });
        check(reply.ok && 'selection' in reply, 'ai_context_selection: ' + JSON.stringify(reply));
        return reply.selection;
      };
      try {
        check(await selectionOf() === null, 'A selection without anything selected');
        await web.evaluate('(() => { const r = document.createRange(); r.selectNodeContents(document.querySelector("#text")); const s = getSelection(); s.removeAllRanges(); s.addRange(r); })()');
        const chosen = await selectionOf();
        check(same(chosen, { text: PAGE_TEXT, source_kind: 'document', chars: Array.from(PAGE_TEXT).length, truncated: false }), 'Selection of the document: ' + JSON.stringify(chosen));
        await web.evaluate('(() => { const i = document.querySelector("#field"); i.focus(); i.setSelectionRange(0, 5); })()');
        const field = await selectionOf();
        check(same(field, { text: 'hello', source_kind: 'input', chars: 5, truncated: false }), 'Selection of a text field: ' + JSON.stringify(field));
        await web.evaluate('(() => { const i = document.querySelector("#secret"); i.focus(); i.select(); })()');
        check(await selectionOf() === null, 'The selection of a password field was read');
        await web.evaluate('(() => { document.activeElement.blur(); const r = document.createRange(); r.selectNodeContents(document.querySelector("#text")); const s = getSelection(); s.removeAllRanges(); s.addRange(r); })()');
      } finally { web.close(); }
      const gone = await command({ type: 'ai_context_selection', target_id: 'no-such-target' });
      check(gone.ok && gone.selection === null, 'Selection of a tab that does not exist: ' + JSON.stringify(gone));
      report.checks.tabsAndSelection = true;

      // ---- what is refused, with nothing moved
      const refused = async (attachments, prompt = '봐 주세요') => {
        const reply = await command({ ...SEND, prompt, attachments });
        check(reply.ok === false, 'A message that should be refused was taken: ' + JSON.stringify(attachments));
        return reply.error;
      };
      check(await refused([{ type: 'file', id: '0123456789ab' }]) === '첨부한 파일을 찾을 수 없습니다. 다시 첨부해 주세요.', 'Unknown file id');
      check(await refused([{ type: 'directory', id: 'd1' }]) === '첨부한 폴더를 찾을 수 없습니다. 다시 골라 주세요.', 'Unknown folder id');
      check(await refused([{ type: 'tab', target_id: 'T', name: 'x', url: 'chrome://settings/' }]) === '이 탭은 첨부할 수 없습니다.', 'Forbidden tab');
      check(await refused([{ type: 'tab', target_id: tab.target_id, name: tab.title, url: tab.url, current: true }], '') === '메시지를 입력하거나 파일을 첨부해 주세요.', 'A tab alone');
      check(await refused(Array.from({ length: 33 }, () => ({ type: 'selection', source_kind: 'document', text: 'x' }))) === '첨부는 한 메시지에 32개까지 붙일 수 있습니다.', '33 attachments');
      check((await ai()).workspace.active_id === null && staged().length === 5, 'A refused message left something behind');
      report.checks.refusals = true;

      // ---- one message with all of it
      const sent = await command({ ...SEND, prompt: '이 파일들을 봐 주세요', attachments: [
        { type: 'file', id: memoFile.id }, { type: 'file', id: pngFile.id }, { type: 'file', id: pastedFile.id },
        { type: 'file', id: twins[0] }, { type: 'file', id: twins[1] },
        { type: 'tab', target_id: tab.target_id, name: tab.title, url: tab.url, current: true },
        { type: 'selection', source_kind: 'document', text: PAGE_TEXT },
      ] });
      check(sent.ok === true && sent.queued === false, 'ai_send: ' + JSON.stringify(sent));
      await idle();
      const id = (await ai()).workspace.active_id;
      const rows = await rowsOf(command, id);
      const at = rows.findIndex(row => row.role === 'user-message-metadata');
      check(at > 0 && rows[at + 1].role === 'user' && textOf(rows[at + 1]) === '이 파일들을 봐 주세요', 'The metadata row is not right before the user row: ' + rows.map(r => r.role).join(','));
      const attached = rows[at].attachments;
      check(attached.map(a => a.type).join(',') === 'file,file,file,file,file,tab,selection', 'Attachment kinds: ' + JSON.stringify(attached));
      const paths = attached.filter(a => a.type === 'file').map(a => a.path);
      check(same(paths, ['./attachments/메모.txt', './attachments/pixel.png', './attachments/붙여넣은-글.txt', './attachments/이름.txt', './attachments/이름-' + twins[1] + '.txt']), 'Paths: ' + JSON.stringify(paths));
      check(same(attached[2].pastedText, { characterCount: PASTED.length, preview }), 'pastedText: ' + JSON.stringify(attached[2]));
      check(attached[5].targetId === tab.target_id && attached[5].current === true && attached[5].url === pageUrl, 'Tab attachment: ' + JSON.stringify(attached[5]));
      check(attached[6].sourceKind === 'document' && attached[6].text === PAGE_TEXT, 'Selection attachment: ' + JSON.stringify(attached[6]));
      const dir = sessionDir(profile, id);
      for (const file of paths) check(fs.existsSync(path.join(dir, file)), 'Not in the session folder: ' + file);
      check(fs.readFileSync(path.join(dir, 'attachments', '이름.txt'), 'utf8') === '하나'
        && fs.readFileSync(path.join(dir, 'attachments', '이름-' + twins[1] + '.txt'), 'utf8') === '둘', 'The two files of one name');
      check(staged().length === 0, 'The staging folder is not empty after the message: ' + staged().join(', '));
      report.checks.rowsAndFiles = true;

      // The scripted model read every file the text about them names.
      const reads = rows.filter(row => row.role === 'toolResult');
      check(reads.length === 5 && reads.every(row => row.toolName === 'read_file' && row.isError === false), 'read_file results: ' + JSON.stringify(reads.map(r => [r.toolName, r.isError, textOf(r).slice(0, 80)])));
      const answer = textOf(rows.filter(row => row.role === 'assistant').at(-1));
      const expected = ['첨부를 확인했습니다.', '',
        '- file 1: ./attachments/메모.txt => 첫 줄',
        '- file 2: ./attachments/pixel.png => image/png',
        '- file 3: ./attachments/붙여넣은-글.txt => 붙여 넣은   긴 글의',
        '- file 4: ./attachments/이름.txt => 하나',
        '- file 5: ./attachments/이름-' + twins[1] + '.txt => 둘',
        '- page: ' + PAGE_TITLE + ' ' + pageUrl,
        '- selection 1: (document) ' + PAGE_TEXT].join('\n');
      check(answer === expected, 'Answer of the scripted model:\n' + answer + '\n--- expected:\n' + expected);
      report.checks.modelRead = true;

      // The tab is a tab of the session, lent by the user, and its `page`.
      const record = storedSession(profile, id);
      check(record.active_tab === tab.target_id && record.tabs.length === 1 && record.tabs[0].target_id === tab.target_id
        && record.tabs[0].ownership === 'borrowed' && record.tabs[0].source === 'attachment', 'Tab table: ' + JSON.stringify([record.active_tab, record.tabs]));
      // A screen gets the image of the message from the session folder.
      const image = await page.evaluate('fetch(' + JSON.stringify(A.API + '/v1/session-file?conversation=' + id + '&path=' + encodeURIComponent('attachments/pixel.png'))
        + ',{cache:"no-store"}).then(async r => [r.status, r.headers.get("content-type"), (await r.arrayBuffer()).byteLength])');
      check(image[0] === 200 && /^image\/png/.test(image[1]) && image[2] === Buffer.from(PNG, 'base64').length, 'Session file: ' + JSON.stringify(image));
      report.checks.tabTable = true;

      // An upload that is never sent stays for now.
      const left = await upload('남은 파일.txt', 'text/plain', text('never sent'));
      check(left.json.ok && staged().length === 1, 'The upload that is left: ' + JSON.stringify(left));
      report.left = left.json.attachment.id;
    });

    stage = 'tabs';
    if (has('tabs')) await withApp(project, profile, { NARU_TEST_RT_FIXTURE: 'attach-tab' }, async ({ port, ai, command, idle, SEND }) => {
      // What was never sent is gone after a restart.
      check(staged().length === 0, 'The staging folder was not emptied at the start: ' + staged().join(', '));
      if (report.left) {
        const reply = await command({ ...SEND, prompt: '남은 파일', attachments: [{ type: 'file', id: report.left }] });
        check(reply.ok === false && reply.error === '첨부한 파일을 찾을 수 없습니다. 다시 첨부해 주세요.', 'The upload of the run before: ' + JSON.stringify(reply));
      }
      report.checks.stagingEmptied = true;

      const made = await command({ type: 'ai_new_conversation', project_id: null });
      check(made.ok, 'ai_new_conversation: ' + JSON.stringify(made));
      const id = (await ai()).workspace.active_id;
      const urls = [fx.origin + '/page?tab=1', fx.origin + '/page?tab=2'];
      const tabs = [];
      for (const url of urls) {
        await H.openTab(port, url);
        tabs.push(await tabAt(command, url));
      }
      const sent = await command({ ...SEND, prompt: '이 탭들을 확인해 주세요', attachments: [
        { type: 'tab', target_id: tabs[0].target_id, name: tabs[0].title, url: tabs[0].url, current: true },
        { type: 'tab', target_id: tabs[1].target_id, name: tabs[1].title, url: tabs[1].url },
      ] });
      check(sent.ok === true, 'ai_send: ' + JSON.stringify(sent));
      await idle();
      const rows = await rowsOf(command, id);
      const repl = rows.find(row => row.role === 'toolResult' && row.toolName === 'repl');
      check(repl && repl.isError === false, 'repl result: ' + JSON.stringify(repl && [repl.isError, textOf(repl)]));
      const printed = textOf(repl);
      // The tab the panel is beside is `page` (the model is given no target id for it); the
      // tab the user pointed at is found by its target id.
      for (const line of ['page: ' + urls[0], 'tab ' + tabs[1].target_id + ': ' + urls[1], 'tabs: 2']) {
        check(printed.split('\n').includes(line), 'The REPL did not print "' + line + '":\n' + printed);
      }
      const answer = textOf(rows.filter(row => row.role === 'assistant').at(-1));
      check(answer.startsWith('탭 문맥을 확인했습니다.') && answer.includes('page: ' + urls[0]), 'Answer: ' + answer);
      const record = storedSession(profile, id);
      check(record.active_tab === tabs[0].target_id && same(record.tabs.map(t => [t.target_id, t.ownership, t.source]),
        tabs.map(t => [t.target_id, 'borrowed', 'attachment'])), 'Tab table: ' + JSON.stringify([record.active_tab, record.tabs.map(t => [t.target_id, t.ownership, t.source])]));
      // Tabs of the user are never closed by the agent.
      const still = (await command({ type: 'ai_context_tabs' })).tabs.map(t => t.url);
      check(urls.every(url => still.includes(url)), 'A tab of the user was closed: ' + JSON.stringify(still));
      report.checks.replFindsTabs = true;
    });
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : String(error && error.stack || error) };
  } finally {
    await fx.close();
    if (!keep && report.status === 'passed') {
      report.cleanup = removeOwn(root, profile, /^r5-core-[A-Za-z0-9]+$/) ? 'removed' : 'refused';
    } else {
      report.cleanup = 'kept';
    }
  }
  return report;
}

async function main() {
  const args = process.argv.slice(2);
  const onlyIndex = args.indexOf('--only');
  const only = onlyIndex >= 0 ? (args[onlyIndex + 1] || '').split(',').filter(Boolean) : STAGES;
  for (const name of only) check(STAGES.includes(name), 'Unknown stage: ' + name);
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const report = await run(project, args.includes('--keep'), only);
  const dir = path.join(project, 'cef-host', 'r5-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, 'core-live-' + report.started.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify({ tool: 'tests/cef-attach-core-live.cjs', node: process.version, ...report }, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' ' + Object.keys(report.checks).join(', ')
    + (report.failure ? '\n[' + report.failure.stage + '] ' + report.failure.message : '')
    + '\nmeasured: ' + JSON.stringify(report.measured) + '\nprofile: ' + report.cleanup + '\n-> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
}

main().catch(error => {
  console.error(error instanceof CheckFailure ? error.message : error);
  process.exitCode = 1;
});
