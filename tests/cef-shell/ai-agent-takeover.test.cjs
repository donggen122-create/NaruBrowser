'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));

const RUN = '11111111-1111-4111-8111-111111111111';
const flush = () => new Promise((resolve) => setImmediate(resolve));

function mountConversation(initialAi) {
  const doc = D.makeDoc();
  const api = D.fakeApi();
  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  P.PAGES.conversation({ doc, win, chrome, api, now: () => 1000 });
  api.commands.length = 0;
  api.push(initialAi);
  return { doc, api, root: doc.app };
}

test('agent takeover bar lets user pause, manually operate, resume AI, or dismiss cleanly', async () => {
  const runningAi = D.sampleAi({
    agent: {
      available: true,
      enabled: true,
      mode: 'act',
      running: true,
      run_id: RUN,
      status: '페이지 클릭 진행 중',
      tools: [],
      approval: null,
    },
  });
  const { api, root } = mountConversation(runningAi);

  const bar = D.one(root, 'agent-takeover-bar');
  const textEl = D.one(root, 'agent-takeover-text');
  const pauseBtn = D.one(root, 'agent-takeover-pause');
  const resumeBtn = D.one(root, 'agent-takeover-resume');
  const dismissBtn = D.one(root, 'agent-takeover-dismiss');

  assert.equal(bar.hidden, false);
  assert.equal(bar.getAttribute('data-state'), 'running');
  assert.equal(pauseBtn.hidden, false);
  assert.equal(resumeBtn.hidden, true);
  assert.equal(dismissBtn.hidden, true);
  assert.match(textEl.textContent, /직접 제어/);

  // Clicking pause enters takeover mode & sends ai_cancel
  await pauseBtn.click();
  await flush();
  assert.equal(api.commands.some((c) => c.type === 'ai_cancel'), true);
  assert.equal(bar.hidden, false);
  assert.equal(bar.getAttribute('data-state'), 'takeover');
  assert.equal(pauseBtn.hidden, true);
  assert.equal(resumeBtn.hidden, false);
  assert.equal(resumeBtn.disabled, true, 'resume disabled while host still reports running');

  // Host stops running -> resume becomes enabled
  api.push(
    D.sampleAi({
      running: false,
      agent: {
        available: true,
        enabled: true,
        mode: 'act',
        running: false,
        run_id: null,
        status: '',
        tools: [],
        approval: null,
      },
    }),
    2
  );
  assert.equal(resumeBtn.disabled, false);

  await resumeBtn.click();
  await flush();
  const resumedCmd = api.commands.find((c) => c.type === 'ai_send');
  assert.ok(resumedCmd);
  assert.match(resumedCmd.prompt, /직접 조작을 마쳤습니다/);
  assert.equal(bar.hidden, true);

  // Start another run, pause into takeover, then dismiss without sending prompt
  api.commands.length = 0;
  api.push(runningAi, 3);
  await pauseBtn.click();
  await flush();
  api.push(D.sampleAi({ running: false, agent: { available: true, enabled: true, mode: 'act', running: false, run_id: null, status: '', tools: [], approval: null } }), 4);
  assert.equal(dismissBtn.hidden, false);
  await dismissBtn.click();
  assert.equal(bar.hidden, true);
  assert.equal(api.commands.some((c) => c.type === 'ai_send'), false);
});
