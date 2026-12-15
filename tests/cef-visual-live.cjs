'use strict';

// Account-free check, in the real application, of the `visual` block of an answer (docs/CEF_R5B_OUTPUTS.md,
// "visual"). The debug bundle on a throw-away profile; the block is made in the conversation page with the module
// the view uses:
//   1. the block is drawn in a frame, and its inline script ran (the frame reports the height the script set);
//   2. the document in it reaches nothing: a fetch, an image, a form, a link, a window and a navigation of itself
//      all aim at a local server of this test, which must see no request; the conversation page stays where it is;
//   3. "크게 보기" opens the same document in a dialog;
//   4. an answer of the model that carries a block (fixture provider `visual`) is drawn as text, the block and
//      text again, and the script of its document ran; the page raises no error.
// Only DOM reads and commands over CDP; never real input, never a window brought to the front.
// Report: cef-host/r5b-evidence/.
//
//   node tests/cef-visual-live.cjs [--keep]
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r5b-evidence';

const q = selector => JSON.stringify(selector);

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

// The document of the block. Its script sets a height that says "the script ran", then tries every way out it has.
// Each way out would make the box taller or reach the server at `leak`.
function visualHtml(leak) {
  return [
    '<!doctype html><html><head><style>body{margin:0}#box{height:100px;background:var(--naru-panel,#eee)}</style></head><body>',
    '<div id="box">visual</div>',
    // Out of the flow, so the height of the document is the height of the box.
    '<div style="position:absolute;left:-9999px;top:0">',
    '<form id="f" method="get" action="' + leak + '/form"><input name="a" value="1"></form>',
    '<a id="l" href="' + leak + '/link">link</a>',
    '</div>',
    '<script>',
    'var box = document.getElementById("box");',
    'box.style.height = "321px";',
    'var taller = function (px) { return function () { box.style.height = px + "px"; }; };',
    'try { fetch("' + leak + '/fetch").then(taller(1321)).catch(function () {}); } catch (e) {}',
    'try { var x = new XMLHttpRequest(); x.onload = taller(1421); x.open("GET", "' + leak + '/xhr"); x.send(); } catch (e) {}',
    'var img = new Image(); img.onload = taller(1521); img.src = "' + leak + '/img.png";',
    'if (typeof chrome !== "undefined" && chrome.runtime && chrome.runtime.id) taller(1721)();',
    'try { if (parent.parent.document) taller(1921)(); } catch (e) {}',
    'try { if (window.localStorage) taller(2121)(); } catch (e) {}',
    'try { window.open("' + leak + '/open"); } catch (e) {}',
    'try { top.location = "' + leak + '/top"; } catch (e) {}',
    'setTimeout(function () { try { document.getElementById("f").submit(); } catch (e) {} }, 300);',
    'setTimeout(function () { try { document.getElementById("l").click(); } catch (e) {} }, 600);',
    'setTimeout(function () { try { location.href = "' + leak + '/self"; } catch (e) {} }, 900);',
    '</script></body></html>',
  ].join('\n');
}

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'visual-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-visual-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  // The server nothing may reach.
  const hits = [];
  const server = http.createServer((request, response) => { hits.push(request.url); response.writeHead(200, { 'content-type': 'text/plain', 'access-control-allow-origin': '*' }); response.end('leaked'); });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const leak = 'http://127.0.0.1:' + server.address().port;

  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'visual';
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(exe), stdio: 'ignore', env });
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
    const collect = 'if (!window.__errors) { window.__errors = []; window.addEventListener("error", e => window.__errors.push(String(e.message))); '
      + 'window.addEventListener("unhandledrejection", e => window.__errors.push("rejection: " + String(e.reason && e.reason.message || e.reason))); }';
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: collect });
    await page.evaluate(collect + ' null');
    // What the browser says about the page and its frames (a refused frame, a policy that was violated).
    const logs = [];
    report.logs = logs;
    page.listeners.push(message => {
      if (message.method === 'Log.entryAdded') logs.push(String(message.params.entry.level) + ': ' + String(message.params.entry.text).slice(0, 300));
    });
    await page.send('Log.enable');
    const ai = async () => (await A.stateOf(page)).ai;
    const session = async () => (await ai()).session || null;
    const command = message => A.commandOf(page, message);
    const visible = selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).length');
    const frameHeight = () => page.evaluate('(() => { const f = document.querySelector(\'[data-role="md-visual-frame"]\'); return f ? Math.round(f.getBoundingClientRect().height) : null; })()');

    const state = await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model ? s : null; }, 30_000, 300);
    const fresh = await command({ type: 'ai_new_conversation', project_id: null });
    check(fresh.ok, 'New conversation: ' + JSON.stringify(fresh));
    const startUrl = await page.evaluate('location.href');

    // ---- 1. the block is drawn and its script ran ----
    stage = 'draw';
    // The document that tries every way out is not one a fixture answers with, so this block is made in the
    // conversation page with the module the view uses. The way from an answer to a block is step 4.
    const made = await page.evaluate('(() => { if (!window.NaruVisual) return "no module"; const el = NaruVisual.create(document, { html: ' + JSON.stringify(visualHtml(leak))
      + ', complete: true, win: window, theme: () => ({ scheme: "light", panel: "#eeeeee" }) }); el.style.cssText = "position:fixed;left:440px;top:120px;width:640px;z-index:5"; document.body.appendChild(el); window.__manualVisual = el; return "ok"; })()');
    check(made === 'ok', 'Visual block: ' + made);
    await until('Visual frame', async () => await visible('[data-role="md-visual-frame"]') >= 1, 15_000, 200);
    const attrs = await page.evaluate('(() => { const f = document.querySelector(\'[data-role="md-visual-frame"]\'); return [f.getAttribute("sandbox"), f.getAttribute("src"), f.hasAttribute("srcdoc")]; })()');
    check(attrs[0] === 'allow-scripts allow-forms' && attrs[1] === 'visual-frame.html' && attrs[2] === false, 'Frame attributes: ' + JSON.stringify(attrs));
    try {
      await until('Script of the visual ran', async () => await frameHeight() === 321, 15_000, 200);
    } catch (error) {
      report.heightSeen = await frameHeight();
      throw error;
    }
    report.checks.drawn = true;
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'visual-block.png'), png));

    // ---- 2. nothing gets out ----
    stage = 'isolation';
    await new Promise(resolve => setTimeout(resolve, 4_000));
    report.hits = hits.slice();
    check(hits.length === 0, 'The visual reached the network: ' + JSON.stringify(hits));
    const height = await frameHeight();
    report.heightAfter = height;
    check(height === 321, 'A way out worked (height ' + height + ')');
    check(await page.evaluate('location.href') === startUrl, 'The conversation page was navigated');
    const targets = await fetch('http://127.0.0.1:' + port + '/json/list').then(r => r.json());
    check(!targets.some(t => String(t.url).startsWith(leak)), 'A tab or window was opened by the visual: ' + JSON.stringify(targets.map(t => t.url)));
    report.checks.isolated = true;

    // ---- 3. the larger view ----
    stage = 'expand';
    const opened = await page.evaluate('(() => { const b = document.querySelector(\'[data-role="md-visual-expand"]\'); if (!b) return false; b.click(); return true; })()');
    check(opened, 'No "크게 보기" button');
    await until('Dialog', async () => await page.evaluate('(() => { const d = document.querySelector(\'[data-role="md-visual-dialog"]\'); return !!(d && d.open && d.querySelector(\'[data-role="md-visual-frame"]\')); })()'), 10_000, 200);
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'visual-dialog.png'), png));
    await page.evaluate('document.querySelector(\'[data-role="md-visual-close"]\').click()');
    await until('Dialog closed', async () => await page.evaluate('!document.querySelector(\'[data-role="md-visual-dialog"]\')'), 10_000, 200);
    check(hits.length === 0, 'The larger view reached the network: ' + JSON.stringify(hits));
    report.checks.expanded = true;

    // ---- 4. an answer that carries a block ----
    stage = 'answer';
    await page.evaluate('window.__manualVisual.remove(); null');
    check(await visible('[data-role="md-visual-frame"]') === 0, 'The block of step 1 is still there');
    const sent = await command({ type: 'ai_send', provider: state.provider, model: state.model, prompt: '상자를 그려 줘' });
    check(sent.ok, 'Send: ' + JSON.stringify(sent).slice(0, 300));
    await until('Answered', async () => { const s = await session(); return s && s.status === 'idle'; }, 40_000, 300);
    await until('Frame of the answer', async () => await visible('[data-role="md-visual-frame"]') === 1, 15_000, 200);
    try {
      await until('Script of the answer ran', async () => await frameHeight() === 240, 15_000, 200);
    } catch (error) {
      report.answerHeightSeen = await frameHeight();
      throw error;
    }
    // The sentences around the block are text of the answer, and the source of the block is not shown as code.
    const shown = await page.evaluate('document.body.innerText');
    check(shown.includes('The box below is sized by its script.') && shown.includes('The box is 240 pixels tall.'), 'The text around the block is missing');
    check(!shown.includes('<!doctype html>') && !shown.includes('getElementById("box")'), 'The source of the block is shown as text');
    const inAnswer = await page.evaluate('(() => { const f = document.querySelector(\'[data-role="md-visual-frame"]\'); return [f.getAttribute("sandbox"), f.getAttribute("src")]; })()');
    check(inAnswer[0] === 'allow-scripts allow-forms' && inAnswer[1] === 'visual-frame.html', 'Frame of the answer: ' + JSON.stringify(inAnswer));
    check(hits.length === 0, 'The answer reached the network: ' + JSON.stringify(hits));
    await H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, 'visual-answer.png'), png));
    report.checks.answer = true;

    const errors = await page.evaluate('window.__errors.slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    report.hits = hits.slice();
    try { if (page) fs.writeFileSync(path.join(evidence, 'visual-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
    server.close();
    if (report.status === 'passed' && record.exitCode !== 0) {
      report.status = 'failed';
      report.failure = { stage: 'exit', message: 'The app did not exit normally' };
    }
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^visual-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'visual-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' visual'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
