'use strict';

// Account-free check of how a conversation shows what the agent made and cited
// (docs/CEF_R5B_OUTPUTS.md). Two runs of the debug bundle on one throw-away profile:
//   1. scripted model `artifact`: every message writes `artifacts/notes-<n>.md` and answers with an
//      image (`artifacts/chart.png`) and a link to the note.
//      - first message: the image does not exist, so the answer shows its name as a link; the link to
//        the note downloads through the session-file route (its body is read back); the turn that
//        ended has the "만든 파일" card with the note;
//      - the test puts a PNG where the answer points, a second message: now the image is shown.
//   2. scripted model `cite` with a page of a server of this test (read with `webfetch`, loopback
//      allowed by the debug switch): the answer cites the source, the sentence has a badge with the
//      host, and the badge opens a card with the title and the address of the page.
// "폴더에서 보기" is not pressed: it would open a window of the file explorer on the desktop.
// Only DOM reads, clicks and typing sent to the page targets over CDP; never real input, never a window
// brought to the front. A JSON report and screenshots go to cef-host/r5b-evidence/.
//
//   node tests/cef-outputs-live.cjs [--keep] [--only=conversation-actions|file-open-with|file-card-actions|artifact-text-panel|artifact-pdf-panel|document-previews|artifact-image-panel|turn-artifacts|artifact-folder|artifact-mkdir|artifact-move|folder-rename|artifact-pages|artifact-rename|artifact-add|artifact-trash|trash-purge|trash-pages|conversation-share|conversation-export|conversation-search|pinned-summary|tasks-search|image-preview|pdf-preview]
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 500;
const EVIDENCE = 'r5b-evidence';
const PNG = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==', 'base64');
const PAGE_TITLE = '나루 인용 시험';

const q = selector => JSON.stringify(selector);
const role = name => '[data-role="' + name + '"]';

function sessionFolder(profile, id) {
  const sessions = path.join(profile, 'naru', 'ai', 'sessions');
  const folder = fs.readdirSync(sessions).find(entry => entry.endsWith('_' + id));
  check(folder, 'Missing disposable session');
  return path.join(sessions, folder);
}

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const full = { ...process.env, TEMP: temp, TMP: temp, ...env };
  for (const name of ENV_NAMES) if (!(name in env)) delete full[name];
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env: full });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

async function stopApp(record) {
  let closeSent = false;
  try {
    await until('Browser exit', async () => {
      if (record.exited) return true;
      if (!closeSent) {
        try { await H.browserClose(record.port); closeSent = true; } catch { /* debugger may still be starting */ }
      }
      return record.exited;
    }, 50_000, 500);
  } catch { record.child.kill(); return false; }
  return record.exitCode === 0;
}

const hostLog = profile => {
  const file = path.join(profile, 'naru-host.log');
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').trim().split('\n') : [];
};

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');

// One run of the app with the conversation page; `body` gets the helpers.
async function withApp(project, profile, env, evidence, body) {
  const port = await A.reservePort();
  const linesBefore = hostLog(profile).length;
  const record = startApp(project, profile, port, env);
  let page;
  let result;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 60_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    const ai = async () => (await A.stateOf(page)).ai;
    const command = message => A.commandOf(page, message);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const attrs = (selector, name) => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].map(e => e.getAttribute(' + q(name) + '))');
    const domClick = selector => page.evaluate('(() => { const e = document.querySelector(' + q(selector) + '); if (!e) return false; e.click(); return true; })()');
    const shot = async name => fs.writeFileSync(path.join(evidence, name + '.png'), await H.screenshot(page));
    const rowsOf = async id => {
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
    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    check(state.agent_settings, 'The new runtime is not on: no ai.agent_settings');
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    // A message, and the id of the session once it is idle again and has answered.
    const say = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
      await page.click('[data-role="send"]');
      return until('Answer to "' + prompt + '"', async () => {
        const s = await ai();
        if (!s.session || s.session.status !== 'idle' || s.session.suspension) return null;
        const rows = await rowsOf(s.session.id);
        const at = rows.map(r => r.role === 'user' && textOf(r).includes(prompt)).lastIndexOf(true);
        const tail = at >= 0 ? rows.slice(at + 1) : [];
        return tail.some(r => r.role === 'assistant' && textOf(r).length > 0 && r.stopReason !== 'toolUse') ? { id: s.session.id, tail } : null;
      }, 60_000, STATE_MS);
    };
    result = await body({ port, page, ai, command, visible, texts, attrs, domClick, shot, say });
  } finally {
    page?.close();
    const clean = await stopApp(record);
    if (!clean) throw new CheckFailure('The app did not exit normally');
  }
  const added = hostLog(profile).slice(linesBefore);
  check(added.length && /clean shutdown/.test(added[added.length - 1]), 'naru-host.log does not end with "clean shutdown": ' + added.slice(-3).join(' | '));
  return result;
}

// Exercise the menu against a test clipboard so the person's Windows clipboard stays intact.
async function checkConversationActions(app, id, report) {
  await until('Created artifact is shown', () => app.visible(role('file-menu-button')));
  await app.page.click(role('file-menu-button'));
  await app.page.click(role('file-menu-preview'));
  await until('Markdown displayed as text', async () =>
    (await app.texts(role('file-preview-text'))).some(text => text.includes('# 메모 1')));
  check((await app.attrs(role('file-open'), 'download'))[0] != null, 'Existing download action unavailable');
  await app.page.click(role('file-preview-close'));
  check(await app.visible(role('file-preview-text')) === 0, 'Preview did not close');
  report.checks.fileTextPreview = true;

  await app.page.evaluate(`Object.defineProperty(navigator, 'clipboard', {configurable:true, value:{
    writeText: async text => { window.fixtureCopiedIds.push(text); }
  }}); window.fixtureCopiedIds = [];`);
  try {
    await app.page.click(role('conversation-menu-button'));
    check(await app.page.evaluate('window.fixtureCopiedIds.length') === 0, 'Opening the menu copied a value');
    await app.page.click(role('copy-id'));
    await until('Copy feedback', () => app.visible(role('copy-id-message')));
    const copied = await app.page.evaluate('window.fixtureCopiedIds');
    check(copied.length === 1 && copied[0] === id, 'Copied value did not match the open conversation');
    report.checks.conversationIdWithTestClipboard = true;
  } finally {
    await app.page.evaluate('delete navigator.clipboard; delete window.fixtureCopiedIds');
  }
}

async function checkArtifactTextPanel(app, profile, id, report) {
  const dir=path.join(sessionFolder(profile,id),'artifacts');
  const name='패널 전용 #기록.md', relative='artifacts/'+name;
  const head='첫 줄 <b>원문 그대로</b>\n', tail='마지막 줄은 잘립니다.';
  fs.writeFileSync(path.join(dir,name), head+'x'.repeat(64*1024)+tail);
  check(!await app.visible('[data-role="file-row"][data-path="'+relative+'"]'), 'Unexpected transcript artifact card');
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const open=role('conversation-file-preview-open')+'[data-path="'+relative+'"]';
  await until('Panel-only file listed',()=>app.visible(open));
  await app.page.click(open);
  await until('Bounded panel text ready',()=>app.page.evaluate(`(()=>{const pre=document.querySelector('[data-role="conversation-file-preview-text"]');return pre?.textContent.startsWith(${q(head)}) && !pre.childElementCount && !pre.textContent.includes(${q(tail)}) && document.querySelector('[data-role="conversation-file-preview-note"]')?.innerText.includes('64KiB')})()`));
  const link=role('conversation-file-download')+'[download="'+name+'"]';
  const href=(await app.attrs(link,'href'))[0];
  check(new URL(href).searchParams.get('path')===relative && !new URL(href).searchParams.has('format'), 'Download was redirected to a prefix');
  await app.page.click(role('conversation-file-preview-close'));
  await until('Panel preview dismissed',async()=>!await app.visible(role('conversation-file-preview')));
  await app.page.click(role('conversation-files-close'));
  report.checks.artifactTextPanel={listedWithoutCard:true,literalMarkup:true,truncatedAt64KiB:true,originalDownloadPreserved:true};
}

