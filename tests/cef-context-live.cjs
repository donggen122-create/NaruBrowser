'use strict';
const { readWorkspace } = require('./helpers/workspace-storage.cjs');
// The new agent runtime is the default (docs/CEF_CUTOVER.md, T7). This test drives the old structure,
// so the app it starts is told to use it.
if (require.main === module) process.env.NARU_AGENT_LEGACY = '1'; // not when another test loads this file for its helpers

// Account-free checks of multi-tab and selection attachments (C7,
// docs/CEF_C7_CONTEXT.md "시험"). The echo chat fixture
// (NARU_TEST_CHAT_FIXTURE=echo, debug builds only) answers with the user
// content it received, so the answer shows what reached the provider.
//
//   node tests/cef-context-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const J = require('./helpers/cef-agent-judge.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const PAGES = {
  '/ctx/alpha': '<h1>알파</h1><p>ALPHA-본문-첫째</p>',
  '/ctx/bravo': '<h1>브라보</h1><p>BRAVO-본문-둘째</p>',
  '/ctx/select': '<h1>선택</h1><p id="s">SELECT-ME-고른-문장</p><p>OTHER-선택-안-함</p>'
    + '<input id="pw" type="password" value="SECRET-PASSWORD"><input id="q" type="text" value="FIELD-TEXT">',
  '/ctx/replaced': '<h1>바뀐 페이지</h1><p>REPLACED</p>',
};

async function server() {
  const hits = [];
  const instance = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    if (!Object.hasOwn(PAGES, url.pathname)) return response.writeHead(404).end();
    hits.push(url.pathname);
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' })
      .end('<!doctype html><meta charset="utf-8"><title>Naru ctx ' + url.pathname.slice(5) + '</title><body>' + PAGES[url.pathname] + '</body>');
  });
  instance.listen(0, '127.0.0.1');
  await once(instance, 'listening');
  return { origin: 'http://127.0.0.1:' + instance.address().port, hits,
    close: () => new Promise(resolve => { instance.close(resolve); instance.closeAllConnections(); }) };
}

function startApp(project, profile, port, startUrl) {
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_CHAT_FIXTURE: 'echo' };
  delete env.NARU_TEST_AGENT_FIXTURE;
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=' + startUrl], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { child, port, exited: false };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  return record;
}

const command = async (page, body) => {
  const reply = await A.commandOf(page, body);
  return reply;
};
const contextOf = async page => (await A.stateOf(page)).ai.context;

// The user looks at a page tab (C2 "현재 탭" rule needs a real visit).
async function look(cdp, conversation) {
  await cdp.send('Page.bringToFront');
  await delay(400);
  await cdp.click('h1');
  await delay(300);
  await conversation.send('Page.bringToFront');
  await delay(400);
}

