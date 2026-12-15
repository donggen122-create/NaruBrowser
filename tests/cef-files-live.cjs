'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free checks of file and image attachments (C11, docs/CEF_C11_FILES.md
// "시험"). Uploads go through the extension's own helper (naruApi.upload) from
// the conversation page; the echo chat fixture answers with what it received,
// including one "[image …]" line per image.
//
//   node tests/cef-files-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
// 1x1 transparent PNG.
const PNG_1X1 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==';

function startApp(project, profile, port) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo' };
  delete env.NARU_TEST_AGENT_FIXTURE;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

// Runs naruApi.upload in the page with a File built there.
const upload = (page, js) => page.evaluate('(async()=>{' + js + ';return await naruApi.upload(file)})()');

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  const profile = fs.mkdtempSync(path.join(root, 'c11-files-'));
  report.profile = profile;
  let record, page, stage = 'startup';
  try {
    const port = await A.reservePort();
    record = startApp(project, profile, port);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await until('Echo provider ready', async () => { const ai = (await A.stateOf(page)).ai; return ai.provider && ai.model && Array.isArray(ai.context); }, 30_000);
    const ai = async () => (await A.stateOf(page)).ai;

    stage = 'text file';
    let reply = await upload(page, 'const file=new File(["FILE-TEXT-알파\\n둘째 줄"],"notes.md",{type:"text/markdown"})');
    check(reply.ok, 'Text upload: ' + JSON.stringify(reply));
    let context = (await ai()).context;
    const file = context.find(item => item.kind === 'file');
    check(file && file.title === 'notes.md' && file.text.includes('FILE-TEXT-알파') && file.url === null, 'File item: ' + JSON.stringify(file));
    report.checks.textFile = true;

    stage = 'image';
    reply = await upload(page, 'const bytes=Uint8Array.from(atob(' + JSON.stringify(PNG_1X1) + '),c=>c.charCodeAt(0));const file=new File([bytes],"pic.png",{type:"image/png"})');
    check(reply.ok, 'PNG upload: ' + JSON.stringify(reply));
    context = (await ai()).context;
    const image = context.find(item => item.kind === 'image');
    check(image && image.width === 1 && image.height === 1 && image.mime === 'image/png' && image.text === '', 'Image item: ' + JSON.stringify(image));
    report.checks.image = true;

    stage = 'refusals';
    reply = await upload(page, 'const file=new File(["not really a png"],"fake.png",{type:"image/png"})');
    check(!reply.ok, 'A fake PNG was accepted');
    reply = await upload(page, 'const file=new File([new Uint8Array(9*1024*1024)],"big.txt",{type:"text/plain"})');
    check(!reply.ok, 'A 9MB upload was accepted');
    reply = await upload(page, 'const file=new File([new Uint8Array([0,1,2,3])],"tool.exe",{type:"application/octet-stream"})');
    check(!reply.ok, 'An executable was accepted');
    check((await ai()).context.length === 2, 'A refused file reached the list');
    report.checks.refused = true;

    stage = 'chips';
    await until('File and image chips', () => page.evaluate('document.body.innerText.includes("notes.md") && document.body.innerText.includes("pic.png")'), 5_000);

    stage = 'send';
    const before = (await ai()).messages.filter(m => m.role === 'assistant').length;
    const state = await ai();
    reply = await A.commandOf(page, { type: 'ai_send', provider: state.provider, model: state.model, prompt: '첨부 파일 확인' });
    check(reply.ok, 'Send: ' + JSON.stringify(reply));
    const answer = await until('Echo answer', async () => {
      const answers = (await ai()).messages.filter(m => m.role === 'assistant');
      return answers.length > before && answers.at(-1).status === 'complete' && answers.at(-1).text;
    }, 30_000);
    check(answer.includes('FILE-TEXT-알파') && /\[image pic\.png 1x1 \d+\]/.test(answer), 'Echo answer: ' + answer.slice(0, 400));
    const after = await ai();
    check(after.context.length === 0, 'Attachments not cleared after sending');
    const user = after.messages.filter(m => m.role === 'user').at(-1);
    check(user.attachments?.length === 2 && user.attachments.every(a => a.text === undefined), 'Message attachments: ' + JSON.stringify(user.attachments));
    const workspace = JSON.stringify(readWorkspace(path.join(profile, 'naru', 'ai', 'workspace.json')));
    check(!workspace.includes(PNG_1X1.slice(0, 40)), 'Image bytes were saved in the workspace');
    report.checks.sentAndCleared = true;

    stage = 'claude refuses images';
    reply = await A.commandOf(page, { type: 'ai_select', provider: 'claude-code', model: '' });
    check(reply.ok, 'Select Claude: ' + JSON.stringify(reply));
    await until('Claude selected', async () => (await ai()).provider === 'claude-code', 10_000);
    reply = await upload(page, 'const bytes=Uint8Array.from(atob(' + JSON.stringify(PNG_1X1) + '),c=>c.charCodeAt(0));const file=new File([bytes],"pic.png",{type:"image/png"})');
    check(!reply.ok && /이미지를 받을 수 없습니다/.test(reply.error || ''), 'Claude image: ' + JSON.stringify(reply));
    reply = await upload(page, 'const file=new File(["CLAUDE-TEXT"],"a.txt",{type:"text/plain"})');
    check(reply.ok, 'Claude text file: ' + JSON.stringify(reply));
    report.checks.claudeImagesRefused = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
  } finally {
    page?.close();
    if (record) {
      try {
        if (!record.exited) await H.browserClose(record.port).catch(() => {});
        await until('Browser exit', () => record.exited, 50_000);
        report.checks.normalExit = record.exitCode === 0;
      } catch { if (!record.exited) record.child.kill(); report.status = 'failed'; }
    }
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^c11-files-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'c11-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' files' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