async function checkTurnArtifactInventory(project, profile, base, evidence, id, report) {
  const dir = path.join(sessionFolder(profile, id), 'artifacts');
  const created = '새 결과 #1.txt', modified = '수정된 결과.csv';
  const unchanged = '기존 파일.txt', removed = '사라진 파일.txt', nested = '하위/기록.txt';
  for (const name of [modified, unchanged, removed]) fs.writeFileSync(path.join(dir, name), 'before', {flag:'wx'});
  fs.mkdirSync(path.join(dir, '하위'));
  const env = {...base, NARU_TEST_RT_FIXTURE:'slow'};
  async function select(app) {
    check((await app.command({type:'ai_select_conversation', id})).ok, 'Cannot select fixture conversation');
    await until('Previous answer available', () => app.visible(role('file-row') + '[data-path="artifacts/notes-1.md"]'));
  }
  async function rows(app) {
    const result = await app.attrs(role('file-row'), 'data-path');
    return result.filter(name => name !== 'artifacts/notes-1.md').sort();
  }
  const expected = [created, modified].map(name => 'artifacts/' + name).sort();
  await withApp(project, profile, env, evidence, async app => {
    await select(app);
    await app.page.typeInto(role('prompt'), '이 질문 동안 생긴 파일을 확인합니다');
    await app.page.click(role('send'));
    await until('Provider is streaming this question', async () => {
      const s = await app.ai();
      return s.session?.id === id && s.session.status === 'running' && await app.visible(role('send') + '[data-mode="stop"]');
    });
    fs.writeFileSync(path.join(dir, created), 'created while the answer was streaming', {flag:'wx'});
    fs.writeFileSync(path.join(dir, modified), 'after with different size');
    fs.writeFileSync(path.join(dir, nested), 'nested fixture', {flag:'wx'});
    fs.unlinkSync(path.join(dir, removed));
    await until('Created and modified file rows after streaming', async () => JSON.stringify(await rows(app)) === JSON.stringify(expected), 60_000, STATE_MS);
    for (const [name, isNew] of [[created, 'true'], [modified, 'false']]) {
      const selector = role('file-row') + '[data-path="artifacts/' + name + '"]';
      check((await app.attrs(selector, 'data-created'))[0] === isNew, 'Wrong change kind for ' + name);
    }
    const result = await app.command({type:'ai_session_rows',conversation_id:id,limit:100});
    const at = result.ok ? result.rows.findIndex(r => r.role === 'user' && textOf(r).includes('이 질문 동안 생긴 파일')) : -1;
    check(at >= 0 && !result.rows.slice(at + 1).some(r => r.role === 'toolResult'), 'Fixture turn contained a tool result');
  });
  await withApp(project, profile, env, evidence, async app => {
    await select(app);
    await until('File rows survive restart', async () => JSON.stringify(await rows(app)) === JSON.stringify(expected));
  });
  report.checks.turnArtifactInventory = {newFile:true, modifiedFile:true, untouchedRemovedNestedExcluded:true, originalExplicitCardPreserved:true, noToolDeclaration:true, persistedAfterRestart:true};
}

async function checkArtifactImagePanel(app, profile, id, report) {
  const dir = path.join(sessionFolder(profile, id), 'artifacts');
  const good = '그림 #1.png', bad = '열리지 않는 그림.png';
  fs.writeFileSync(path.join(dir, good), PNG, {flag:'wx'});
  fs.writeFileSync(path.join(dir, bad), 'not an image', {flag:'wx'});
  const row = name => role('conversation-file-preview-open') + '[data-path="artifacts/' + name + '"]';
  const image = role('conversation-file-preview-img');
  check(!await app.visible(role('file-row') + '[data-path="artifacts/' + good + '"]'), 'Unexpected transcript image card');
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  await until('Two file preview buttons available', async () => await app.visible(row(good)) && await app.visible(row(bad)));
  check(!await app.visible(image), 'Image displayed before choosing a file');
  await app.page.click(row(good));
  await until('Panel image decoded', () => app.page.evaluate(`(() => {
    const img = document.querySelector(${q(image)});
    return img?.complete && img.naturalWidth === 1 && img.naturalHeight === 1
      && new URL(img.currentSrc).searchParams.get('path') === ${q('artifacts/' + good)}
      && new URL(img.currentSrc).searchParams.get('conversation') === ${q(id)};
  })()`));
  const link = role('conversation-file-download') + '[download="' + good + '"]';
  const href = new URL((await app.attrs(link, 'href'))[0]);
  check(href.searchParams.get('path') === 'artifacts/' + good && !href.searchParams.has('format'), 'Original image download missing');
  await app.page.click(row(bad));
  await until('Corrupt image reported', async () => (await app.texts(role('conversation-file-preview-note'))).some(s => /실패|못했|못합|없습니다/.test(s)));
  await app.page.click(role('conversation-file-preview-close'));
  await until('Image preview closed', async () => !await app.visible(role('conversation-file-preview')));
  report.checks.artifactImagePanel = {listedWithoutCard:true,decodedDimensions:[1,1],sessionMatched:true,originalDownloadPreserved:true,corruptImageReported:true};
}

async function checkArtifactPdfPanel(app, profile, id, bytes, report) {
  const filename = '폴더에만 있는 #문서.pdf';
  const relative = 'artifacts/' + filename;
  fs.writeFileSync(path.join(sessionFolder(profile, id), relative), bytes, {flag:'wx'});
  check(!await app.visible(role('file-row') + '[data-path="' + relative + '"]'), 'Unexpected transcript PDF card');
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const open = role('conversation-file-preview-open') + '[data-path="' + relative + '"]';
  await until('PDF listed in conversation folder', () => app.visible(open));
  await app.page.click(open);
  await until('Printed PDF text in the folder panel', async () =>
    (await app.texts(role('conversation-file-preview-text'))).some(s => s.replace(/\s/g, '').includes('NaruPDFpreview23')), 20000);
  const note = (await app.texts(role('conversation-file-preview-note'))).join(' ');
  check(note.includes('31쪽') && note.includes('30쪽'), 'PDF page limit missing: ' + note);
  check(!(await app.texts(role('conversation-file-preview-text'))).some(s => s.replace(/\s/g, '').includes('excludedlastpage')), 'Page 31 appeared in the 30-page preview');
  const href = new URL((await app.attrs(role('conversation-file-download') + '[download="' + filename + '"]', 'href'))[0]);
  check(href.searchParams.get('path') === relative && !href.searchParams.has('format'), 'PDF download must address the original');
  await app.page.click(role('conversation-file-preview-close'));
  await until('PDF text dismissed', async () => !await app.visible(role('conversation-file-preview')));
  report.checks.artifactPdfPanel = {listedWithoutCard:true, printedTextRead:true, pageStatus:note, originalDownloadPreserved:true};
}

async function checkArtifactFolder(app, profile, id, report) {
  const artifacts = path.join(sessionFolder(profile, id), 'artifacts');
  const nested = '자료 폴더';
  const filename = '결과 #1.txt';
  fs.mkdirSync(path.join(artifacts, nested));
  fs.writeFileSync(path.join(artifacts, nested, filename), '첫 줄\n둘째 줄');
  fs.mkdirSync(path.join(artifacts, 'tab-previews'), {recursive:true});
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  await until('Session folder opened', () => app.visible(role('conversation-folder-open')));
  const folders = await app.texts(role('conversation-folder-open'));
  check(folders.some(label => label.includes(nested)) && !folders.some(label => label.includes('tab-previews')), 'Unexpected artifact folders');
  check((await app.attrs(role('conversation-file-download'), 'download')).includes('notes-1.md'), 'Missing generated note');
  await app.page.click(role('conversation-folder-open'));
  const selector = role('conversation-file-download') + '[download="' + filename + '"]';
  await until('Nested artifact listed', () => app.visible(selector));
  const href = (await app.attrs(selector, 'href'))[0];
  const route = new URL(href);
  check(route.origin === 'https://naru-api.localhost' && route.searchParams.get('conversation') === id
    && route.searchParams.get('path') === 'artifacts/' + nested + '/' + filename, 'Wrong file in the download link');
  const downloads = path.join(profile, 'fixture-download');
  fs.mkdirSync(downloads);
  await app.page.send('Browser.setDownloadBehavior', {behavior:'allow',downloadPath:downloads});
  await app.page.click(selector);
  const saved = path.join(downloads, filename);
  await until('Browser saved the named file', () => fs.existsSync(saved) && fs.readFileSync(saved, 'utf8') === '첫 줄\n둘째 줄', 12000);
  await app.page.click(role('conversation-files-up'));
  await until('Back at artifacts root', () => app.visible(role('conversation-folder-open')));
  await app.page.click(role('conversation-files-close'));
  check(!await app.visible(role('conversation-files')), 'Artifact browser still open');
  const original = fs.readFileSync(path.join(artifacts, 'notes-1.md'));
  await app.page.click(role('file-open') + '[download="notes-1.md"]');
  await until('Generated-file card downloads the note', () => {
    const note = path.join(downloads, 'notes-1.md');
    return fs.existsSync(note) && fs.readFileSync(note).equals(original);
  }, 12000);
  const markdownFolder = path.join(profile, 'fixture-markdown-download');
  fs.mkdirSync(markdownFolder);
  await app.page.send('Browser.setDownloadBehavior', {behavior:'allow',downloadPath:markdownFolder});
  await app.page.click(role('md-file-link') + '[download="notes-1.md"]');
  await until('Markdown link downloads the note', () => {
    const note = path.join(markdownFolder, 'notes-1.md');
    return fs.existsSync(note) && fs.readFileSync(note).equals(original);
  }, 12000);
  await app.page.send('Browser.setDownloadBehavior', {behavior:'default'});
  report.checks.artifactFolders = { nestedDiskFile:true, savedFilename:filename, selectedFileBytes:true,
    generatedCardDownload:true, markdownDownload:true, internalTabPreviewsHidden:true, returnedToRoot:true };
}

