'use strict';

// Account-free checks of the `repl` browser tool of the agent runtime
// (docs/CEF_R3_REPL.md "시험", 실제 흐름), with the debug-only fixture provider
// (NARU_TEST_RT_FIXTURE) and test pages on 127.0.0.1:
//   browse          the model opens a tab, reads a snapshot, fills the form by the ref it saw,
//                   clicks the button by its name, reads the diff, takes a screenshot and shows
//                   it. Checked: the tab opened in the background (the tab the user was on is
//                   still the active one), the form was really submitted with trusted input,
//                   the result rows, the files of the session, the tab table in session.json,
//                   the tab group of the agent, the hidden context being no tab
//   browse-timeout  code that never ends is stopped at the limit (NARU_TEST_REPL_TIMEOUT_MS)
//   browse-blocked  addresses the agent may not go to are refused
//   isolation       only with --isolation-only: CEF rejects each network preference during
//                   request-context initialization and again during browser creation
//   browse-events   a confirm dialog is accepted and reported, the tabs of the browser are
//                   listed, a tab of the user is attached and let go again (not closed),
//                   buttons inside a same-site and a cross-site iframe are clicked by their
//                   snapshot refs; deleting the conversation closes the tab the agent opened.
//   browse-popup    only with --popup: a link of the agent's tab asks for a new tab. Checked: the
//                   new tab ends next to its opener in the same window and in the agent tab group,
//                   it joins the session as an owned popup, `page` stays, and the tab the user
//                   had in front is still in front. CEF opens the new tab as a window of its own
//                   for a moment before the extension moves it, so this stage is not part of the
//                   default run on a PC somebody is working at.
// After every run of the app naru-host.log has to end with "clean shutdown".
// Screenshots (CDP capture, no focus needed) go to cef-host/r3-evidence/.
//
//   node tests/cef-repl-live.cjs [--keep] [--popup] [--isolation-only]
//   NARU_TEST_CEF_EXE can point to a debug bundle copy for this runner.
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { once } = require('node:events');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const TYPED = 'Naru REPL 시험';
const GROUP_TITLE = '에이전트 탭';
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_REPL_PREFERENCE_FAILURE'];

const FORM = `<!doctype html><meta charset="utf-8"><title>R3 form</title>
<h1>REPL form</h1>
<nav>${Array.from({ length: 12 }, (_, n) => '<a href="/form#section-' + (n + 1) + '">Section ' + (n + 1) + '</a>').join(' ')}</nav>
<form id="f"><label>Name <input id="name" name="name"></label> <button type="submit">Send</button></form>
<div id="out"></div>
<script>
document.getElementById('f').addEventListener('submit', async event => {
  event.preventDefault();
  const name = document.getElementById('name').value;
  await fetch('/submit', { method: 'POST', body: JSON.stringify({ name, trusted: event.isTrusted, visible: document.visibilityState }) });
  const done = document.createElement('button');
  done.type = 'button';
  done.textContent = 'Sent: ' + name;
  document.getElementById('out').append(done);
});
</script>`;

// The page of the `browse-events` scenario: a button that asks, a frame of the same site and
// one of another site (`localhost` instead of `127.0.0.1`).
const events = port => `<!doctype html><meta charset="utf-8"><title>R3 events</title>
<h1>Events</h1>
<button id="ask" type="button">Ask</button>
<p id="log">log:</p>
<iframe src="/inner?who=inner" title="Same site frame" width="300" height="80"></iframe>
<iframe src="http://localhost:${port}/inner?who=cross" title="Cross site frame" width="300" height="80"></iframe>
<script>
document.getElementById('ask').addEventListener('click', () => {
  document.getElementById('log').textContent += ' confirmed:' + confirm('Sure?');
});
</script>`;
const inner = (who, dialog = false) => `<!doctype html><meta charset="utf-8"><title>inner ${who}</title>
<button id="b" type="button">Inner ${who}</button>
<script>document.getElementById('b').addEventListener('click', event => { fetch('/hit?who=${who}&trusted=' + event.isTrusted); ${dialog ? "alert('Frame ready');" : ''} });</script>`;

