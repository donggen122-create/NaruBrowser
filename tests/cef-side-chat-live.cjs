'use strict';

// Account-free R13-4 flow on an isolated desktop and profile.
// Run with node tests/cef-side-chat-live.cjs [--keep].
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { check, until } = H;
const SIDEPANEL = A.CONVERSATION.replace('conversation.html', 'sidepanel.html');
const role = name => '[data-role="' + name + '"]';
const findVisible = selector => '[...document.querySelectorAll(' + JSON.stringify(selector)
  + ')].find(element => element.getClientRects().length > 0)';
const text = (page, selector) => page.evaluate(findVisible(selector) + '?.innerText.trim() ?? null');
const click = (page, selector) => page.evaluate('(() => { const element = ' + findVisible(selector)
  + '; if (!element || element.disabled) return false; element.click(); return true; })()');
const hasAnswer = (page, prompt) => page.evaluate('[...document.querySelectorAll('
  + JSON.stringify(role('session-answer-text')) + ')].some(element => element.getClientRects().length > 0'
  + ' && element.innerText.includes(' + JSON.stringify(prompt) + '))');
const title = role('side-chat-title');
const menu = role('side-chat-menu-button');
const parentPrompt = '곁대화 시험의 상위 메시지';
const childPrompt = '곁대화 시험의 첫 질문';