async function checkArtifactMkdir(app, profile, id, report) {
  const artifacts = path.join(sessionFolder(profile, id), 'artifacts');
  const existing = 'notes-1.md';
  const original = fs.readFileSync(path.join(artifacts, existing));
  const name = '자료 #1';
  const input = role('conversation-folder-new-name');
  const folder = role('conversation-folder-open') + '[title="artifacts/' + name + '"]';
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  await until('Folder toolbar ready', () => app.visible(role('conversation-files-new-folder') + ':enabled'));
  await app.page.click(role('conversation-files-new-folder'));
  await app.page.typeInto(input, existing);
  await app.page.click(role('conversation-folder-new-save'));
  await until('Existing name rejected', () => app.visible(role('conversation-folder-new-error')));
  check(fs.readFileSync(path.join(artifacts, existing)).equals(original), 'Existing note changed');
  await app.page.typeInto(input, name);
  await app.page.click(role('conversation-folder-new-save'));
  await until('New folder listed', () => app.visible(folder));
  check(fs.statSync(path.join(artifacts, name)).isDirectory(), 'Directory not created');
  await app.page.click(folder);
  await until('New folder open', () => app.visible(role('conversation-files-up') + ':enabled'));
  check(fs.readdirSync(path.join(artifacts, name)).length === 0, 'New folder was not empty');
  await app.page.click(role('conversation-files-up'));
  await until('Folder retained in parent', () => app.visible(folder));
  await app.page.click(role('conversation-files-close'));
  report.checks.artifactMkdir = {name, existingNotePreserved:true, openedEmptyFolder:true, returnedToParent:true};
}

async function checkArtifactPages(app, profile, id, report) {
  const parent = '목록 시험';
  const directory = path.join(sessionFolder(profile,id), 'artifacts', parent);
  fs.mkdirSync(directory);
  for (let i=0; i<203; i++) fs.writeFileSync(path.join(directory, String(i).padStart(3,'0') + '.txt'), String(i));
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const target = role('conversation-folder-open') + '[title="artifacts/' + parent + '"]';
  await until('Large folder listed', () => app.visible(target));
  await app.page.click(target);
  const more = role('conversation-files-more');
  await until('Next page available', () => app.visible(more + ':enabled'));
  const links = role('conversation-file-download');
  check((await app.attrs(links, 'download')).length === 200, 'First page length changed');
  await app.page.click(more);
  await until('Last file available', () => app.visible(links + '[download="202.txt"]'));
  const names = await app.attrs(links, 'download');
  check(names.length === 203 && new Set(names).size === names.length, 'Rows missing or repeated');
  check(!await app.visible(more), 'More button remained on the last page');
  const href = (await app.attrs(links + '[download="202.txt"]', 'href'))[0];
  const file = await app.page.evaluate('fetch(' + q(href) + ').then(r => r.text())');
  check(file === '202', 'Second-page link returned the wrong file');
  await app.page.click(role('conversation-files-close'));
  report.checks.artifactPages = {firstPage:200, total:203, uniqueRows:203, secondPageFileRead:true};
}

async function checkFileCardActions(app, profile, id, report) {
  const directory = path.join(sessionFolder(profile, id), 'artifacts');
  const name = '카드에서 바꾼 이름 #1.md';
  const initial = path.join(directory, 'notes-1.md');
  const bytes = fs.readFileSync(initial);
  const card = n => role('file-row') + '[data-path="artifacts/notes-' + n + '.md"]';
  const openAction = async (number, roleName) => {
    await until('File card ready', () => app.visible(card(number)));
    await app.page.click(card(number) + ' ' + role('file-open'), 'right');
    await app.page.click(card(number) + ' ' + role(roleName));
  };

  await openAction(1, 'file-menu-rename');
  await app.page.typeInto(role('conversation-file-name-input'), name);
  await app.page.click(role('conversation-file-name-save'));
  const renamed = path.join(directory, name);
  await until('File renamed from the card', () => !fs.existsSync(initial) && fs.existsSync(renamed));
  check(fs.readFileSync(renamed).equals(bytes), 'Renaming changed the document contents');

  const second = await app.say('두 번째 메모를 만들어 줘');
  check(second.id === id, 'Second note belongs to a different conversation');
  const note = path.join(directory, 'notes-2.md');
  const restoreBytes = fs.readFileSync(note);
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const listed = role('conversation-file-download') + '[download="notes-2.md"]';
  await until('Note is in the open file panel', () => app.visible(listed));
  await openAction(2, 'file-menu-trash');
  await app.page.click(role('conversation-file-trash-cancel'));
  check(fs.existsSync(note), 'Cancelling moved the document');
  await openAction(2, 'file-menu-trash');
  await app.page.click(role('conversation-file-trash-confirm'));
  await until('Confirmed note moved from its original folder', () => !fs.existsSync(note));
  await until('Open file panel reflects card action', async () => await app.visible(role('conversation-files')) && !await app.visible(listed));
  await until('Trash available', () => app.visible(role('conversation-files-trash-open') + ':not(:disabled)'));
  await app.page.click(role('conversation-files-trash-open'));
  const restore = role('conversation-trash-restore') + '[aria-label="artifacts/notes-2.md 복원"]';
  await until('Card-deleted note appears in this conversation trash', () => app.visible(restore));
  await app.page.click(restore);
  await until('Restored original file', () => fs.existsSync(note) && fs.readFileSync(note).equals(restoreBytes));
  report.checks.cardActions = { renamedFileBytesPreserved:true, cancelledTrashPreservedFile:true, confirmedTrash:true, openPanelUpdated:true, restoredFileBytesPreserved:true };
}

async function checkArtifactMove(app, profile, id, report) {
  const artifacts = path.join(sessionFolder(profile,id),'artifacts');
  const file='초안 #1.txt', folder='초안 묶음', target='도착', nested='정리된 자료';
  const first='원래 옮길 내용', child='하위 문서', existing='기존 파일';
  fs.mkdirSync(path.join(artifacts,target,nested),{recursive:true});
  fs.mkdirSync(path.join(artifacts,folder,'하위'),{recursive:true});
  fs.writeFileSync(path.join(artifacts,file),first,{flag:'wx'});
  fs.writeFileSync(path.join(artifacts,target,file),existing,{flag:'wx'});
  fs.writeFileSync(path.join(artifacts,folder,'하위','문서.md'),child,{flag:'wx'});
  const click=async selector=>{
    await until('File control ready: '+selector,()=>app.visible(selector+':enabled'));
    await app.page.click(selector);
  };
  const open=relative=>click(role('conversation-folder-open')+'[title="artifacts/'+relative+'"]');
  const move=(kind,name)=>click(role('conversation-'+kind+'-move')+'[aria-label="'+name+' 이동"]');
  const confirm=role('conversation-files-move-confirm');
  await click(role('conversation-menu-button'));
  await click(role('conversation-files-open'));
  await move('file',file);
  await open(target);
  await click(role('conversation-files-move-cancel'));
  await move('file',file);
  await open(target);
  await click(confirm);
  await until('Move collision explained',()=>app.visible(role('conversation-files-move-error')));
  check(fs.readFileSync(path.join(artifacts,file),'utf8')===first && fs.readFileSync(path.join(artifacts,target,file),'utf8')===existing,'Conflicting move replaced an item');
  await open(target+'/'+nested);
  await click(confirm);
  const link=role('conversation-file-download')+'[download="'+file+'"]';
  await until('Moved file listed',()=>app.visible(link));
  const href=(await app.attrs(link,'href'))[0];
  check(await app.page.evaluate('fetch('+q(href)+').then(r=>r.ok?r.text():null)')===first && !fs.existsSync(path.join(artifacts,file)),'Moved file not readable at its new path');
  await click(role('conversation-files-up'));
  await until('Destination parent displayed',()=>app.visible(role('conversation-folder-open')+'[title="artifacts/'+target+'/'+nested+'"]'));
  await click(role('conversation-files-up'));
  await move('folder',folder);
  await open(target);
  await click(confirm);
  await open(target+'/'+folder);
  await open(target+'/'+folder+'/하위');
  const childLink=role('conversation-file-download')+'[download="문서.md"]';
  await until('Moved folder contents listed',()=>app.visible(childLink));
  const childHref=(await app.attrs(childLink,'href'))[0];
  check(await app.page.evaluate('fetch('+q(childHref)+').then(r=>r.ok?r.text():null)')===child && !fs.existsSync(path.join(artifacts,folder)),'Moved folder lost its document');
  await click(role('conversation-files-close'));
  report.checks.artifactMove={cancelReturnedToSource:true,collisionPreservedBoth:true,fileReadableAtDestination:true,nestedFolderMoved:true};
}