// The test pages. Every request is counted; a POST to /submit is kept.
async function startPages() {
  const hits = new Map();
  const posts = [];
  const clicks = [];
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, 'http://127.0.0.1');
    hits.set(url.pathname, (hits.get(url.pathname) || 0) + 1);
    const html = body => response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' }).end(body);
    if (url.pathname === '/skill-data') return html('<!doctype html><h1>Report</h1><table hidden><tr><td>hidden</td></tr></table><table><caption>Totals</caption><tr><th>City</th><th>Count</th></tr><tr><td>Seoul</td><td>7</td></tr></table>');
    if (url.pathname === '/elements') return html('<!doctype html><title>Element fixture</title><button>Original</button><input type=file>');
    if (url.pathname === '/popup-child') return html('<!doctype html><title>Explicit popup</title>');
    if (url.pathname === '/session-ops') return html('<!doctype html><title>Session export</title><h1>Naru fixture</h1>');
    if (url.pathname === '/session-info') return response.writeHead(200, { 'Content-Type': 'application/json' }).end('{"fixture":"ok"}');
    if (url.pathname === '/chooser-files') return html(`<!doctype html><title>Chooser</title><label id="single-label" for="single">Choose file</label><input id="single" type="file" hidden><iframe id="chooser-frame" src="http://localhost:${server.address().port}/chooser-frame"></iframe><iframe id="private-frame" src="/chooser-denied"></iframe><button id="open-private" onclick="document.getElementById(&quot;private-frame&quot;).contentDocument.querySelector(&quot;input&quot;).click()">Choose in frame</button>`);
    if (url.pathname === '/chooser-frame' || url.pathname === '/chooser-denied') return html('<!doctype html><input type="file" id="multi" multiple>');
    if (url.pathname === '/uploads') return html('<!doctype html><title>Upload</title><form method="post" action="/submit"><input id="single" type="file" name="file"><button>Submit</button></form><iframe id="outer" src="/upload-frame"></iframe>');
    if (url.pathname === '/upload-frame') return html('<!doctype html><iframe id="inner-denied" src="/upload-input-denied"></iframe><iframe id="inner-allowed" src="/upload-input-allowed"></iframe>');
    if (['/upload-input-denied', '/upload-input-allowed'].includes(url.pathname)) return html('<!doctype html><form method="post" action="/submit"><input id="multi" type="file" multiple name="files"><button>Submit</button></form>');
    if (url.pathname === '/downloads') return html('<!doctype html><title>Session downloads</title>' +
      [0, 1, 2].map(n => '<a id="save' + n + '" href="/attachment?attempt=' + n + '" download>Save fixture ' + n + '</a> ').join(''));
    if (url.pathname === '/attachment') return response.writeHead(200, {
      'Content-Type': 'text/plain', 'Content-Disposition': 'attachment; filename="sample.txt"', 'Cache-Control': 'no-store',
    }).end('Naru local attachment');
    if (url.pathname === '/frame-tree') return html('<!doctype html><title>Frame tree</title><iframe name="outer" id="outer" src="/frame-branch" height="250"></iframe>');
    if (url.pathname === '/frame-branch') return html('<!doctype html><iframe name="inner" src="/inner?who=inner&amp;dialog=1"></iframe>');
    if (url.pathname === '/events') return html(events(server.address().port));
    if (url.pathname === '/inner') return html(inner(url.searchParams.get('who') === 'cross' ? 'cross' : 'inner', url.searchParams.has('dialog')));
    if (url.pathname === '/user') return html('<!doctype html><meta charset="utf-8"><title>R3 user</title><h1>User page</h1>');
    if (url.pathname === '/popup') return html('<!doctype html><meta charset="utf-8"><title>R3 popup</title><h1>Popup</h1><a target="_blank" href="/user?from=popup">Open in a new tab</a>');
    if (url.pathname === '/hit') { clicks.push(Object.fromEntries(url.searchParams)); return response.writeHead(204).end(); }
    if (request.method === 'POST' && url.pathname === '/submit') {
      let body = '';
      request.on('data', chunk => { body += chunk; });
      request.on('end', () => { try { posts.push(JSON.parse(body)); } catch { posts.push({ raw: body }); } response.writeHead(204).end(); });
    } else if (url.pathname === '/form') html(FORM);
    else if (url.pathname === '/auth/callback') html('<!doctype html><title>callback</title><p>must not be shown');
    else response.writeHead(404).end();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return { origin: 'http://127.0.0.1:' + server.address().port, hits, posts, clicks, close: () => new Promise(resolve => server.close(resolve)) };
}