async function main() {
  const project = path.resolve(__dirname, '..');
  const root = path.join(project, '.tools', 'smoke');
  const temp = path.join(project, '.tools', 'temp');
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const port = await A.reservePort();
  fs.mkdirSync(root, { recursive: true });
  fs.mkdirSync(temp, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'side-chat-live-'));
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of Object.keys(env)) {
    if (/^NARU_(TEST_|AGENT_RT$|AGENT_LEGACY$)/.test(name)) delete env[name];
  }
  env.NARU_TEST_RT_FIXTURE = 'echo';
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const app = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'],
    { cwd: path.dirname(exe), stdio: 'ignore', env });
  let exitCode;
  app.on('exit', code => { exitCode = code; });
  let full, panel, passed = false;
  try {
    await until('Debug endpoint', () => fetch('http://127.0.0.1:' + port + '/json/version',
      { signal: AbortSignal.timeout(1000) }).then(response => response.ok), 40_000);
    await H.openTab(port, A.CONVERSATION);
    full = (await H.attach(port, target => target.url.startsWith(A.CONVERSATION), 'Full conversation')).cdp;
    const ai = async () => (await A.stateOf(full)).ai;
    const command = message => A.commandOf(full, message);
    const ready = await until('Echo provider', async () => {
      const state = await ai();
      return state.workspace?.ready && state.provider && state.model
        && state.providers?.some(provider => provider.provider === state.provider && provider.connected) && state;
    }, 30_000, 200);
    const created = await command({ type: 'ai_new_conversation', project_id: null });
    check(created.ok, 'Create parent: ' + JSON.stringify(created));
    const parent = await until('Parent conversation selected', async () => {
      const { session, workspace } = await ai();
      return session?.id === workspace?.active_id && session?.last_row_id === null && session.id;
    });
    const sent = await command({ type: 'ai_send', provider: ready.provider, model: ready.model, prompt: parentPrompt });
    check(sent.ok, 'Send parent prompt: ' + JSON.stringify(sent));
    await until('Parent answer', async () => (await ai()).session?.status === 'idle'
      && await hasAnswer(full, parentPrompt), 30_000, 200);
    const parentRows = async () => {
      const result = await command({ type: 'ai_session_rows', conversation_id: parent, after: null, limit: 100 });
      check(result.ok && Array.isArray(result.rows), 'Read parent rows: ' + JSON.stringify(result));
      return result.rows;
    };
    const baseline = await parentRows();
    const panelUrl = await full.evaluate('(async () => { const current = await chrome.windows.getCurrent(); '
      + 'await chrome.sidePanel.open({ windowId: current.id }); return chrome.runtime.getURL("sidepanel.html"); })()', { gesture: true });
    check(panelUrl === SIDEPANEL, 'Unexpected side panel URL: ' + panelUrl);
    panel = await until('Side panel debugger target', async () => {
      const target = (await H.listTargets(port)).find(item => item.webSocketDebuggerUrl && item.url.startsWith(SIDEPANEL));
      return target && H.Cdp.connect(target.webSocketDebuggerUrl, port);
    });
    const sideState = conversationId => A.commandOf(panel, { type: 'ai_side_chat_state', parent_id: parent,
      ...(conversationId ? { conversation_id: conversationId } : {}) });
    const sessions = () => fs.readdirSync(path.join(profile, 'naru', 'ai', 'sessions')).sort();
    await until('Parent shown in side panel', () => hasAnswer(panel, parentPrompt));
    const beforeDraft = sessions();
    await until('Open the side chat menu', () => click(panel, menu));
    await until('Choose a new side chat', () => click(panel, role('side-chat-new')));
    await until('New side chat draft', async () => await text(panel, title) === '곁대화'
      && await panel.evaluate('Boolean(' + findVisible(role('prompt') + ':not([disabled])') + ')'));
    const draft = await sideState();
    check(draft.ok && draft.session === null && draft.side_chats.length === 0, 'Opening a draft created a chat: ' + JSON.stringify(draft));
    assert.deepEqual(sessions(), beforeDraft, 'Opening a draft created a session directory');

    await panel.evaluate('(() => { const prompt = ' + findVisible(role('prompt')) + '; prompt.value = '
      + JSON.stringify(childPrompt) + '; prompt.dispatchEvent(new Event("input", { bubbles: true })); })()');
    await until('Send the first side chat prompt', () => click(panel, role('send')));
    const chat = await until('First send creates one side chat', async () => {
      const state = await sideState();
      return state.ok && state.side_chats.length === 1 && state.side_chats[0];
    });
    await until('Side chat answer', async () => (await sideState(chat.id)).session?.status === 'idle'
      && await hasAnswer(panel, childPrompt), 30_000, 200);
    const mainState = await ai();
    check(mainState.workspace.active_id === parent && mainState.session.id === parent
      && await hasAnswer(full, parentPrompt), 'The full conversation lost the selected parent');
    assert.deepEqual(await parentRows(), baseline, 'The side chat changed the parent transcript');

    await until('Return from the side chat', () => click(panel, role('side-chat-back')));
    await until('Parent restored in the side panel', async () => await text(panel, title) === null
      && await hasAnswer(panel, parentPrompt) && !(await hasAnswer(panel, childPrompt)));
    await until('Open the side chat menu again', () => click(panel, menu));
    await until('Reopen the saved side chat', () => click(panel, role('side-chat-reopen')
      + '[data-conversation="' + chat.id + '"]'));
    await until('Saved answer restored', async () => await text(panel, title) !== null
      && await hasAnswer(panel, childPrompt));
    check((await sideState()).side_chats.length === 1 && (await ai()).workspace.active_id === parent,
      'Reopening created another side chat or switched the full conversation');
    passed = true;
  } finally {
    panel?.close();
    full?.close();
    if (exitCode === undefined) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => exitCode !== undefined, 30_000); } catch { app.kill(); }
    if (passed && exitCode === 0 && !process.argv.includes('--keep')) {
      const real = fs.realpathSync(profile);
      if (path.dirname(real).toLowerCase() === fs.realpathSync(root).toLowerCase()
          && /^side-chat-live-[A-Za-z0-9]+$/.test(path.basename(real)) && !fs.lstatSync(profile).isSymbolicLink()) {
        fs.rmSync(real, { recursive: true, force: true });
      }
    }
    if (fs.existsSync(profile)) console.log('Profile kept: ' + profile);
  }
  check(exitCode === 0, 'CEF did not exit normally');
  console.log('PASSED side chat');
}

main().catch(error => {
  console.error('FAILED side chat: ' + error.message);
  process.exitCode = 1;
});