async function checkFolderRename(app, profile, id, report) {
  const artifacts = path.join(sessionFolder(profile,id),'artifacts');
  const source='자료 초안', taken='기존 폴더', target='완성 자료 #1';
  const nested='하위', filename='확인.txt', content='폴더 이름을 바꾼 뒤에도 남은 본문';
  fs.mkdirSync(path.join(artifacts,source,nested),{recursive:true});
  fs.mkdirSync(path.join(artifacts,taken));
  fs.writeFileSync(path.join(artifacts,source,nested,filename),content,{flag:'wx'});
  const openFolder=relative=>role('conversation-folder-open')+'[title="artifacts/'+relative+'"]';
  const input=role('conversation-file-name-input');
  const save=role('conversation-file-name-save');
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const rename=role('conversation-folder-rename')+'[aria-label="'+source+' 이름 변경"]';
  await until('Folder rename control available',()=>app.visible(rename),3500);
  await app.page.click(rename);
  await app.page.typeInto(input,taken);
  await app.page.click(save);
  await until('Folder name collision reported',()=>app.visible(role('conversation-file-rename-error')));
  check(fs.readFileSync(path.join(artifacts,source,nested,filename),'utf8')===content && fs.readdirSync(path.join(artifacts,taken)).length===0,'Conflicting rename altered a folder');
  await app.page.typeInto(input,target);
  await app.page.click(save);
  await until('Renamed folder shown',()=>app.visible(openFolder(target)));
  check(!fs.existsSync(path.join(artifacts,source)),'Old folder still present');
  await app.page.click(openFolder(target));
  await until('Nested folder shown',()=>app.visible(openFolder(target+'/'+nested)));
  await app.page.click(openFolder(target+'/'+nested));
  const download=role('conversation-file-download')+'[download="'+filename+'"]';
  await until('Nested document reachable',()=>app.visible(download));
  const href=(await app.attrs(download,'href'))[0];
  const body=await app.page.evaluate('fetch('+q(href)+').then(r=>r.ok?r.text():null)');
  check(body===content,'Nested file no longer readable from renamed folder');
  await app.page.click(role('conversation-files-close'));
  report.checks.folderRename={collisionPreserved:true,oldNameGone:true,nestedFileReadable:true,unicodeAndHash:true};
}

async function checkArtifactRename(app, profile, id, report) {
  const artifacts = path.join(sessionFolder(profile, id), 'artifacts');
  const original = fs.readFileSync(path.join(artifacts, 'notes-1.md'));
  const source = '초안.md';
  const taken = 'taken.md';
  const target = '메모 #1 최종.md';
  fs.writeFileSync(path.join(artifacts, source), original, {flag:'wx'});
  fs.writeFileSync(path.join(artifacts, taken), 'existing item', {flag:'wx'});
  const input = role('conversation-file-name-input');
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const rename = role('conversation-file-rename') + '[aria-label="' + source + ' 이름 변경"]';
  await until('Source is listed for renaming', () => app.visible(rename));
  await app.page.click(rename);
  await app.page.typeInto(input, taken);
  await app.page.click(role('conversation-file-name-save'));
  await until('Collision shown inline', () => app.visible(role('conversation-file-rename-error')));
  check(await app.page.evaluate('document.querySelector(' + q(input) + ').value') === taken, 'Name was cleared on collision');
  check(fs.readFileSync(path.join(artifacts, source)).equals(original), 'Source modified on collision');
  check(fs.readFileSync(path.join(artifacts, taken), 'utf8') === 'existing item', 'Sibling replaced');

  await app.page.typeInto(input, target);
  await app.page.click(role('conversation-file-name-save'));
  const link = role('conversation-file-download') + '[download="' + target + '"]';
  await until('Renamed item listed', () => app.visible(link));
  check(!fs.existsSync(path.join(artifacts, source)), 'Old file still exists');
  check(fs.readFileSync(path.join(artifacts, target)).equals(original), 'Renamed file differs');
  const downloads = path.join(profile, 'fixture-rename-download');
  fs.mkdirSync(downloads);
  await app.page.send('Browser.setDownloadBehavior', {behavior:'allow', downloadPath:downloads});
  try {
    await app.page.click(link);
    const saved = path.join(downloads, target);
    await until('Renamed file saved with original bytes', () => fs.existsSync(saved) && fs.readFileSync(saved).equals(original), 12000);
  } finally {
    await app.page.send('Browser.setDownloadBehavior', {behavior:'default'});
    await app.page.click(role('conversation-files-close'));
  }
  report.checks.artifactRename = {collisionPreservedBoth:true, editorKeptName:true, oldNameGone:true, downloadedName:target, originalBytes:true};
}

async function checkArtifactAdd(app, profile, id, report) {
  const dir = path.join(sessionFolder(profile, id), 'artifacts', '받은 자료');
  fs.mkdirSync(dir);
  const filename = '원본 #1.bin';
  const chosen = path.join(profile, filename);
  const limit = 16 * 1024 * 1024;
  const bytes = Buffer.alloc(1024 * 1024 + 17, 0x80);
  bytes[0] = 0;
  bytes[bytes.length - 1] = 255;
  fs.writeFileSync(chosen, bytes, {flag:'wx'});
  fs.writeFileSync(path.join(dir, 'existing.bin'), 'previous bytes', {flag:'wx'});
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const targetFolder = role('conversation-folder-open') + '[title="artifacts/받은 자료"]';
  await until('Upload destination listed', () => app.visible(targetFolder));
  await app.page.click(targetFolder);
  await until('Upload destination opened', () => app.visible(role('conversation-file-download') + '[download="existing.bin"]'));
  let chooser;
  const onChooser = event => { if (event.method === 'Page.fileChooserOpened') chooser = event.params; };
  app.page.listeners.push(onChooser);
  await app.page.send('Page.enable');
  await app.page.send('Page.setInterceptFileChooserDialog', {enabled:true});
  const pick = async (selected = [chosen], expectedReview) => {
    chooser = null;
    await app.page.click(role('conversation-files-add'));
    await until('File picker opened', () => chooser && chooser.backendNodeId);
    check(chooser.mode === 'selectMultiple', 'Picker did not accept multiple files');
    await app.page.send('DOM.setFileInputFiles', {backendNodeId:chooser.backendNodeId, files:selected});
    const review = expectedReview || (selected.length === 1 ? 'conversation-file-add-name' : 'artifact-add-batch');
    await until('Picked files can be reviewed', () => app.visible(role(review)));
  };
  try {
    await pick();
    check(!fs.existsSync(path.join(dir, filename)), 'Picking a file wrote it immediately');
    await app.page.click(role('conversation-file-add-cancel'));
    check(!fs.existsSync(path.join(dir, filename)), 'Cancel wrote the file');
    await pick();
    await app.page.typeInto(role('conversation-file-add-name'), 'existing.bin');
    await app.page.click(role('conversation-file-add-save'));
    await until('Existing file conflict shown', () => app.visible(role('conversation-file-add-error')));
    check(fs.readFileSync(path.join(dir, 'existing.bin'), 'utf8') === 'previous bytes', 'Existing file was overwritten');
    await app.page.typeInto(role('conversation-file-add-name'), filename);
    await app.page.click(role('conversation-file-add-save'));
    await until('New file listed', () => app.visible(role('conversation-file-download') + '[download="' + filename + '"]'));
    check(fs.readFileSync(path.join(dir, filename)).equals(bytes), 'Binary bytes changed when added');
    check(!fs.existsSync(path.join(path.dirname(dir), filename)), 'File appeared at artifacts root');

    const oversize = path.join(profile, '한도 초과.bin');
    fs.closeSync(fs.openSync(oversize, 'wx'));
    fs.truncateSync(oversize, limit + 1);
    await pick([oversize], 'conversation-file-add-error');
    check(!fs.existsSync(path.join(dir, path.basename(oversize))), 'Oversized file was written');
    const sourceNames = ['첫 메모.txt', 'existing.bin', '경계 #100%.bin'];
    const maximum = Buffer.alloc(limit, 0xa5);
    maximum[0] = 0;
    maximum[limit - 1] = 254;
    const sourceBytes = [Buffer.from('첫 번째'), Buffer.from([1, 2, 0, 200]), maximum];
    const sources = sourceNames.map((name, i) => {
      const file = path.join(profile, name);
      fs.writeFileSync(file, sourceBytes[i], {flag:'wx'});
      return file;
    });
    const contents = name => fs.readFileSync(path.join(dir, name));
    const present = name => fs.existsSync(path.join(dir, name));
    await pick(sources);
    check(!present(sourceNames[0]) && !present(sourceNames[2]), 'Batch preview wrote a file');
    await app.page.click(role('artifact-add-batch-cancel'));
    check(!present(sourceNames[0]) && !present(sourceNames[2]), 'Batch cancel wrote a file');
    await pick(sources);
    await app.page.click(role('artifact-add-batch-confirm'));
    await until('Conflict pauses the batch', () => app.visible(role('artifact-add-batch-name')));
    check(contents(sourceNames[0]).equals(sourceBytes[0]) && !present(sourceNames[2]), 'Batch did not pause at the collision');
    check(contents('existing.bin').toString() === 'previous bytes', 'Batch replaced a sibling');
    const recovered = '이름을 바꾼 파일.bin';
    await app.page.typeInto(role('artifact-add-batch-name'), recovered);
    await app.page.click(role('artifact-add-batch-confirm'));
    const maximumLink = role('conversation-file-download') + '[download="' + sourceNames[2] + '"]';
    await until('Batch completed in chosen folder', () => app.visible(maximumLink), 20000);
    check(contents(recovered).equals(sourceBytes[1]) && contents(sourceNames[2]).equals(sourceBytes[2]), 'Batch retry changed binary contents');
    check(contents(sourceNames[0]).equals(sourceBytes[0]) && contents('existing.bin').toString() === 'previous bytes', 'Batch retry changed prior files');
    const downloads = path.join(profile, 'artifact-add-download');
    fs.mkdirSync(downloads);
    await app.page.send('Browser.setDownloadBehavior', {behavior:'allow', downloadPath:downloads});
    try {
      await app.page.click(maximumLink);
      const saved = path.join(downloads, sourceNames[2]);
      await until('Maximum-size original downloaded', () => fs.existsSync(saved) && fs.statSync(saved).size === limit, 20000);
      check(fs.readFileSync(saved).equals(maximum), 'Downloaded original bytes differ');
    } finally {
      await app.page.send('Browser.setDownloadBehavior', {behavior:'default'});
    }
    report.checks.artifactBatchAdd = {selectedFiles:3,previewAndCancelWroteNothing:true,conflictPreservedOriginal:true,retriedWithNewName:true,allThreeBytesMatch:true,downloadedOriginalBytes:limit,oversizeRejectedAt:limit+1};
  } finally {
    await app.page.send('Page.setInterceptFileChooserDialog', {enabled:false});
    app.page.listeners.splice(app.page.listeners.indexOf(onChooser), 1);
    await app.page.click(role('conversation-files-close'));
  }
  report.checks.artifactAdd = {singleFileReview:true, cancelWroteNothing:true, collisionPreservedSibling:true, addedInChosenFolder:filename, binaryBytes:bytes.length};
}

