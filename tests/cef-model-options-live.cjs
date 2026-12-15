'use strict';

// Account-free check of the reasoning effort and fast mode in the model menu of the real application
// (docs/CEF_R9_SESSIONS.md 4, R9-4b). One run of the debug bundle on a throw-away profile, fixture model:
//   1. a new conversation: the model menu lists "자동/낮음/보통/높음", no fast switch (the fixture model does not
//      support it); "높음" sets the session and the account default (the next new conversation starts from it) and
//      shows on the button; another new conversation starts with "높음"; "자동" puts both back;
//   2. during a run the menu is reachable and "낮음" is taken; after the stop "높음" and "자동" again.
// The page must raise no error. Only DOM reads, clicks and events sent to the page target over CDP; never real
// input, never a window brought to the front. Report: cef-host/r9-evidence/.
//
//   node tests/cef-model-options-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until, delay } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const STATE_MS = 400;
const EVIDENCE = 'r9-evidence';
const WAITING = ['첫째 대기 메시지', '둘째 대기 메시지', '셋째 대기 메시지'];

const q = selector => JSON.stringify(selector);

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

const textOf = row => (row.content || []).filter(p => p.type === 'text').map(p => p.text).join('\n');

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'modopt-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-model-options-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const port = await A.reservePort();
  const app = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp, NARU_TEST_RT_FIXTURE: 'slow', NARU_TEST_CHAT_FIXTURE: 'echo' };
  for (const name of ENV_NAMES) if (!['NARU_TEST_RT_FIXTURE', 'NARU_TEST_CHAT_FIXTURE'].includes(name)) delete env[name];
  const child = H.spawnApp(app, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(app), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
  let stage = 'start';
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
    // Page errors are collected in every document of this tab (the page may still be loading now).
    const collect = 'if (!window.__errors) { window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); }';
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: collect });
    await page.evaluate(collect + ' null');
    const ai = async () => (await A.stateOf(page)).ai;
    const session = async () => (await ai()).session || null;
    const command = message => A.commandOf(page, message);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const texts = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText)');
    const press = selector => page.evaluate('(() => { const e = [...document.querySelectorAll(' + q(selector) + ')].find(e => e.getClientRects().length > 0 && !e.disabled); if (!e) return false; e.click(); return true; })()');
    const errors = () => page.evaluate('window.__errors.slice()');
    const shot = name => H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, name + '.png'), png));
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
    const type = async prompt => {
      await until('Composer ready', async () => await visible('[data-role="prompt"]:not([disabled])') === 1, 15_000, 200);
      await page.typeInto('[data-role="prompt"]', prompt);
      await until('Send button', async () => await visible('[data-role="send"]:not([disabled])') === 1, 5_000, 200);
    };
    const say = async prompt => { await type(prompt); await page.click('[data-role="send"]'); };
    const running = () => until('Run going on', async () => { const s = await session(); return s && s.status === 'running' ? s : null; }, 30_000, STATE_MS);
    const stop = async () => {
      const reply = await command({ type: 'ai_cancel' });
      check(reply.ok, 'Cancel: ' + JSON.stringify(reply));
      return until('Interrupted', async () => { const s = await session(); return s && s.status === 'interrupted' ? s : null; }, 20_000, 100);
    };

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, STATE_MS);
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));

    // ---- 1. a draft ----
    stage = 'draft';
    const original = state.agent_settings.default_thinking_level === undefined ? null : state.agent_settings.default_thinking_level;
    await until('Model button', async () => await visible('[data-role="model-button"]') === 1, 15_000, 200);
    const effortList = async () => page.evaluate(`[...document.querySelectorAll('[data-role="effort-option"]')].map(e => [e.getAttribute("data-level"), e.querySelector(".ui-menu-label").textContent, e.getAttribute("aria-checked")])`);
    const label = () => page.evaluate(`document.querySelector('[data-role="model-button"] .ui-tool-label').textContent`);
    const openMenu = async () => {
      await page.click('[data-role="model-button"]');
      await until('Model menu open', async () => await visible('[data-role="effort-option"]') > 0, 5_000, 100);
    };
    // A menu whose entries change is built again and closes: wait for the session of the new conversation first.
    await until('Session of the new conversation', async () => !!(await session()), 15_000, 200);
    // Opens the menu when it is not open and presses the item; a menu that was rebuilt meanwhile is opened again.
    const choose = level => until('Effort item ' + level, async () => {
      const selector = '[data-role="effort-option"][data-level="' + level + '"]';
      if (await visible(selector) === 0) { await page.click('[data-role="model-button"]').catch(() => {}); return false; }
      return press(selector);
    }, 10_000, 300);
    await openMenu();
    const items = await effortList();
    report.draftItems = items;
    check(JSON.stringify(items.map(i => i[1])) === JSON.stringify(['자동', '낮음', '보통', '높음']), 'Effort items of the fixture model: ' + JSON.stringify(items));
    check(await visible('[data-role="fast-mode"]') === 0, 'A fast switch is shown for a model that does not support it');
    { const n = await visible('[data-role="model-settings"]'); check(n >= 1, 'The settings item is gone: ' + n); }
    await shot('model-options-menu');
    await choose('high');
    // A new conversation has its session at once: the choice is that session's, and the account default's.
    await until('Session effort set', async () => { const s = await session(); return s && s.thinking_level === 'high'; }, 10_000, 200);
    await until('Default effort set', async () => (await ai()).agent_settings.default_thinking_level === 'high', 10_000, 200);
    check((await label()).endsWith(' · 높음'), 'Button label after "높음": ' + await label());
    report.checks.newConversation = true;
    // The next new conversation starts from the choice.
    const first = (await session()).id;
    const next = await command({ type: 'ai_new_conversation', project_id: null });
    check(next.ok, 'Second conversation: ' + JSON.stringify(next));
    const started = await until('Second conversation', async () => { const s = await session(); return s && s.id !== first ? s : null; }, 10_000, 200);
    check(started.thinking_level === 'high', 'The next new conversation did not start from the choice: ' + JSON.stringify(started.thinking_level));
    check((await label()).endsWith(' · 높음'), 'Button label of the second conversation: ' + await label());
    report.checks.nextStartsFromChoice = true;
    await openMenu();
    check(JSON.stringify((await effortList()).filter(i => i[2] === 'true').map(i => i[0])) === '["high"]', 'Checked item: ' + JSON.stringify(await effortList()));
    await choose('auto');
    await until('Session effort back', async () => { const s = await session(); return s && s.thinking_level === null; }, 10_000, 200);
    await until('Default effort back', async () => (await ai()).agent_settings.default_thinking_level === null, 10_000, 200);
    check(!(await label()).includes('·'), 'Button label after "자동": ' + await label());

    // ---- 2. an open session ----
    stage = 'session';
    await say('천천히 길게 답해 주세요');
    await running();
    const id = (await session()).id;
    // During the run the menu is reachable and a choice of effort is taken (it applies from the next model call).
    check(await visible('[data-role="model-button"]:not([disabled])') === 1, 'The model button rests during a run');
    await choose('low');
    const during = await until('Effort set during the run', async () => { const s = await session(); return s && s.thinking_level === 'low' ? s : null; }, 10_000, 200);
    check(during.id === id, 'Another session was changed during the run');
    report.checks.duringRun = during.status;
    await stop();
    await until('Model button ready', async () => await visible('[data-role="model-button"]:not([disabled])') === 1, 15_000, 200);
    await openMenu();
    await choose('high');
    const set = await until('Session effort set', async () => { const s = await session(); return s && s.thinking_level === 'high' ? s : null; }, 10_000, 200);
    check(set.id === id, 'Another session was changed');
    // The button follows the state a moment later: the label is waited for, not read once.
    await until('Button label of the session', async () => (await label()).endsWith(' · 높음'), 5_000, 100);
    await until('Default follows the session', async () => (await ai()).agent_settings.default_thinking_level === 'high', 10_000, 200);
    report.checks.sessionLevel = true;
    await openMenu();
    check(JSON.stringify((await effortList()).filter(i => i[2] === 'true').map(i => i[0])) === '["high"]', 'Checked item of the session: ' + JSON.stringify(await effortList()));
    await choose('auto');
    await until('Session effort null', async () => { const s = await session(); return s && s.thinking_level === null ? s : null; }, 10_000, 200);
    await until('Default null again', async () => (await ai()).agent_settings.default_thinking_level === null, 10_000, 200);
    report.checks.sessionAuto = true;
    await shot('model-options-session');
    // the default goes back to what it was
    const back = await command({ type: 'ai_permission_settings_set', default_thinking_level: original });
    check(back.ok, 'Default back: ' + JSON.stringify(back));
    check((await errors()).length === 0, 'The page raised errors: ' + JSON.stringify(await errors()));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    try { if (page) fs.writeFileSync(path.join(evidence, 'model-options-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^modopt-live-[A-Za-z0-9]+$/);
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
  const report = await run(project, process.argv.includes('--keep'));
  const file = path.join(dir, 'modopt-live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' model-options' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error instanceof CheckFailure ? error.message : error); process.exitCode = 1; });