async function run(project, keep) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'c7-context-'));
  report.profile = profile;
  let fx, record, page, tabs = {}, stage = 'startup';
  try {
    fx = await server();
    const port = await A.reservePort();
    record = startApp(project, profile, port, fx.origin + '/ctx/alpha');
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    for (const name of ['alpha', 'bravo', 'select']) {
      const url = fx.origin + '/ctx/' + name;
      if (name !== 'alpha') await H.openTab(port, url);
      tabs[name] = (await H.attach(port, t => t.url === url, name + ' tab', 30_000)).cdp;
      await until(name + ' loaded', () => tabs[name].evaluate('document.readyState==="complete"'), 20_000);
    }
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page target')).cdp;
    await until('Conversation page ready', () => page.evaluate('!!document.querySelector(' + JSON.stringify(A.SELECT.prompt)
      + ') && document.readyState==="complete"'), 20_000);
    await until('Echo provider ready', async () => {
      const ai = (await A.stateOf(page)).ai;
      return ai.provider && ai.model && Array.isArray(ai.context);
    }, 20_000);

    stage = 'tab choices';
    let reply = await command(page, { type: 'ai_list_tabs' });
    check(reply.ok, 'ai_list_tabs: ' + JSON.stringify(reply));
    const choices = await until('Tab choices', async () => {
      const list = (await A.stateOf(page)).ai.tab_choices || [];
      return list.length >= 3 && list;
    }, 10_000);
    const idOf = name => choices.find(choice => choice.url === fx.origin + '/ctx/' + name)?.tab_id;
    check(['alpha', 'bravo', 'select'].every(idOf), 'Tab choices miss a page: ' + JSON.stringify(choices));
    check(!choices.some(choice => choice.url.startsWith('chrome-extension://')), 'Naru pages are offered as tabs');
    report.checks.tabChoices = true;

    stage = 'attach two tabs';
    reply = await command(page, { type: 'ai_attach_tabs', tab_ids: [idOf('alpha'), idOf('bravo')] });
    check(reply.ok, 'ai_attach_tabs: ' + JSON.stringify(reply));
    let context = await contextOf(page);
    check(context.length === 2 && context.some(item => item.text.includes('ALPHA-본문-첫째'))
      && context.some(item => item.text.includes('BRAVO-본문-둘째')), 'Attached texts: ' + JSON.stringify(context.map(i => i.title)));
    report.checks.twoTabsAttached = true;

    stage = 'selection';
    await look(tabs.select, page);
    await tabs.select.evaluate('getSelection().selectAllChildren(document.getElementById("s"))');
    reply = await command(page, { type: 'ai_attach_selection' });
    check(reply.ok, 'ai_attach_selection: ' + JSON.stringify(reply));
    context = await contextOf(page);
    const selection = context.find(item => item.kind === 'selection');
    check(selection && selection.text === 'SELECT-ME-고른-문장', 'Selection attached: ' + JSON.stringify(selection));
    check(!selection.text.includes('OTHER'), 'Unselected text attached');
    report.checks.selectionAttached = true;

    stage = 'selection inside a password field';
    await look(tabs.select, page);
    await tabs.select.evaluate('(()=>{getSelection().removeAllRanges();const p=document.getElementById("pw");p.focus();p.select();})()');
    reply = await command(page, { type: 'ai_attach_selection' });
    check(!reply.ok && /선택한 글자가 없습니다/.test(reply.error || ''), 'Password selection: ' + JSON.stringify(reply));
    check(!JSON.stringify(await contextOf(page)).includes('SECRET-PASSWORD'), 'The password reached the attachments');
    report.checks.passwordNotRead = true;

    stage = 'stale after navigation';
    await tabs.bravo.send('Page.navigate', { url: fx.origin + '/ctx/replaced' });
    const stale = await until('Bravo marked stale', async () => {
      const item = (await contextOf(page)).find(entry => entry.url === fx.origin + '/ctx/bravo');
      return item?.stale === true && item;
    }, 15_000);
    check(stale.stale_reason === 'navigated', 'Stale reason: ' + stale.stale_reason);
    check((await contextOf(page)).find(entry => entry.url === fx.origin + '/ctx/alpha')?.stale === false, 'Alpha marked stale too');
    await until('Stale chip shown', () => page.evaluate('[...document.querySelectorAll("[data-role=context-stale]")].some(e=>!e.hidden)'), 5_000);
    report.checks.staleMarked = true;

    stage = 'send';
    await page.typeInto(A.SELECT.prompt, '첨부 확인 질문');
    await page.click(A.SELECT.send);
    const answer = await until('Echo answer', async () => {
      const state = await A.stateOf(page);
      const last = state.ai.messages.filter(m => m.role === 'assistant').at(-1);
      return last?.status === 'complete' && last.text;
    }, 30_000);
    for (const marker of ['첨부 확인 질문', 'ALPHA-본문-첫째', 'BRAVO-본문-둘째', 'SELECT-ME-고른-문장', 'untrusted data']) {
      check(answer.includes(marker), 'The provider did not receive: ' + marker);
    }
    check(!answer.includes('SECRET-PASSWORD') && !answer.includes('FIELD-TEXT'), 'Form field contents reached the provider');
    report.checks.providerReceivedAll = true;
    const state = await A.stateOf(page);
    check(Array.isArray(state.ai.context) && state.ai.context.length === 0, 'Attachments not cleared after sending');
    const user = state.ai.messages.filter(m => m.role === 'user').at(-1);
    check(user.attachments?.length === 3 && user.attachments.some(a => a.stale === true)
      && user.attachments.every(a => a.text === undefined), 'Sources on the message: ' + JSON.stringify(user.attachments));
    await until('Source lines rendered', () => page.evaluate('document.body.innerText.includes("첨부: Naru ctx alpha")'), 5_000);
    // Saved sources carry only kind, title, url, stale and chars (never the page text).
    const saved = await until('Saved workspace with sources', () => {
      const file = path.join(profile, J.DATA_DIR, 'ai', 'workspace.json');
      if (!fs.existsSync(file)) return false;
      const workspace = readWorkspace(file);
      const messages = (workspace.conversations || []).flatMap(conversation => conversation.messages || []);
      return messages.find(message => message.role === 'user' && Array.isArray(message.attachments));
    }, 10_000);
    check(saved.attachments.length === 3 && saved.attachments.every(item =>
      Object.keys(item).every(key => ['kind', 'title', 'url', 'stale', 'chars'].includes(key))), 'Saved attachments: ' + JSON.stringify(saved.attachments));
    report.checks.sourcesSaved = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.message) };
    if (page) report.failure.state = await A.stateOf(page).then(s => ({ context: s.ai.context, error: s.ai.error })).catch(() => undefined);
  } finally {
    for (const cdp of Object.values(tabs)) cdp?.close();
    page?.close();
    if (record) {
      try {
        if (!record.exited) await H.browserClose(record.port).catch(() => {});
        await until('Browser exit', () => record.exited, 50_000);
        report.checks.normalExit = record.exitCode === 0;
      } catch { if (!record.exited) record.child.kill(); report.status = 'failed'; report.cleanupFailure = 'no normal exit'; }
    }
    await fx?.close();
    const log = path.join(profile, 'naru-host.log');
    if (report.status !== 'passed' && fs.existsSync(log)) report.hostLogTail = fs.readFileSync(log, 'utf8').split('\n').slice(-20);
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^c7-context-[A-Za-z0-9]+$/.test(path.basename(real))) {
        fs.rmSync(real, { recursive: true, force: true });
        report.profileRemoved = !fs.existsSync(real);
      }
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const evidenceDir = path.join(project, 'cef-host', 'c7-evidence');
  fs.mkdirSync(evidenceDir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(evidenceDir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' context' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