async function checkTrashPages(app, profile, id, report) {
  const session = sessionFolder(profile, id);
  const oldest = '예전자료.txt';
  const bytes = Buffer.from('두 번째 페이지에서 복원한 자료\n');
  for (let n = 0; n <= 200; n++) {
    const name = n ? 'file-' + n + '.txt' : oldest;
    const dir = path.join(session, '.internal', 'trash', n.toString(16).padStart(32, '0'));
    fs.mkdirSync(dir, {recursive:true});
    fs.writeFileSync(path.join(dir, 'item.json'), JSON.stringify({version:1, path:'artifacts/' + name, name, trashed_at:1000 + n}));
    fs.writeFileSync(path.join(dir, 'content'), n ? 'sample' : bytes);
  }
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  await until('Open trash enabled', () => app.visible(role('conversation-files-trash-open') + ':enabled'));
  await app.page.click(role('conversation-files-trash-open'));
  const row = role('conversation-trash-restore');
  const oldRow = row + '[aria-label="artifacts/' + oldest + ' 복원"]';
  await until('First 200 trash items', async () => await app.visible(row) === 200);
  check(!await app.visible(oldRow), 'Oldest item appeared on the first page');
  await app.page.click(role('conversation-trash-more'));
  await until('Next page appended', async () => await app.visible(row) === 201 && await app.visible(oldRow));
  await app.page.click(oldRow);
  const restored = path.join(session, 'artifacts', oldest);
  await until('Restore from page two', async () => fs.existsSync(restored) && !await app.visible(oldRow));
  check(fs.readFileSync(restored).equals(bytes), 'Restored content changed');
  report.checks.trashPages = {firstPage:200, afterMore:201, restoredName:oldest, restoredBytes:bytes.length};
}

async function checkTrashPurge(app, profile, id, report) {
  const session = sessionFolder(profile, id);
  const victim = 'artifacts/버린 #파일.txt', other = 'artifacts/보관할 파일.txt';
  async function moveToTrash(relative, body) {
    fs.writeFileSync(path.join(session, relative), body, {flag:'wx'});
    const reply = await app.command({type:'ai_session_artifact_trash', conversation_id:id, path:relative});
    check(reply.ok && /^[0-9a-f]{32}$/.test(reply.trashed?.id), 'Could not stage a trash item');
    return path.join(session, '.internal', 'trash', reply.trashed.id, 'content');
  }
  const priorContent = await moveToTrash(victim, 'oldest bytes');
  const content = await moveToTrash(victim, 'old material');
  const targetId = path.basename(path.dirname(content));
  const otherContent = await moveToTrash(other, 'keep material');
  fs.writeFileSync(path.join(session, victim), 'replacement', {flag:'wx'});
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  await until('Open trash enabled', () => app.visible(role('conversation-files-trash-open') + ':enabled'));
  await app.page.click(role('conversation-files-trash-open'));
  const purgeByPath = role('conversation-trash-purge') + '[aria-label="' + victim + ' 영구 삭제"]';
  const remove = role('conversation-trash-item') + '[data-id="' + targetId + '"] ' + purgeByPath;
  await until('Both versions listed before choosing one', async () => await app.visible(purgeByPath) === 2 && await app.visible(remove));
  await app.page.click(remove);
  const prompt = (await app.texts(role('conversation-trash-purge-question'))).join(' ');
  check(prompt.includes(victim), 'Deletion confirmation did not name the chosen file');
  await app.page.click(role('conversation-trash-purge-cancel'));
  check(fs.readFileSync(content, 'utf8') === 'old material', 'Cancel lost the trashed bytes');
  await app.page.click(remove);
  await app.page.click(role('conversation-trash-purge-confirm'));
  await until('Confirmed file gone from storage and list', async () => !fs.existsSync(content) && !await app.visible(remove));
  const restoreOther = role('conversation-trash-restore') + '[aria-label="' + other + ' 복원"]';
  await until('Other trash item remains available', () => app.visible(restoreOther));
  check(fs.readFileSync(path.join(session, victim), 'utf8') === 'replacement', 'Purge removed a replacement at the original path');
  check(fs.readFileSync(priorContent, 'utf8') === 'oldest bytes' && await app.visible(purgeByPath) === 1, 'Purge changed a second saved version of the same path');
  check(fs.readFileSync(otherContent, 'utf8') === 'keep material', 'Purge changed a sibling in the trash');
  await app.page.click(restoreOther);
  await until('Sibling restored normally', () => fs.existsSync(path.join(session, other)));
  check(fs.readFileSync(path.join(session, other), 'utf8') === 'keep material', 'Restored sibling content changed');
  report.checks.trashPurge = {confirmationNamedPath:true, canceledBytesIntact:true, confirmedBytesRemoved:true, replacementPreserved:true, olderVersionPreserved:true, siblingRestored:true};
}

async function trashTestFile(app, profile, id) {
  const dir = path.join(sessionFolder(profile, id), 'artifacts', '삭제 시험');
  const name = '복원 #1.bin';
  const file = path.join(dir, name);
  const bytes = Buffer.from([35, 0, 255, 128]);
  fs.mkdirSync(dir);
  fs.writeFileSync(file, bytes, {flag:'wx'});
  await app.page.click(role('conversation-menu-button'));
  await app.page.click(role('conversation-files-open'));
  const folder = role('conversation-folder-open') + '[title="artifacts/삭제 시험"]';
  await until('Trash fixture folder listed', () => app.visible(folder));
  await app.page.click(folder);
  const trash = role('conversation-file-trash') + '[aria-label="' + name + ' 휴지통으로 옮기기"]';
  await until('Trash action visible', () => app.visible(trash));
  const [url] = await app.attrs(role('conversation-file-download') + '[download="' + name + '"]', 'href');
  await app.page.click(trash);
  await app.page.click(role('conversation-file-trash-cancel'));
  check(fs.readFileSync(file).equals(bytes), 'Cancel moved the source');
  await app.page.click(trash);
  await app.page.click(role('conversation-file-trash-confirm'));
  await until('Trashed file removed from folder', async () => !fs.existsSync(file) && !await app.visible(trash));
  const available = await app.page.evaluate('fetch(' + q(url) + ',{cache:"no-store"}).then(r=>r.ok)');
  check(!available, 'Trashed content was still downloadable at its old path');
  await app.page.click(role('conversation-files-close'));
  return {id, file, bytes, name};
}

async function restoreTrashAfterRestart(project, profile, env, evidence, item, report) {
  const {id, file, bytes, name} = item;
  fs.writeFileSync(file, 'new sibling', {flag:'wx'});
  await withApp(project, profile, env, evidence, async app => {
    check((await app.command({type:'ai_select_conversation', id})).ok, 'Cannot reopen conversation for restore');
    await until('Conversation menu ready', () => app.visible(role('conversation-menu-button')));
    await app.page.click(role('conversation-menu-button'));
    await app.page.click(role('conversation-files-open'));
    await until('Open trash enabled', () => app.visible(role('conversation-files-trash-open') + ':not(:disabled)'));
    await app.page.click(role('conversation-files-trash-open'));
    const restore = role('conversation-trash-restore') + '[aria-label="artifacts/삭제 시험/' + name + ' 복원"]';
    await until('Saved trash item listed after restart', () => app.visible(restore));
    await app.page.click(restore);
    await until('Restore conflict shown', () => app.visible(role('conversation-trash-error')));
    check(fs.readFileSync(file, 'utf8') === 'new sibling', 'Restore overwrote an existing file');
    fs.renameSync(file, path.join(path.dirname(file), '충돌 보관.bin'));
    await app.page.click(restore);
    await until('File restored byte for byte', () => fs.existsSync(file) && fs.readFileSync(file).equals(bytes));
    await until('Restored file removed from trash', async () => !await app.visible(restore));
    report.checks.artifactTrash = {cancelPreservedSource:true, originalLinkUnavailable:true, recoveredAfterRestart:true, collisionPreservedSibling:true, restoredName:name, restoredBytes:bytes.length};
  });
}