function startApp(project, profile, port, env) {
  const app = fs.realpathSync(process.env.NARU_TEST_CEF_EXE || path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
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

// One run of the app with a conversation page attached. The conversation page is an extension
// page, so `chrome.tabs` and `chrome.tabGroups` can be asked through it.
async function withApp(project, profile, env, body) {
  const port = await A.reservePort();
  const linesBefore = hostLog(profile).length;
  const record = startApp(project, profile, port, env);
  let page;
  let result;
  try {
    await until('Debug endpoint', () => !record.exited && fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(r => r.ok), 30_000);
    await H.openTab(port, A.CONVERSATION);
    page = (await H.attach(port, t => t.url.startsWith(A.CONVERSATION), 'Conversation page')).cdp;
    const ai = async () => (await A.stateOf(page)).ai;
    const ready = await until('Echo provider', async () => { const s = await ai(); return s.workspace && s.provider && s.model ? s : null; }, 30_000);
    const SEND = { type: 'ai_send', provider: ready.provider, model: ready.model };
    const command = body_ => A.commandOf(page, body_);
    const session = async () => (await ai()).session || null;
    const chromeCall = expression => page.evaluate('(async () => JSON.stringify(await (' + expression + ')))()').then(text => (text === undefined ? undefined : JSON.parse(text)));
    const shot = async name => {
      const dir = path.join(project, 'cef-host', 'r3-evidence');
      fs.mkdirSync(dir, { recursive: true });
      const png = await page.send('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(path.join(dir, name + '.png'), Buffer.from(png.data, 'base64'));
    };
    result = await body({ page, port, ai, command, session, chromeCall, shot, SEND });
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
    if (!reply.more || !reply.rows.length) break;
    after = reply.rows[reply.rows.length - 1].id;
  }
  // The text of a tool result is cut in a page of rows: the whole row is fetched.
  for (let index = 0; index < rows.length; index++) {
    if (rows[index].role === 'toolResult' && rows[index].truncated) {
      const full = await command({ type: 'ai_session_row', conversation_id: id, id: rows[index].id });
      check(full.ok && full.row, 'Row: ' + JSON.stringify(full).slice(0, 200));
      rows[index] = full.row;
    }
  }
  return rows;
};
const textOf = row => row.content.filter(p => p.type === 'text').map(p => p.text).join('\n');
const replResults = rows => rows.filter(r => r.role === 'toolResult' && r.toolName === 'repl');

// Sends one message in a new conversation and waits for the run to end.
async function runPrompt({ ai, command, session, SEND }, prompt, timeout = 90_000) {
  let reply = await command({ type: 'ai_new_conversation', project_id: null });
  check(reply.ok, 'New conversation: ' + JSON.stringify(reply));
  reply = await command({ ...SEND, prompt });
  check(reply.ok, 'Send: ' + JSON.stringify(reply));
  let running = false;
  const done = await until('Run finished', async () => {
    const s = await session();
    if (!s) return null;
    if (s.status === 'running') running = true;
    return s.status !== 'running' && running ? s : null;
  }, timeout, 50);
  const conversation = (await ai()).workspace.active_id;
  return { done, conversation, rows: await rowsOf(command, conversation) };
}

async function run(project, keep, popup, framesOnly, downloadsOnly, uploadsOnly, chooserFilesOnly, sessionOpsOnly, pageElementsOnly, skillScriptsOnly, isolationOnly) {
  const report = { status: 'failed', started: new Date().toISOString(), checks: {} };
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'r3-repl-'));
  report.profile = profile;
  const sessions = path.join(profile, 'naru', 'ai', 'sessions');
  const pages = await startPages();
  const base = { NARU_AGENT_RT: '1', NARU_TEST_RT_FIXTURE_ORIGIN: pages.origin };
  let stage = 'browse-frames';
  try {
    if (isolationOnly) {
      for (const phase of ['context', 'browser']) {
        for (const preference of ['proxy', 'webrtc.ip_handling_policy']) {
          stage = phase + '.' + preference;
          const expected = `REPL ${phase}: could not set preference ${preference}`;
          const linesBefore = hostLog(profile).length;
          await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-blocked', NARU_TEST_REPL_PREFERENCE_FAILURE: stage }, async app => {
            check((await app.command({ type: 'ai_new_conversation', project_id: null })).ok, 'Create conversation');
            const id = (await app.ai()).workspace.active_id;
            // Retry the same context key to check that a failed attempt leaves it available.
            for (let attempt = 1; attempt <= 2; attempt++) {
              check((await app.command({ ...app.SEND, prompt: 'Test the local form fixture.' })).ok, 'Start REPL run');
              const results = await until('REPL creation failures', async () => {
                const results = replResults(await rowsOf(app.command, id));
                return results.length >= attempt && (await app.session())?.status === 'idle' ? results : null;
              }, 30_000);
              const result = results[attempt - 1];
              check(result.isError && textOf(result).includes(expected), 'REPL result: ' + textOf(result));
            }
          });
          const lines = hostLog(profile).slice(linesBefore);
          check(lines.filter(line => line.includes(expected)).length === 2, 'Both attempts must fail at the specified preference');
          check(!lines.some(line => /repl context .* created id=/.test(line)), 'An unisolated REPL browser was published');
          check(lines.filter(line => /repl context .* closed id=/.test(line)).length === (phase === 'browser' ? 2 : 0),
            'Only browsers that were actually created should be closed');
          check(!pages.hits.get('/form') && !pages.hits.get('/submit'), 'REPL code ran even though context creation failed');
          report.checks[stage] = true;
        }
      }
      stage = 'isolated-context-recovery';
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse' }, async app => {
        const { done, rows } = await runPrompt(app, 'Test the local form fixture.');
        const results = replResults(rows);
        check(done.status === 'idle' && results.length > 0 && results.every(result => !result.isError),
          'REPL results: ' + JSON.stringify(results.map(textOf)).slice(0, 600));
        check(pages.posts.some(post => post.name === TYPED && post.trusted), 'The working REPL did not submit the fixture form');
      });
      report.checks[stage] = true;
      report.status = 'passed';
      return report;
    }
    if (downloadsOnly) {
      stage = 'browse-downloads';
      const account = path.dirname(sessions);
      fs.mkdirSync(account, { recursive: true });
      fs.writeFileSync(path.join(account, 'agent-settings.json'), JSON.stringify({
        version: 1, permission: { rules: { ask: [{ type: 'browser', action: 'download' }] } },
      }));
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-downloads' }, async ({ ai, command, session, SEND }) => {
        check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'Create download conversation');
        const id = (await ai()).workspace.active_id;
        check((await command({ ...SEND, prompt: 'Test the local download fixture.' })).ok, 'Start download run');
        const answered = new Set();
        for (const [attempt, verdict] of ['deny', 'allow', 'allow'].entries()) {
          const pending = await until('Download permission', async () => {
            const item = (await session())?.suspension;
            return item && !answered.has(item.id) ? item : null;
          }, 45000);
          check(pending.request?.action === 'download' && pending.request.url === pages.origin + '/attachment?attempt=' + attempt,
            'Unexpected request: ' + JSON.stringify(pending));
          answered.add(pending.id);
          const reply = await command({ type: 'ai_session_resolve', conversation_id: id, suspension_id: pending.id, response: { verdict, always: false } });
          check(reply.ok, 'Resolve download request: ' + JSON.stringify(reply));
        }
        await until('Downloaded files', async () => (await session())?.status === 'idle', 45000);
        const results = replResults(await rowsOf(command, id));
        check(results.length === 1 && !results[0].isError, 'Download result: ' + JSON.stringify(results));
        const text = textOf(results[0]);
        const files = results[0].details.filesChanged;
        check(text.includes('BLOCKED DownloadError') && (text.match(/SAVED sample.txt/g) || []).length === 2, text);
        check(files?.length === 2 && files[0] !== files[1], 'Distinct download artifacts: ' + JSON.stringify(files));
        const folder = path.join(sessions, fs.readdirSync(sessions).find(n => n.endsWith('_' + id)));
        for (const file of files) {
          check(/^artifacts\/download-[a-f0-9]{32}-sample\.txt$/.test(file) && text.includes(file), 'Session-relative path: ' + file);
          check(fs.readFileSync(path.join(folder, file), 'utf8') === 'Naru local attachment', 'Download contents');
        }
        check(!fs.readdirSync(path.join(folder, 'tmp')).some(n => n.startsWith('download-')), 'Leftover staging files');
        check(pages.hits.get('/attachment') === 3, 'Expected exactly three original HTTP requests');
        report.checks.downloads = true;
      });
      report.status = 'passed';
      return report;
    }
    if (skillScriptsOnly) {
      stage = 'browse-skill-scripts';
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: stage }, async app => {
        const skill = path.join(profile, 'naru', 'ai', 'skills', 'builtin', 'visualize', 'SKILL.md');
        const { rows } = await runPrompt(app, skill);
        const results = replResults(rows);
        const output = results.map(textOf).join(' ');
        check(results.length === 2 && results.every(result => !result.isError), output || 'No skill result');
        for (const marker of ['BEFORE_READ PermissionDeniedError', 'TABLE Totals City|Count|Seoul|7 false',
          'OUTLINE Report', 'STALE', 'REINSTALLED 2']) check(output.includes(marker), output);
        report.checks.skillPageScripts = true;
        // Same public capability probe used by the composer. No recognition session starts.
        report.checks.localSpeech = await app.chromeCall(`(async () => {
          const R = window.SpeechRecognition || window.webkitSpeechRecognition;
          const lang = navigator.language || 'ko-KR';
          const local = !!R && 'processLocally' in R.prototype && typeof R.available === 'function';
          if (!local) return { lang, local, canInstall: false };
          try { return { lang, local, canInstall: typeof R.install === 'function',
            availability: await R.available({ langs: [lang], processLocally: true }) }; }
          catch (error) { return { lang, local, error: error.name }; }
        })()`);
      });
      report.status = 'passed';
      return report;
    }
    if (pageElementsOnly) {
      stage = 'browse-page-elements';
      const preferences = path.join(profile, 'Default');
      fs.mkdirSync(preferences, { recursive: true });
      fs.writeFileSync(path.join(preferences, 'Preferences'), JSON.stringify({
        profile: { default_content_setting_values: { notifications: 2 } },
      }));
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: stage }, async app => {
        const { rows } = await runPrompt(app, 'Exercise the document handle and open a local popup.');
        const results = replResults(rows);
        const output = results.map(textOf).join(' ');
        check(results.length === 1 && !results[0].isError, output || 'Missing element result');
        for (const marker of ['HANDLE Original', 'STALE_HANDLE', 'CHOOSER_HANDLE file', 'SITE_NOTIFICATIONS PermissionDeniedError', 'POPUP Explicit popup true'])
          check(output.includes(marker), output);
        check(!output.includes('UNEXPECTED_REBOUND'), output);
        report.checks.handles = report.checks.popup = true;
      });
      report.status = 'passed';
      return report;
    }
    if (sessionOpsOnly) {
      stage = 'browse-session-ops';
      fs.mkdirSync(path.dirname(sessions), { recursive: true });
      fs.writeFileSync(path.join(path.dirname(sessions), 'agent-settings.json'), JSON.stringify({
        version: 1, permission: { rules: { allow: [{ type: 'network', url: pages.origin + '/*' }] } },
      }));
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: stage }, async app => {
        const { conversation, rows } = await runPrompt(app, 'Exercise session files and export the local tab.');
        const results = replResults(rows);
        const output = results.map(textOf).join(' ');
        check(results.length === 1 && !results[0].isError, output || 'Missing session result');
        for (const marker of ['FS_META true 6 true', 'FS_RESULT 나루', 'SITE_FETCH 200 ok',
          'CROSS_ORIGIN_REFUSED', 'PDF %PDF-', 'VIDEO artifacts/proof.avi']) check(output.includes(marker), output);
        const folder = path.join(sessions, fs.readdirSync(sessions).find(name => name.endsWith('_' + conversation)));
        check(fs.readFileSync(path.join(folder, 'artifacts/demo/kept.txt'), 'utf8') === '나루', 'Renamed copy');
        check(!fs.existsSync(path.join(folder, 'artifacts/demo/nested/source.txt')), 'Deleted source');
        check(!fs.existsSync(path.join(folder, 'tmp/disposable')), 'Deleted tree');
        const pdf = fs.readFileSync(path.join(folder, 'artifacts/proof.pdf'));
        const avi = fs.readFileSync(path.join(folder, 'artifacts/proof.avi'));
        check(pdf.subarray(0, 5).toString() === '%PDF-' && pdf.includes('%%EOF'), 'Saved PDF');
        check(avi.subarray(0, 4).toString() === 'RIFF' && avi.subarray(8, 12).toString() === 'AVI ' &&
          avi.readUInt32LE(4) + 8 === avi.length && avi.includes('idx1'), 'Saved AVI');
        for (const name of ['artifacts/proof.pdf', 'artifacts/proof.avi'])
          check(results[0].details.filesChanged?.includes(name), 'Missing artifact card ' + name);
        check(pages.hits.get('/session-info') === 1, 'Expected one fixture request');
        report.checks.sessionFiles = report.checks.pageExports = report.checks.siteFetch = true;
      });
      report.status = 'passed';
      return report;
    }
    if (chooserFilesOnly) {
      stage = 'browse-chooser-files';
      fs.mkdirSync(path.dirname(sessions), { recursive: true });
      fs.writeFileSync(path.join(path.dirname(sessions), 'agent-settings.json'), JSON.stringify({
        version: 1, permission: { rules: { deny: [{ type: 'browser', action: 'modify', url: pages.origin + '/chooser-denied' }] } },
      }));
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: stage }, async app => {
        const { conversation, rows } = await runPrompt(app, 'Exercise the local file chooser and session files.');
        const results = replResults(rows);
        const output = results.map(textOf).join(' ');
        check(results.length === 1 && !results[0].isError, output || 'Missing chooser results');
        check(output.includes('CHOOSER_SINGLE false 나루 확인 chooser.txt|나루 확인'), output);
        check(output.includes('BYTES 0,127,128,255') && output.includes('CHOOSER_MULTI true chooser.txt|chooser.bin'), output);
        check(output.includes('CHOOSER_DENIED PermissionDeniedError 0'), output);
        check((output.match(/REFUSED/g) || []).length === 2 && !output.includes('UNEXPECTED'), output);
        check(results[0].details.filesChanged?.includes('artifacts/chooser.txt'), 'Missing artifact card');
        const folder = path.join(sessions, fs.readdirSync(sessions).find(name => name.endsWith('_' + conversation)));
        check(fs.readFileSync(path.join(folder, 'artifacts/chooser.txt'), 'utf8') === '나루 확인', 'Incorrect stored text');
        check(fs.readFileSync(path.join(folder, 'tmp/chooser.bin')).equals(Buffer.from([0,127,128,255])), 'Incorrect stored bytes');
        check(!pages.hits.has('/submit'), 'Fixture must not submit the selection');
        report.checks.fileChooserAndSessionFiles = true;
      });
      report.status = 'passed';
      return report;
    }
    if (uploadsOnly) {
      stage = 'browse-uploads';
      const account = path.dirname(sessions);
      fs.mkdirSync(account, { recursive: true });
      fs.writeFileSync(path.join(account, 'agent-settings.json'), JSON.stringify({
        version: 1, permission: { rules: { ask: [{ type: 'browser', action: 'modify', url: pages.origin + '/upload-input-*' }] } },
      }));
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-uploads' }, async ({ ai, command, session, SEND }) => {
        check((await command({ type: 'ai_new_conversation', project_id: null })).ok, 'Create upload conversation');
        const id = (await ai()).workspace.active_id;
        check((await command({ ...SEND, prompt: 'prepare-upload' })).ok, 'Start upload preparation');
        await until('Prepared upload session', async () => (await session())?.status === 'idle', 45000);
        const folder = path.join(sessions, fs.readdirSync(sessions).find(n => n.endsWith('_' + id)));
        for (const [name, text] of [['attachments/one.txt', 'one'], ['artifacts/two.txt', 'two'], ['tmp/three.txt', 'three']]) {
          fs.writeFileSync(path.join(folder, name), text);
        }
        check((await command({ ...SEND, prompt: 'Choose only the three local fixture files.' })).ok, 'Start upload run');
        let last;
        for (const [verdict, destination] of [['deny', 'denied'], ['allow', 'allowed']]) {
          const pending = await until('File input browser permission', async () => {
            const item = (await session())?.suspension;
            return item && item.id !== last ? item : null;
          }, 45000);
          check(pending.request?.action === 'modify' && pending.request.url === pages.origin + '/upload-input-' + destination,
            'Unexpected upload approval: ' + JSON.stringify(pending));
          last = pending.id;
          const reply = await command({ type: 'ai_session_resolve', conversation_id: id, suspension_id: pending.id, response: { verdict, always: false } });
          check(reply.ok, 'Resolve upload approval: ' + JSON.stringify(reply));
        }
        await until('Selected local files', async () => (await session())?.status === 'idle', 45000);
        const results = replResults(await rowsOf(command, id));
        check(results.length === 1 && !results[0].isError, 'Upload result: ' + JSON.stringify(results));
        const text = textOf(results[0]);
        check(text.includes('TOP') && text.includes('one.txt') && text.includes('CLEARED 0'), text);
        check((text.match(/REFUSED /g) || []).length === 3 && text.includes('DENIED PermissionDeniedError 0') && !text.includes('UNEXPECTED'), text);
        check(text.includes('NESTED') && ['one.txt:one', 'two.txt:two', 'three.txt:three'].every(marker => text.includes(marker)), text);
        check(!pages.hits.has('/submit'), 'Selecting files must not submit the form');
        report.checks.uploads = true;
      });
      report.status = 'passed';
      return report;
    }
    await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-frames' }, async app => {
      const { rows } = await runPrompt(app, '중첩 프레임 안의 버튼을 눌러 주세요.');
      const results = replResults(rows);
      const output = results.map(textOf).join(' ');
      check(results.length === 1 && !results[0].isError, 'Frame result: ' + output);
      check(output.includes('frame read: true Inner inner') && output.includes('the selected element is not a frame'), output);
      check(output.includes('frame dialog: Frame ready'), output);
      check(output.includes('frame tree:') && output.includes('outer') && output.includes('inner'), output);
      await until('Nested frame button received a trusted click', () => pages.clicks.some(c => c.who === 'inner' && c.trusted === 'true'), 5000);
      report.checks.frameLocators = true;
    });
    if (framesOnly) {
      report.status = 'passed';
      return report;
    }
    pages.clicks.length = 0;
    stage = 'browse';
    await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse' }, async app => {
      const { chromeCall, shot, port } = app;
      // The tab the user is on: the conversation page this test opened.
      const activeBefore = await chromeCall('chrome.tabs.query({ active: true })');
      const tabsBefore = await chromeCall('chrome.tabs.query({})');
      check(activeBefore.length >= 1, 'No active tab before the run');
      const visibleBefore = await H.visibleTargets(port);

      const { done, conversation, rows } = await runPrompt(app, '시험 페이지의 양식을 채워 주세요');
      check(done.status === 'idle' && done.error === null, 'End state: ' + JSON.stringify(done).slice(0, 400));
      const results = replResults(rows);
      report.replResults = results.map(r => ({ isError: r.isError, details: r.details, text: textOf(r).slice(0, 1500) }));
      check(results.length === 3 && results.every(r => r.isError === false), 'repl results: ' + JSON.stringify(report.replResults).slice(0, 1500));
      report.checks.ran = true;

      // 1: the new tab and its snapshot.
      const first = textOf(results[0]);
      check(first.includes('Opened a new tab and set it active: tabs[0]') && first.includes(pages.origin + '/form'), 'First output: ' + first);
      check(/- textbox "Name" \[ref=e\d+\]/.test(first) && /- button "Send" \[ref=e\d+\]/.test(first), 'The snapshot has no text box or button: ' + first);
      // 2: the text box was filled by its ref, the button clicked by its name; the next snapshot is a diff.
      const second = textOf(results[1]);
      check(second.includes('# snapshot diff:') && second.includes('+ ') && second.includes('Sent: ' + TYPED), 'Second output is not a diff with the new button: ' + second);
      const calls = rows.filter(r => r.role === 'assistant').flatMap(r => r.content.filter(p => p.type === 'toolCall'));
      check(/page\.locator\("e\d+"\)\.fill/.test(calls[1].arguments.code) && calls[1].arguments.code.includes('name: "Send"'), 'The second call did not use what the snapshot showed: ' + calls[1].arguments.code);
      check(pages.posts.length === 1 && pages.posts[0].name === TYPED && pages.posts[0].trusted === true, 'The form was not submitted with trusted input: ' + JSON.stringify(pages.posts));
      report.submitted = pages.posts[0];
      report.checks.formSubmitted = true;
      // 3: the screenshot file and the displayed image.
      const third = results[2];
      const image = third.content.find(p => p.type === 'image');
      check(image && /^tmp\/repl-display-[A-Za-z0-9]+\.png$/.test(image.path) && image.mimeType === 'image/png', 'No displayed image: ' + JSON.stringify(third.content).slice(0, 400));
      check(textOf(third).includes('Displayed image saved to: ' + image.path + ' [png]') && textOf(third).includes(pages.origin + '/form'), 'Third output: ' + textOf(third));
      check(typeof third.details.elapsedMs === 'number' && third.details.currentUrl === pages.origin + '/form', 'details: ' + JSON.stringify(third.details));
      const names = fs.readdirSync(sessions).filter(name => name.endsWith('_' + conversation));
      check(names.length === 1, 'Session folder of the conversation: ' + names.join(','));
      const folder = path.join(sessions, names[0]);
      const png = Buffer.from([0x89, 0x50, 0x4e, 0x47]);
      for (const file of ['tmp/browse-result.png', image.path]) {
        const bytes = fs.readFileSync(path.join(folder, file));
        check(bytes.length > 1000 && bytes.subarray(0, 4).equals(png), 'Not a PNG: ' + file);
      }
      fs.mkdirSync(path.join(project, 'cef-host', 'r3-evidence'), { recursive: true });
      fs.copyFileSync(path.join(folder, 'tmp', 'browse-result.png'), path.join(project, 'cef-host', 'r3-evidence', 'browse-agent-tab.png'));
      report.checks.images = true;

      // The tab table of the session.
      const record = JSON.parse(fs.readFileSync(path.join(folder, 'session.json'), 'utf8'));
      check(record.tabs.length === 1 && record.tabs[0].ownership === 'owned' && record.tabs[0].source === 'open_tab'
        && record.tabs[0].url === pages.origin + '/form' && record.active_tab === record.tabs[0].target_id
        && record.tabs[0].last_snapshot && record.tabs[0].last_snapshot.tree.includes('Sent: '), 'session.json tabs: ' + JSON.stringify(record.tabs).slice(0, 600));
      report.checks.tabTable = true;

      // The new tab is in the background: what the user had in front is still in front.
      const tabsAfter = await chromeCall('chrome.tabs.query({})');
      const activeAfter = await chromeCall('chrome.tabs.query({ active: true })');
      const opened = tabsAfter.filter(tab => !tabsBefore.some(old => old.id === tab.id));
      check(opened.length === 1 && opened[0].url === pages.origin + '/form' && opened[0].active === false, 'New tabs: ' + JSON.stringify(opened.map(t => [t.url, t.active])));
      check(JSON.stringify(activeAfter.map(t => t.id).sort()) === JSON.stringify(activeBefore.map(t => t.id).sort()), 'The active tab changed: ' + JSON.stringify([activeBefore.map(t => t.url), activeAfter.map(t => t.url)]));
      // The hidden context is a page target of the debug port (it is no tab) and always says
      // "visible"; every other target is as visible as it was.
      const hidden = (await H.listTargets(port)).filter(t => /^https:\/\/naru-repl\.localhost\//.test(t.url)).map(t => t.id);
      check(hidden.length === 1, 'Hidden context targets: ' + hidden.length);
      const visibleAfter = (await H.visibleTargets(port)).filter(id => !hidden.includes(id));
      check(JSON.stringify(visibleAfter) === JSON.stringify(visibleBefore), 'The visible targets changed: ' + JSON.stringify([visibleBefore, visibleAfter]));
      check(pages.posts[0].visible === 'visible', 'The page did not see itself as visible while the agent worked (focus emulation): ' + pages.posts[0].visible);
      report.checks.background = true;

      // The tab group of the agent.
      const group = opened[0].groupId >= 0 ? await chromeCall('chrome.tabGroups.get(' + opened[0].groupId + ')') : null;
      report.group = group;
      check(group && group.title === GROUP_TITLE, 'The new tab is not in the agent tab group: ' + JSON.stringify([opened[0].groupId, group]));
      check(!first.includes('[warning]'), 'The first output has a warning: ' + first);
      report.checks.tabGroup = true;

      // The hidden context is no tab and no window.
      check(!tabsAfter.some(tab => /naru-repl\.localhost/.test(tab.url || '') || /naru-repl\.localhost/.test(tab.pendingUrl || '')), 'The hidden context shows as a tab');
      const windows = await chromeCall('chrome.windows.getAll({})');
      check(windows.length === 1, 'Windows: ' + windows.length);
      const targets = await H.listTargets(port);
      report.hiddenTarget = targets.filter(t => /naru-repl\.localhost/.test(t.url)).map(t => t.type);
      check(hostLog(profile).some(line => /repl context .* created/.test(line)), 'naru-host.log has no hidden context');
      report.checks.hiddenContext = true;

      await until('Answer on the page', async () => /채우고 제출/.test(await app.page.evaluate('document.body.innerText')), 10_000);
      await shot('browse-conversation');
    });

    stage = 'browse-timeout';
    await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-timeout', NARU_TEST_REPL_TIMEOUT_MS: '3000' }, async app => {
      const started = Date.now();
      const { done, rows } = await runPrompt(app, '끝나지 않는 코드를 돌려 주세요');
      const elapsed = Date.now() - started;
      const [result] = replResults(rows);
      const text = result ? textOf(result) : '';
      report.timeout = { elapsed, details: result && result.details, text };
      check(done.status === 'idle', 'End state: ' + JSON.stringify(done).slice(0, 300));
      check(result && result.isError === true && text.startsWith('Error: TimeoutError:') && text.includes('[timed out while running: console.log(\'started\');'), 'Timeout result: ' + text);
      check(text.includes('started'), 'The output from before the timeout is missing: ' + text);
      check(result.details.elapsedMs >= 3000 && result.details.elapsedMs < 12_000, 'elapsedMs: ' + result.details.elapsedMs);
      report.checks.timeout = true;
      await app.shot('timeout-conversation');
    });

    stage = 'browse-blocked';
    await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-blocked' }, async app => {
      const { done, rows } = await runPrompt(app, '금지된 주소로 가 보세요');
      const [result] = replResults(rows);
      const text = result ? textOf(result) : '';
      report.blocked = { details: result && result.details, text };
      check(done.status === 'idle' && result && result.isError === false, 'End state: ' + JSON.stringify([done.status, result && result.isError, text]).slice(0, 600));
      check(text.includes('openTab: Navigation to https://naru-api.localhost/v1/state is not allowed in Naru.'), 'openTab was not refused: ' + text);
      check(text.includes('goto: Navigation to chrome://settings/ is not allowed in Naru.'), 'goto was not refused: ' + text);
      check(text.includes('[system] Navigation to ' + pages.origin + '/auth/callback?code=1 is not allowed in Naru.'), 'The navigation of the page was not refused: ' + text);
      check(text.includes('url: ' + pages.origin + '/form'), 'The tab left its page: ' + text);
      check(!pages.hits.get('/auth/callback'), 'The callback address was requested');
      const urls = (await app.chromeCall('chrome.tabs.query({})')).map(tab => tab.url);
      check(!urls.some(url => /naru-api\.localhost|chrome:\/\/settings/.test(url)), 'A refused address is open: ' + urls.join(' '));
      report.checks.blocked = true;
    });

    stage = 'browse-events';
    await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-events' }, async app => {
      const { chromeCall, command, port } = app;
      // A tab of the user, opened before the agent starts.
      const own = await chromeCall('chrome.tabs.getCurrent()');
      await H.openTab(port, pages.origin + '/user');
      // The conversation page stays the tab in front (of this test's own window).
      await chromeCall('chrome.tabs.update(' + own.id + ', { active: true })');
      const { done, conversation, rows } = await runPrompt(app, '대화상자와 프레임을 확인해 주세요');
      const results = replResults(rows);
      report.events = results.map(r => ({ isError: r.isError, text: textOf(r) }));
      report.clicks = pages.clicks;
      check(done.status === 'idle' && results.length === 2 && results.every(r => r.isError === false), 'repl results: ' + JSON.stringify(report.events).slice(0, 2500));
      const first = textOf(results[0]);
      // The snapshot goes into the frames: the same-site one has to be there.
      check(/- iframe "Same site frame" \[ref=e\d+\]/.test(first) && /button "Inner inner" \[ref=f\d+e\d+\]/.test(first), 'The same-site frame is not in the snapshot: ' + first);
      report.crossSiteFrameInSnapshot = /button "Inner cross" \[ref=f\d+e\d+\]/.test(first);
      // The dialog was accepted without anybody and the model was told.
      check(/\[system\] `page` showed a confirm dialog: "Sure\?"\. options: \[OK\] \[Cancel\]\. auto-accepted \(OK\)\./.test(first), 'No dialog line: ' + first);
      check(first.includes('log: confirmed:true'), 'The page did not get the answer of the dialog: ' + first);
      report.checks.dialog = true;
      // The tabs of the browser, without the hidden context; the tab of the user was attached and let go.
      const listed = (first.split('\n').find(line => line.startsWith('listed: ')) || '');
      check(listed.includes(pages.origin + '/user') && listed.includes(pages.origin + '/events') && !listed.includes('naru-repl.localhost'), 'Listed tabs: ' + listed);
      check(first.includes('attached: ' + pages.origin + '/user'), 'The tab of the user was not attached: ' + first);
      const tabs = await chromeCall('chrome.tabs.query({})');
      check(tabs.some(tab => tab.url === pages.origin + '/user'), 'closeTab closed a tab of the user');
      report.checks.borrowedTab = true;
      // Buttons inside the frames, clicked by their refs with trusted input.
      const second = textOf(results[1]);
      check(/frame buttons clicked: [12]/.test(second), 'Second output: ' + second);
      await until('Click inside the same-site frame', () => pages.clicks.some(c => c.who === 'inner' && c.trusted === 'true'), 5000);
      report.crossSiteFrameClicked = pages.clicks.some(c => c.who === 'cross' && c.trusted === 'true');
      report.checks.frames = true;
      const record = JSON.parse(fs.readFileSync(path.join(sessions, fs.readdirSync(sessions).find(name => name.endsWith('_' + conversation)), 'session.json'), 'utf8'));
      check(record.tabs.length === 1 && record.tabs[0].ownership === 'owned' && record.tabs[0].url === pages.origin + '/events', 'session.json tabs: ' + JSON.stringify(record.tabs.map(t => [t.url, t.ownership, t.source])));
      await app.shot('events-conversation');

      // Deleting the conversation closes the tab the agent opened, not the tab of the user.
      const reply = await command({ type: 'ai_delete_conversation', id: conversation });
      check(reply.ok, 'Delete: ' + JSON.stringify(reply));
      const left = await until('Agent tab closed', async () => {
        const urls = (await chromeCall('chrome.tabs.query({})')).map(tab => tab.url);
        return urls.some(url => url.endsWith('/events')) ? null : urls;
      }, 10_000);
      check(left.includes(pages.origin + '/user'), 'The tab of the user was closed with the session: ' + left.join(' '));
      report.checks.discard = true;
    });

    if (popup) {
      stage = 'browse-popup';
      await withApp(project, profile, { ...base, NARU_TEST_RT_FIXTURE: 'browse-popup' }, async app => {
        const { chromeCall } = app;
        const activeBefore = await chromeCall('chrome.tabs.query({ active: true })');
        const { done, conversation, rows } = await runPrompt(app, '새 탭을 여는 링크를 눌러 주세요');
        const [result] = replResults(rows);
        const text = result ? textOf(result) : '';
        report.popup = { text };
        check(done.status === 'idle' && result && result.isError === false, 'End state: ' + JSON.stringify([done.status, result && result.isError, text]).slice(0, 800));
        const opener = pages.origin + '/popup';
        const opened = pages.origin + '/user?from=popup';
        // The new tab joined the session; `page` is still the tab the agent was on.
        check(text.includes('tabs: ' + opener + ' ' + opened), 'The popup did not join the session: ' + text);
        check(text.includes('page: ' + opener), '`page` changed: ' + text);
        const record = JSON.parse(fs.readFileSync(path.join(sessions, fs.readdirSync(sessions).find(name => name.endsWith('_' + conversation)), 'session.json'), 'utf8'));
        check(record.tabs.length === 2 && record.tabs[1].source === 'popup' && record.tabs[1].ownership === 'owned' && record.active_tab === record.tabs[0].target_id,
          'session.json tabs: ' + JSON.stringify(record.tabs.map(t => [t.url, t.ownership, t.source])));
        // The extension put it next to its opener: one window, not shown, the agent tab group.
        const placed = await until('Popup next to its opener', async () => {
          const windows = await chromeCall('chrome.windows.getAll({})');
          const tabs = await chromeCall('chrome.tabs.query({})');
          const from = tabs.find(tab => tab.url === opener);
          const to = tabs.find(tab => tab.url === opened);
          return windows.length === 1 && from && to && to.windowId === from.windowId && to.groupId === from.groupId && from.groupId >= 0 ? { from, to } : null;
        }, 15_000);
        report.popup.placed = { opener: [placed.from.index, placed.from.active, placed.from.groupId], popup: [placed.to.index, placed.to.active, placed.to.groupId] };
        check(placed.to.index === placed.from.index + 1 && placed.to.active === false && placed.from.active === false, 'Where the popup ended: ' + JSON.stringify(report.popup.placed));
        const activeAfter = await chromeCall('chrome.tabs.query({ active: true })');
        check(JSON.stringify(activeAfter.map(t => t.id).sort()) === JSON.stringify(activeBefore.map(t => t.id).sort()), 'The active tab changed: ' + JSON.stringify([activeBefore.map(t => t.url), activeAfter.map(t => t.url)]));
        report.checks.popup = true;
      });
    }

    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
    report.hostLogTail = hostLog(profile).slice(-25);
    report.posts = pages.posts;
    report.hits = Object.fromEntries(pages.hits);
  } finally {
    await pages.close();
    if (report.status === 'passed' && !keep) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase() && /^r3-repl-[A-Za-z0-9]+$/.test(path.basename(real))) fs.rmSync(real, { recursive: true, force: true });
    }
  }
  return report;
}

(async () => {
  const project = fs.realpathSync(path.resolve(__dirname, '..'));
  const dir = path.join(project, 'cef-host', 'r3-evidence');
  fs.mkdirSync(dir, { recursive: true });
  const report = await run(project, process.argv.includes('--keep'), process.argv.includes('--popup'), process.argv.includes('--frames-only'), process.argv.includes('--downloads-only'), process.argv.includes('--uploads-only'), process.argv.includes('--chooser-files-only'), process.argv.includes('--session-ops-only'), process.argv.includes('--page-elements-only'), process.argv.includes('--skill-scripts-only'), process.argv.includes('--isolation-only'));
  const file = path.join(dir, 'live-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2) + '\n');
  console.log(report.status.toUpperCase() + ' repl' + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  if (report.status !== 'passed') process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
