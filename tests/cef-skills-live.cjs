'use strict';
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free checks of skills (C12, docs/CEF_C12_SKILLS.md "시험"). The echo
// chat fixture shows the instructions it received in an [instructions] block.
//
//   node tests/cef-skills-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;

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

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  const profile = fs.mkdtempSync(path.join(root, 'c12-skills-'));
  report.profile = profile;
  let record, page, stage = 'startup';
  try {
    const port = await A.reservePort();
    record = startApp(project, profile, port);
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    const ai = async () => (await A.stateOf(page)).ai;
    await until('Echo provider and skills', async () => { const s = await ai(); return s.provider && s.model && Array.isArray(s.skills?.items); }, 30_000);
    const send = async prompt => {
      const s = await ai();
      const before = s.messages.filter(m => m.role === 'assistant').length;
      const reply = await A.commandOf(page, { type: 'ai_send', provider: s.provider, model: s.model, prompt });
      if (!reply.ok) return { reply };
      const answer = await until('Echo answer', async () => {
        const answers = (await ai()).messages.filter(m => m.role === 'assistant');
        return answers.length > before && answers.at(-1).status === 'complete' && answers.at(-1).text;
      }, 30_000);
      return { reply, answer, user: (await ai()).messages.filter(m => m.role === 'user').at(-1) };
    };

    stage = 'built-in skills';
    const names = (await ai()).skills.items.filter(s => s.origin === 'builtin').map(s => s.name);
    for (const name of ['요약', '번역', '설명', '메일', '검토']) check(names.includes(name), 'Missing built-in skill ' + name + ': ' + names);
    let result = await send('/번역 영어 안녕하세요');
    check(result.reply.ok, 'Built-in skill send: ' + JSON.stringify(result.reply));
    const block = result.answer.slice(0, result.answer.indexOf('[/instructions]'));
    check(result.answer.startsWith('[instructions]') && /스킬 「[^」]+」/.test(block), 'No skill instructions: ' + result.answer.slice(0, 300));
    check(result.answer.slice(result.answer.indexOf('[/instructions]')).includes('영어 안녕하세요'), 'Arguments not sent as the message');
    check(result.user.text === '/번역 영어 안녕하세요' && result.user.skill?.name === '번역', 'User message: ' + JSON.stringify(result.user));
    report.checks.builtin = true;

    stage = 'personal skill';
    let reply = await A.commandOf(page, { type: 'ai_skill_create', name: '회의록', title: '회의록 정리', description: '회의 내용을 정리', instructions: 'MEETING-SKILL 회의록 형식으로 정리하세요.', argument_hint: '[회의 내용]' });
    check(reply.ok, 'Create: ' + JSON.stringify(reply));
    result = await send('/회의록 오늘 회의는 짧았다');
    check(result.reply.ok && result.answer.includes('MEETING-SKILL'), 'Personal skill: ' + (result.answer || JSON.stringify(result.reply)).slice(0, 200));
    report.checks.personal = true;

    stage = 'refusals and escape';
    result = await send('/없는스킬 안녕');
    check(!result.reply.ok && /스킬이 없습니다/.test(result.reply.error || ''), 'Unknown skill: ' + JSON.stringify(result.reply));
    reply = await A.commandOf(page, { type: 'ai_skill_create', name: '비밀', title: '비밀', description: '', instructions: '내 api_key=sk-proj-abcdefghijklmnopqrstuvwxyz0123456789', argument_hint: '' });
    check(!reply.ok, 'A secret skill was accepted');
    result = await send('//절대 경로 이야기');
    check(result.reply.ok && result.user.skill === undefined && result.answer.includes('/절대 경로 이야기'), 'Escape: ' + JSON.stringify(result.user));
    report.checks.refusalsAndEscape = true;

    stage = 'import';
    reply = await A.commandOf(page, { type: 'ai_skill_import', json: JSON.stringify([{ name: '가져온', title: '가져온 스킬', description: '', instructions: 'IMPORTED-SKILL', argument_hint: '' }]) });
    check(reply.ok, 'Import: ' + JSON.stringify(reply));
    const imported = (await ai()).skills.items.find(s => s.name === '가져온');
    check(imported && imported.origin === 'import' && imported.enabled === false, 'Imported skill: ' + JSON.stringify(imported));
    result = await send('/가져온 테스트');
    check(!result.reply.ok, 'A disabled imported skill ran');
    report.checks.importDisabled = true;

    stage = 'slash menu';
    await page.evaluate('(()=>{const t=document.querySelector(' + JSON.stringify(A.SELECT.prompt) + ');t.value="";t.focus();})()');
    await page.send('Input.insertText', { text: '/번' });
    await until('Slash menu lists 번역', () => page.evaluate('[...document.querySelectorAll("[role=listbox],[data-role*=skill]")].some(e=>!e.hidden&&e.offsetParent!==null&&e.innerText.includes("번역"))'), 5_000);
    report.checks.slashMenu = true;
    await until('Skill mark on the message', () => page.evaluate('document.body.innerText.includes("스킬:")'), 5_000);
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
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^c12-skills-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'c12-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' skills' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