// Resume a saved conversation whose tool result includes an image. Prepare only this
// disposable transcript while the browser is closed, then use the normal file card.
function seedSavedArtifact(profile, id, filename, bytes) {
  const session = sessionFolder(profile, id);
  const rowFile = path.join(session, 'messages.jsonl');
  const rows = fs.readFileSync(rowFile, 'utf8').trimEnd().split(/\r?\n/).map(line => JSON.parse(line));
  const output = rows.find(row => row.role === 'toolResult' && row.toolName === 'write_file' && Array.isArray(row.details?.filesChanged));
  check(output, 'Saved artifact row missing');
  const relative = 'artifacts/' + filename;
  output.details.filesChanged.push(relative);
  fs.writeFileSync(path.join(session, 'artifacts', filename), bytes, {flag:'wx'});
  fs.writeFileSync(rowFile, rows.map(row => JSON.stringify(row)).join('\n') + '\n');
  return relative;
}

async function checkSavedDocumentPreviews(project, profile, env, evidence, id, report) {
  const {packFixtureParts, buildPptxFixture, buildXlsxFixture} = require('./helpers/cef-document-fixture.cjs');
  const fixtures = path.join(profile, 'document-fixtures');
  const doc = '보고서 #1.docx', hwpx = '목록 한글.hwpx', broken = '손상된 문서.docx';
  const body = '한글 보고서 <초안>';
  const docFile = packFixtureParts(fixtures, doc, {
    '[Content_Types].xml':'<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>',
    'word/document.xml':'<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>한글 보고서 &lt;초안&gt;</w:t></w:r></w:p></w:body></w:document>',
  });
  const docBytes = fs.readFileSync(docFile);
  const relative = seedSavedArtifact(profile, id, doc, docBytes);
  const hwpFile = packFixtureParts(fixtures, hwpx, {
    mimetype:'application/hwp+zip',
    'Contents/content.hpf':'<package xmlns="http://www.idpf.org/2007/opf"><manifest><item id="s" href="Contents/section0.xml" media-type="application/xml"/></manifest><spine><itemref idref="s"/></spine></package>',
    'Contents/section0.xml':'<hs:sec xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section" xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph"><hp:p><hp:run><hp:t>한글 문서 본문</hp:t></hp:run></hp:p></hs:sec>',
  });
  const dir = path.join(sessionFolder(profile, id), 'artifacts');
  const officeSamples = [buildPptxFixture(fixtures), buildXlsxFixture(fixtures)];
  for (const file of [hwpFile, ...officeSamples.map(sample => sample.file)]) {
    fs.copyFileSync(file, path.join(dir, path.basename(file)), fs.constants.COPYFILE_EXCL);
  }
  fs.writeFileSync(path.join(dir, broken), 'not a document', {flag:'wx'});
  await withApp(project, profile, env, evidence, async app => {
    check((await app.command({type:'ai_select_conversation',id})).ok, 'Could not open fixture conversation');
    const card = role('file-row') + '[data-path="' + relative + '"]';
    const menu = card + ' ' + role('file-menu-button');
    await until('Word file card ready', () => app.visible(menu));
    await app.page.click(menu);
    await app.page.click(card + ' ' + role('file-menu-document-preview'));
    const cardText = card + ' ' + role('file-preview-text');
    await until('Word text extracted as literal text', () => app.page.evaluate(`(() => {const e=document.querySelector(${q(cardText)});return e?.textContent.includes(${q(body)}) && !e.childElementCount})()`));
    const href = (await app.attrs(card + ' ' + role('file-open') + '[download]', 'href'))[0];
    check(!new URL(href).searchParams.has('format'), 'Original Word download was replaced');
    const original = await app.page.evaluate(`fetch(${q(href)}).then(async r => r.ok ? Array.from(new Uint8Array(await r.arrayBuffer())) : [])`);
    check(Buffer.from(original).equals(docBytes), 'Downloaded Word package changed');
    await app.page.click(card + ' ' + role('file-preview-close'));
    await app.page.click(role('conversation-menu-button'));
    await app.page.click(role('conversation-files-open'));
    const row = name => role('conversation-file-preview-open') + '[data-path="artifacts/' + name + '"]';
    await until('Panel-only Korean document listed', () => app.visible(row(hwpx)));
    await app.page.click(row(hwpx));
    await until('HWPX body visible', async () => (await app.texts(role('conversation-file-preview-text'))).some(s => s.includes('한글 문서 본문')));
    for (const sample of officeSamples) {
      await app.page.click(row(path.basename(sample.file)));
      await until('Expected document body for ' + path.extname(sample.file), async () => {
        const body = (await app.texts(role('conversation-file-preview-text'))).join('\n');
        return sample.visible.every(part => body.includes(part)) && sample.hidden.every(part => !body.includes(part));
      });
    }
    await app.page.click(row(broken));
    await until('Unreadable document explained', async () => (await app.texts(role('conversation-file-preview-note'))).some(s => /손상|지원하지|아닙|올바르|못했|없습니다/.test(s)));
    await app.page.click(role('conversation-file-preview-close'));
    report.checks.documentFilePreviews = {wordCardLiteralText:true,originalDownloadByteIdentical:true,hwpxPanelOnly:true,visibleSlidesAndSheetCells:true,privateNotesAndHiddenDataExcluded:true,damagedDocumentMessage:true};
  });
}

async function checkSavedPdfPreview(project, profile, env, evidence, id, bytes, report) {
  const filename = '읽을 문서 #1.pdf';
  const relative = seedSavedArtifact(profile, id, filename, bytes);
  await withApp(project, profile, env, evidence, async app => {
    check((await app.command({type:'ai_select_conversation', id})).ok, 'Could not reopen PDF conversation');
    const row = '[data-role="file-row"][data-path="' + relative + '"]';
    const menu = row + ' [data-role="file-menu-button"]';
    await until('PDF card ready', () => app.visible(menu));
    await app.page.click(menu);
    await app.page.click(row + ' [data-role="file-menu-pdf-preview"]');
    await until('PDF helper returned the printed fixture text', async () =>
      (await app.texts(row + ' [data-role="file-preview-text"]')).some(s => s.replace(/\s/g,'').includes('NaruPDFpreview23')), 20000);
    check(await app.visible(row + ' [data-role="file-open"][download]'), 'PDF download link missing');
    report.checks.pdfFilePreview = {printedInChromium:true, name:filename, textExtracted:true, downloadAvailable:true};
  });
}

async function checkSavedImagePreview(project, profile, env, evidence, id, report) {
  const filename = '차트 #1.png';
  const relative = seedSavedArtifact(profile, id, filename, PNG);
  await withApp(project, profile, env, evidence, async app => {
    check((await app.command({type:'ai_select_conversation', id})).ok, 'Could not reopen saved conversation');
    const row = '[data-role="file-row"][data-path="' + relative + '"]';
    const menu = row + ' [data-role="file-menu-button"]';
    await until('Saved image card', () => app.visible(menu));
    await app.page.click(menu);
    await app.page.click(row + ' [data-role="file-menu-image-preview"]');
    await until('Preview decoded selected disk image', () => app.page.evaluate(
      '(() => { const image = document.querySelector(\'[data-role="image-preview-img"]\'); return !!image && image.complete && image.naturalWidth === 1 && image.naturalHeight === 1; })()'
    ));
    check((await app.texts('[data-role="image-preview-title"]'))[0] === filename, 'Preview is for a different file');
    await app.page.send('Emulation.setDeviceMetricsOverride', {width:390,height:780,deviceScaleFactor:1,mobile:false});
    try {
      await until('Preview fits narrow width', () => app.page.evaluate(
        '(() => { const rect = document.querySelector(\'[data-role="image-preview"]\').getBoundingClientRect(); return innerWidth === 390 && rect.width > 0 && rect.left >= 0 && rect.right <= innerWidth + 1; })()'
      ));
      await app.page.key('Escape', 'Escape', 27);
      await until('Preview closed with Escape', async () => !await app.visible('[data-role="image-preview"]'));
      check(await app.page.evaluate('document.activeElement === document.querySelector(' + q(menu) + ')'), 'Focus did not return to file menu');
    } finally {
      await app.page.send('Emulation.clearDeviceMetricsOverride');
    }
    report.checks.imageFilePreview = {reopenedSavedConversation:true, selectedFilename:filename, decodedDimensions:[1,1], narrowViewport:390, escapeReturnedFocus:true};
  });
}

async function run(project, keep, focus) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'outputs-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-outputs-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const server = http.createServer((request, response) => {
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
    response.end('<!doctype html><html><head><meta charset="utf-8"><title>' + PAGE_TITLE + '</title></head><body><p>' + (request.url === '/pdf-text' ? 'Naru PDF preview 23' : '시험 문장입니다.') + '</p></body></html>');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const origin = 'http://127.0.0.1:' + server.address().port;
  const base = { NARU_AGENT_RT: '1', NARU_TEST_CHAT_FIXTURE: 'echo' };
  let stage = 'files';
  let imageSession, trashed, pdfSample, inventorySession, documentSession;
  try {
    // ---- 1. files and images of an answer, the card of the made file ----
    await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'artifact' }, evidence, async app => {
      const first = await app.say(['conversation-share','conversation-export'].includes(focus) ? '공유 시험 <자료> & 메모' : focus === 'conversation-search' ? '기차 시간 첫 메모 <아침 8시>' : '메모를 만들어 줘');
      if (focus === 'conversation-search') {
        const later = '기차 시간 다시 확인 <저녁 7시>';
        await app.say(later);
        const role = name => '[data-role="conversation-search-'+name+'"]';
        await app.page.click('[data-role="conversation-menu-button"]');
        await app.page.click(role('open'));
        await until('Conversation search loaded',()=>app.page.evaluate("!!document.querySelector('[data-role=conversation-search-input]:enabled')"));
        await app.page.typeInto(role('input'),'기차 시간');
        await app.page.click(role('go'));
        await until('Both user messages found',async()=>await app.visible(role('result')+'[data-search-role=user]')===2);
        const fullText = () => app.page.evaluate("document.querySelector('[data-role=conversation-search-full]').textContent");
        await app.page.click(role('result')+'[data-search-role=user]');
        check((await fullText()).includes('아침 8시'),'Wrong first passage');
        await app.page.click(role('next'));
        check((await fullText()).includes('저녁 7시'),'Next result did not open the later passage');
        check(await app.page.evaluate("!document.querySelector('[data-role=conversation-search-full]').children.length"),'Message markup was interpreted');
        await app.page.click(role('close'));
        check(await app.page.evaluate("document.activeElement?.dataset.role==='conversation-menu-button'"),'Focus did not return to the conversation menu');
        report.checks.conversationSearch={matchingUserMessages:2,earlierMessageFound:true,nextResultOpened:true,literalMarkup:true,returnedFocus:true};
      }
      if (focus === 'pinned-summary') {
        const note='환승 계획\n오후 두 시 <중앙역>';
        const pin=async()=>{await app.page.click(role('conversation-menu-button'));await app.page.click(role('conversation-summary-open'));};
        await pin();
        await app.page.typeInto(role('pinned-summary-input'),note);
        await app.page.click(role('pinned-summary-save'));
        const text=()=>app.page.evaluate("document.querySelector('[data-role=pinned-summary-text]')?.textContent");
        await until('Personal summary saved',async()=>await text()===note);
        const stale=await app.command({type:'ai_pin_conversation_summary',id:first.id,previous:null,summary:'오래된 창'});
        check(!stale.ok && await text()===note,'An older editor replaced the saved note');
        await app.page.send('Page.reload');
        await until('Personal summary restored after reload',async()=>await text()===note);
        check((await app.command({type:'ai_new_conversation',project_id:null})).ok,'Could not switch conversations');
        await until('Summary hidden in other conversation',async()=>(await app.ai()).workspace.active_id!==first.id && !await app.visible(role('pinned-summary')));
        const pending=(await app.ai()).workspace.conversations.find(c=>c.id===first.id);
        check(pending && !('pinned_summary' in pending),'Background conversation exposed the summary');
        check((await app.command({type:'ai_select_conversation',id:first.id})).ok,'Could not reopen original');
        await until('Original summary visible',async()=>await text()===note);
        await pin();
        await app.page.click(role('pinned-summary-unpin'));
        await until('Summary unpinned',async()=>!await app.visible(role('pinned-summary')));
        report.checks.pinnedSummary={multilinePlainText:true,restoredAfterReload:true,staleEditRejected:true,onlyActiveConversation:true,unpinned:true};
      }
      if (focus === 'tasks-search') {
        const needle='환승 승강장';
        await app.say(needle+' <동쪽 출구>');
        await app.say('도착한 뒤에는 안내소에서 만납니다.');
        check((await app.command({type:'ai_rename_conversation',id:first.id,title:'첫 여행 준비'})).ok,'Failed to name the first conversation');
        check((await app.command({type:'ai_new_conversation',project_id:null})).ok,'Failed to create a second conversation');
        await until('New conversation active',async()=>(await app.ai()).workspace.active_id!==first.id);
        const second=await app.say(needle+' <서쪽 출구>');
        check(first.id!==second.id,'Second message went to the wrong conversation');
        check((await app.command({type:'ai_rename_conversation',id:second.id,title:'돌아오는 일정'})).ok,'Failed to name the second conversation');
        const tasksUrl=A.CONVERSATION.replace('conversation.html','tasks.html');
        await H.openTab(app.port,tasksUrl);
        const tasks=(await H.attach(app.port,t=>t.url.startsWith(tasksUrl),'Tasks search')).cdp;
        const role=name=>'[data-role="task-transcript-'+name+'"]';
        try {
          await until('Full-text search entry ready',()=>tasks.evaluate("!!document.querySelector('[data-role=task-transcript-toggle]')"));
          await tasks.click(role('toggle'));
          await tasks.typeInto(role('input'),needle);
          await tasks.click(role('go'));
          await until('Both local conversation bodies matched',()=>tasks.evaluate("document.querySelectorAll('[data-role=task-transcript-result]').length===2"));
          const result=role('result')+'[data-conversation-id="'+first.id+'"]';
          check(await tasks.evaluate('document.querySelector('+q(result)+').textContent.includes("<동쪽 출구>")'),'Earlier message missing from excerpt');
          await tasks.click(result+' '+role('open'));
          await until('Chosen original conversation opened',async()=>(await app.ai()).workspace.active_id===first.id);
          report.checks.tasksTranscriptSearch={matchedConversations:2,earlierMessageFound:true,selectedOriginal:true};
        } finally { tasks.close(); }
      }
      if (focus === 'conversation-share' || focus === 'conversation-export') await require('./helpers/cef-share-flow.cjs')(app, project, profile, report, focus === 'conversation-export');
      if (focus === 'pdf-preview' || focus === 'artifact-pdf-panel') {
        const url = origin + '/pdf-text';
        await H.openTab(app.port, url);
        const {cdp} = await H.attach(app.port, target => target.url === url, 'PDF source');
        try {
          await until('Fixture page ready to print', () => cdp.evaluate("document.body?.textContent.includes('Naru PDF preview 23')"));
          if (focus === 'artifact-pdf-panel') await cdp.evaluate(`(() => {
            for (let i = 2; i <= 31; i++) {
              const page = document.createElement('div');
              page.style.breakBefore = 'page';
              page.textContent = i === 31 ? 'excluded last page' : 'Page ' + i;
              document.body.append(page);
            }
          })()`);
          const {data} = await cdp.send('Page.printToPDF',{printBackground:true});
          const pdfBytes = Buffer.from(data, 'base64');
          if (focus === 'artifact-pdf-panel') await checkArtifactPdfPanel(app, profile, first.id, pdfBytes, report);
          else pdfSample = {id:first.id, bytes:pdfBytes};
        } finally { cdp.close(); }
      }
      if (!focus || focus === 'image-preview') imageSession = first.id;
      if (!focus || focus === 'conversation-actions') await checkConversationActions(app, first.id, report);
      if (focus === 'file-card-actions') await checkFileCardActions(app, profile, first.id, report);
      if (focus === 'file-open-with') {
        const card = '[data-role="file-row"][data-path="artifacts/notes-1.md"]';
        await until('Note card is ready', () => app.visible(card));
        const note = path.join(sessionFolder(profile, first.id), 'artifacts', 'notes-1.md');
        const moved = note + '.moved';
        fs.renameSync(note, moved);
        try {
          await app.page.click(card + ' ' + role('file-open'), 'right');
          await until('Native app choice is offered', () => app.visible(card + ' ' + role('file-menu-open-with')));
          await app.page.click(card + ' ' + role('file-menu-open-with'));
          await until('Host reports the missing artifact on its card', async () =>
            (await app.texts(role('file-status'))).some(text => text.includes('파일을 찾을 수 없습니다')));
          report.checks.openWith = { contextMenuOpened: true, nativeCommandRejectedMissingFile: true };
        } finally { fs.renameSync(moved, note); }
      }
      if (focus === 'document-previews') documentSession = first.id;
      if (focus === 'turn-artifacts') inventorySession = first.id;
      if (focus === 'artifact-image-panel') await checkArtifactImagePanel(app, profile, first.id, report);
      if (!focus || focus === 'artifact-text-panel') await checkArtifactTextPanel(app, profile, first.id, report);
      if (!focus || focus === 'artifact-folder') await checkArtifactFolder(app, profile, first.id, report);
      if (!focus || focus === 'artifact-move') await checkArtifactMove(app,profile,first.id,report);
      if (!focus || focus === 'folder-rename') await checkFolderRename(app, profile, first.id, report);
      if (!focus || focus === 'artifact-mkdir') await checkArtifactMkdir(app, profile, first.id, report);
      if (!focus || focus === 'artifact-pages') await checkArtifactPages(app, profile, first.id, report);
      if (!focus || focus === 'artifact-rename') await checkArtifactRename(app, profile, first.id, report);
      if (!focus || focus === 'artifact-add') await checkArtifactAdd(app, profile, first.id, report);
      if (focus === 'trash-purge') await checkTrashPurge(app, profile, first.id, report);
      if (focus === 'trash-pages') await checkTrashPages(app, profile, first.id, report);
      if (!focus || focus === 'artifact-trash') trashed = await trashTestFile(app, profile, first.id);
      if (focus) return;
      const written = first.tail.find(r => r.role === 'toolResult');
      check(written && written.toolName === 'write_file' && !written.isError && JSON.stringify(written.details.filesChanged) === '["artifacts/notes-1.md"]',
        'The write: ' + JSON.stringify(written && { tool: written.toolName, isError: written.isError, details: written.details }));
      // The link of the answer goes to the session-file route of this conversation and downloads.
      await until('Link of the answer', async () => await app.visible('[data-role="md-file-link"][data-kind="download"]') === 1, 15_000, 200);
      const href = (await app.attrs('[data-role="md-file-link"]', 'href'))[0];
      check(href.includes('/v1/session-file?conversation=' + encodeURIComponent(first.id)) && href.endsWith('path=artifacts/notes-1.md'), 'The address of the link: ' + href);
      check((await app.attrs('[data-role="md-file-link"]', 'download'))[0] !== null, 'The link has no download attribute');
      const body = await app.page.evaluate('fetch(' + q(href) + ').then(async r => ({ status: r.status, type: r.headers.get("content-type"), text: await r.text() }))');
      check(body.status === 200 && body.text.includes('# 메모 1') && !/html/i.test(body.type || ''), 'The file through the route: ' + JSON.stringify(body));
      report.checks.linkDownloads = true;
      // The picture does not exist yet: its name is shown as a link, no broken image.
      await until('Fallback of the image', async () => await app.visible('[data-role="md-image-failed"]') === 1, 15_000, 300);
      check(await app.visible('img[data-role="md-image"]') === 0, 'A broken image stays on the page');
      report.checks.missingImageIsALink = true;
      // The card of the turn that ended.
      await until('File card', async () => await app.visible('[data-role="file-card"][data-kind="created"]') === 1, 15_000, 300);
      check((await app.texts('[data-role="file-card-title"]')).join('|') === '만든 파일', 'Card title: ' + JSON.stringify(await app.texts('[data-role="file-card-title"]')));
      check((await app.texts('[data-role="file-name"]')).join('|') === 'notes-1.md', 'Card file: ' + JSON.stringify(await app.texts('[data-role="file-name"]')));
      check((await app.attrs('[data-role="file-open"]', 'href'))[0] === href, 'The card opens another address than the link');
      report.checks.createdCard = true;
      await delay(300);
      await app.shot('r5b-file-card');

      // The picture is put where the answer points; the next answer shows it.
      const sessions = path.join(profile, 'naru', 'ai', 'sessions');
      const folder = fs.readdirSync(sessions).find(entry => entry.endsWith('_' + first.id));
      check(folder && fs.existsSync(path.join(sessions, folder, 'artifacts', 'notes-1.md')), 'No session folder with the note');
      fs.writeFileSync(path.join(sessions, folder, 'artifacts', 'chart.png'), PNG);
      await app.say('하나 더 만들어 줘');
      await until('Image of the second answer', () => app.page.evaluate('[...document.querySelectorAll(\'img[data-role="md-image"]\')].some(img => img.complete && img.naturalWidth > 0)'), 20_000, 300);
      const sources = await app.attrs('img[data-role="md-image"]', 'src');
      check(sources.some(src => src.includes('conversation=' + encodeURIComponent(first.id)) && src.endsWith('path=artifacts/chart.png')), 'Image addresses: ' + JSON.stringify(sources));
      check(await app.visible('[data-role="md-image-single"]') >= 1, 'The image is not in its preview box');
      await until('Second card', async () => (await app.texts('[data-role="file-name"]')).includes('notes-2.md'), 15_000, 300);
      report.checks.imageShown = true;
      await delay(300);
      await app.shot('r5b-image-and-card');
    });

    if (documentSession) {
      stage = 'document file previews';
      await checkSavedDocumentPreviews(project, profile, base, evidence, documentSession, report);
    }
    if (inventorySession) {
      stage = 'turn artifact inventory';
      await checkTurnArtifactInventory(project, profile, base, evidence, inventorySession, report);
    }
    if (trashed) {
      stage = 'restore trashed file';
      await restoreTrashAfterRestart(project, profile, base, evidence, trashed, report);
    }
    if (pdfSample) {
      stage = 'PDF text preview';
      await checkSavedPdfPreview(project, profile, base, evidence, pdfSample.id, pdfSample.bytes, report);
    }
    if (imageSession) {
      stage = 'image preview';
      await checkSavedImagePreview(project, profile, base, evidence, imageSession, report);
    }

    // ---- 2. a citation of a fetched page ----
    stage = 'citation';
    if (!focus) await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'cite', NARU_TEST_RT_FIXTURE_ORIGIN: origin, NARU_TEST_WEBFETCH_LOOPBACK: '1' }, evidence, async app => {
      const cited = await app.say('가져와서 인용해 줘');
      const fetched = cited.tail.find(r => r.role === 'toolResult');
      check(fetched && fetched.toolName === 'webfetch' && !fetched.isError && fetched.details.sources[0].url === origin + '/webfetch-page',
        'The fetch: ' + JSON.stringify(fetched && { tool: fetched.toolName, isError: fetched.isError, text: textOf(fetched).slice(0, 200) }));
      const answer = cited.tail.filter(r => r.role === 'assistant').map(textOf).join('\n');
      check(answer.includes('<citation refs="' + fetched.details.sources[0].id + '">'), 'The answer does not cite the source id: ' + answer.slice(0, 200));
      await until('Badge', async () => await app.visible('[data-role="citation-badge"]') === 1, 15_000, 300);
      check((await app.texts('[data-role="citation-badge"]'))[0].trim() === '127.0.0.1', 'Badge text: ' + JSON.stringify(await app.texts('[data-role="citation-badge"]')));
      const shown = await app.page.evaluate('document.querySelector("#app").innerText');
      check(shown.includes('가져온 페이지에 따르면 시험 문장입니다.') && !shown.includes('<citation') && !shown.includes('refs='), 'The tag is on the page: ' + shown.slice(-300));
      check(await app.visible('[data-role="citation-card"]') === 0, 'The card is open before the badge was pressed');
      check(await app.domClick('[data-role="citation-badge"]'), 'No badge to press');
      await until('Card', async () => await app.visible('[data-role="citation-card"]') === 1, 10_000, 200);
      check((await app.texts('[data-role="citation-title"]'))[0] === PAGE_TITLE, 'Card title: ' + JSON.stringify(await app.texts('[data-role="citation-title"]')));
      check((await app.attrs('[data-role="citation-open"]', 'href'))[0] === origin + '/webfetch-page', 'Card address: ' + JSON.stringify(await app.attrs('[data-role="citation-open"]', 'href')));
      check(await app.visible('[data-role="citation-prev"]') === 0 && await app.visible('[data-role="citation-next"]') === 0, 'Arrows for a single source');
      report.checks.citationBadge = true;
      await delay(300);
      await app.shot('r5b-citation');
    });
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    if (focus !== 'conversation-share') report.hostLogTail = hostLog(profile).slice(-15);
  } finally {
    server.close();
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^outputs-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  check(process.platform === 'win32' && typeof WebSocket === 'function', 'Windows and Node.js 22+ required');
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(dir, { recursive: true });
  const focus = process.argv.find(arg => arg.startsWith('--only='))?.slice(7);
  if (focus !== undefined && !['conversation-actions', 'file-open-with', 'file-card-actions', 'artifact-text-panel', 'artifact-pdf-panel', 'document-previews', 'artifact-image-panel', 'turn-artifacts', 'artifact-folder', 'artifact-mkdir', 'artifact-move', 'folder-rename', 'artifact-pages', 'artifact-rename', 'artifact-add', 'artifact-trash', 'trash-purge', 'trash-pages', 'conversation-share', 'conversation-export', 'conversation-search', 'pinned-summary', 'tasks-search', 'image-preview', 'pdf-preview'].includes(focus)) throw new Error('Unknown output scenario');
  const report = await run(project, process.argv.includes('--keep'), focus);
  const file = path.join(dir, 'outputs-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' outputs' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
