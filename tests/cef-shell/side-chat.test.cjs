'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const { PAGES } = require('../../cef-host/extension/pages.js');

const flush = async () => { for (let i = 0; i < 6; i += 1) await new Promise(setImmediate); };
const summary = (id, extra = {}) => ({ id, status: 'idle', last_row_id: 0, transcript_revision: 0, subagents: [], queued: [], todos: [], ...extra });
const model = { provider: 'openai-codex', model: 'gpt-x' };
const conv = (id, title, extra = {}) => ({ id, title, ...model, runtime: 'v1', ...extra });
function host(active, extra = {}) {
  const ai = D.sampleAi({ messages: [], agent_settings: { default_permission_mode: 'guard' } });
  ai.workspace.active_id = active;
  ai.workspace.conversations = [conv('p1', '부모'), conv('p2', '다른 대화'), conv('s1', '곁질문', { side_chat_parent_id: 'p1' })];
  return { ...ai, ...model, session: summary(active, extra) };
}

for (const page of ['sidepanel', 'minichat']) {
  test(`${page}: a late accepted send clears only the legacy conversation it was sent from`, async () => {
    const doc = D.makeDoc();
    let finish;
    const api = D.fakeApi((cmd) => cmd.type === 'ai_send'
      ? new Promise((resolve) => { finish = resolve; })
      : { ok: true });
    PAGES[page]({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
    const prompt = D.one(doc.app, 'prompt');
    const ai = D.sampleAi();
    api.push(ai);
    prompt.value = '첫 대화에서 보낸 본문';
    await prompt.fire('input');
    await D.one(doc.app, 'composer').fire('submit');
    api.push(D.sampleAi({ workspace: { ...ai.workspace, active_id: 'c2' } }));
    prompt.value = '둘째 대화 초안\n그대로 유지';
    await prompt.fire('input');
    finish({ ok: true });
    await flush();
    assert.equal(prompt.value, '둘째 대화 초안\n그대로 유지');
    api.push(ai);
    assert.equal(prompt.value, '');
    assert.equal(api.commands.filter(({ type }) => type === 'ai_send').length, 1);
  });
}

for (const opened of ['s1', null]) {
  test(`side panel: newer text and files stay after a pending ${opened ? 'existing' : 'first'} side chat send`, async () => {
    const doc = D.makeDoc();
    let finishSend;
    let finishUpload;
    const api = D.fakeApi((cmd) => {
      if (cmd.type === 'ai_side_chat_state') {
        return { ok: true, ...model, side_chats: [{ id: 's1', title: '곁질문' }], session: cmd.conversation_id ? summary(cmd.conversation_id) : null };
      }
      if (cmd.type === 'ai_session_rows') return { ok: true, rows: [], more: false };
      if (cmd.type === 'ai_side_chat_send') return new Promise((resolve) => { finishSend = resolve; });
      return { ok: true };
    });
    let uploadCount = 0;
    api.upload = async (_file, name) => {
      uploadCount += 1;
      const uploaded = { ok: true, attachment: { id: `f${uploadCount}`, name, size: 30, kind: 'text' } };
      return uploadCount === 3 ? new Promise((resolve) => { finishUpload = () => resolve(uploaded); }) : uploaded;
    };
    const { ctrl } = PAGES.sidepanel({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
    api.push(host('p1'));
    await flush();
    ctrl.open(opened);
    await flush();
    const one = (role) => D.one(doc.app, role);
    const prompt = one('prompt');
    const pick = async (name) => {
      const button = one('attach-file-input');
      button.files = [{ name, size: 30, type: 'text/plain' }];
      await button.fire('change');
      await flush();
    };
    await pick('before.txt');
    prompt.value = '전송한 본문';
    await prompt.fire('input');
    await one('composer').fire('submit');
    prompt.value = '응답을 기다리며 새로 쓴 글\n둘째 줄';
    await prompt.fire('input');
    await pick('after-ready.txt');
    await pick('after-pending.txt');
    finishSend({ ok: true, ...model, conversation_id: 's1', queued: false });
    await flush();
    assert.equal(ctrl.snapshot().ai.workspace.active_id, 's1');
    assert.deepEqual(D.byRole(doc.app, 'attach-label').map(D.text), ['after-ready.txt', 'after-pending.txt']);
    assert.equal(prompt.value, '응답을 기다리며 새로 쓴 글\n둘째 줄');
    finishUpload();
    await flush();
    assert.deepEqual(D.byRole(doc.app, 'attach-chip').map((chip) => chip.getAttribute('data-status')), ['ready', 'ready']);
    const sent = api.commands.find(({ type }) => type === 'ai_side_chat_send');
    assert.equal(sent.conversation_id, opened || undefined);
    assert.deepEqual(sent.attachments, [{ type: 'file', id: 'f1' }]);
    if (!opened) {
      ctrl.open(null);
      await flush();
      assert.equal(prompt.value, '');
      assert.equal(D.byRole(doc.app, 'attach-chip').length, 0);
    }
  });
}

test('panel draft, send, approval, stop and reopen all use the pinned side conversation', async () => {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  let saved = false;
  let sideSession = null;
  let finishOldLookup;
  let delayOldLookup = false;
  const row = { id: 10, role: 'assistant', timestamp: 4000, stopReason: 'stop', content: [{ type: 'text', phase: 'final_answer', text: '곁대화 답변' }] };
  const api = D.fakeApi((cmd) => {
    switch (cmd.type) {
      case 'ai_side_chat_state': {
        const reply = { ok: true, ...model, side_chats: saved ? [{ id: 's1', title: '곁질문' }] : [], session: cmd.conversation_id === 's1' ? sideSession : cmd.conversation_id ? summary(cmd.conversation_id) : null };
        if (!cmd.conversation_id && delayOldLookup) return new Promise((resolve) => { finishOldLookup = () => resolve(reply); });
        return reply;
      }
      case 'ai_side_chat_send':
        saved = true;
        sideSession = summary('s1', { status: 'running', last_row_id: 10 });
        return { ok: true, ...model, conversation_id: 's1', queued: false };
      case 'ai_session_queue_remove':
        sideSession = { ...sideSession, queued: [] };
        return { ok: true };
      case 'ai_session_rows':
        return { ok: true, rows: cmd.conversation_id === 's1' && !cmd.after ? [row] : [], more: false };
      default:
        return { ok: true };
    }
  });
  PAGES.sidepanel({ doc, win, chrome: D.fakeChrome(), api });
  const one = (role) => D.one(doc.app, role);
  const push = async (id) => { api.push(host(id)); await flush(); };
  await push('p1');
  await one('switcher').click();
  assert.deepEqual(D.byRole(doc.app, 'switcher-option').map(D.text), ['부모', '다른 대화']);
  await one('switcher').click();
  const enterDraft = async () => { await one('side-chat-menu-button').click(); await one('side-chat-new').click(); await flush(); };
  await enterDraft();
  assert.equal(one('side-chat-title').textContent, '곁대화');
  assert.equal(api.commands.some((cmd) => cmd.type === 'ai_side_chat_send'), false);
  const input = one('prompt');
  input.value = '스냅샷에서 무엇을 확인했어?';
  await input.fire('input');
  await one('side-chat-back').click();
  await push('p2');
  assert.equal(D.text(one('switcher')), '부모');
  await enterDraft();
  assert.equal(input.value, '스냅샷에서 무엇을 확인했어?');
  await one('composer').fire('submit');
  await flush();
  assert.deepEqual(api.commands.find((cmd) => cmd.type === 'ai_side_chat_send'), {
    type: 'ai_side_chat_send', parent_id: 'p1', prompt: '스냅샷에서 무엇을 확인했어?',
  });
  assert.equal(one('side-chat-title').textContent, '곁질문');
  assert.match(D.text(doc.app), /곁대화 답변/);
  assert.equal(one('send').getAttribute('data-mode'), 'stop');
  await one('composer').fire('submit');
  await flush();
  assert.deepEqual(api.commands.find((cmd) => cmd.type === 'ai_side_chat_stop'), { type: 'ai_side_chat_stop', parent_id: 'p1', conversation_id: 's1' });

  sideSession = summary('s1', { status: 'running', last_row_id: 10, queued: [{ timestamp: 42, text: '곁대화의 다음 질문' }] });
  await push('p2');
  await one('queued-remove').click();
  await flush();
  assert.deepEqual(api.commands.find((cmd) => cmd.type === 'ai_session_queue_remove'), {
    type: 'ai_session_queue_remove', conversation_id: 's1', timestamp: 42,
  });

  sideSession = summary('s1', { last_row_id: 10, status: 'suspended', suspension: { id: 'ask1', kind: 'approval', request: { type: 'file', op: 'write', path: 'memo.txt' } } });
  await push('p2');
  await D.byRole(one('approval-card'), 'approval-option')[1].click();
  await flush();
  assert.deepEqual(api.commands.find((cmd) => cmd.type === 'ai_session_resolve'), {
    type: 'ai_session_resolve', conversation_id: 's1', suspension_id: 'ask1', response: { verdict: 'deny', always: false },
  });
  sideSession = summary('s1', { last_row_id: 10 });
  await push('p2');
  assert.equal(D.byRole(doc.app, 'session-branch').length, 0);
  await one('side-chat-back').click();
  await flush();
  assert.equal(D.text(one('switcher')), '부모');
  delayOldLookup = true;
  await enterDraft();
  assert.equal(typeof finishOldLookup, 'function');
  await one('side-chat-back').click();
  await flush();
  await one('side-chat-menu-button').click();
  await one('side-chat-reopen').click();
  await flush();
  finishOldLookup();
  await flush();
  assert.equal(one('side-chat-title').textContent, '곁질문');
  assert.match(D.text(doc.app), /곁대화 답변/);
  assert.equal(api.commands.some((cmd) => ['ai_send', 'ai_select', 'ai_select_conversation', 'ai_cancel'].includes(cmd.type)), false);
});

test('side panel stays dedicated to AI chat without duplicate Tabs/Compare switchers', () => {
  const doc = D.makeDoc();
  PAGES.sidepanel({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api: D.fakeApi() });
  assert.equal(D.byRole(doc.app, 'panel-switch').length, 0);
  assert.equal(D.byRole(doc.app, 'panel-view-tabs').length, 0);
  assert.equal(D.byRole(doc.app, 'panel-view-compare').length, 0);
  assert.equal(D.byRole(doc.app, 'browser-tabs').length, 0);
  assert.ok(D.one(doc.app, 'panel-head'));
  assert.ok(D.one(doc.app, 'panel-chat'));
  assert.ok(D.one(doc.app, 'prompt'));
});

test('bound panel reads only the account skills and its parent project skills (ai_skills_list)', async () => {
  const { createPanelController } = require('../../cef-host/extension/side-chat.js');
  const sent = [];
  const ai = host('p1');
  ai.workspace.conversations[0] = conv('p1', '부모', { project_id: 'proj-a' });
  const base = {
    snapshot: () => ({ loaded: true, ai }),
    query: async (cmd) => { sent.push(cmd); return cmd.type === 'ai_side_chat_state' ? { ok: true, ...model, side_chats: [], session: summary('p1') } : { ok: true, skills: [] }; },
    send: async (cmd) => { sent.push(cmd); return { ok: true }; },
    onChange: () => () => {}, upload: () => {},
  };
  const ctrl = createPanelController(base);
  assert.equal(ctrl.query({ type: 'ai_skills_list' }) instanceof Promise, true, 'unbound: passes through');
  await ctrl.query({ type: 'ai_select_conversation', id: 'p1' });
  await flush();
  sent.length = 0;
  assert.deepEqual(await ctrl.query({ type: 'ai_skills_list' }), { ok: true, skills: [] });
  assert.deepEqual(await ctrl.query({ type: 'ai_skills_list', project_id: 'proj-a' }), { ok: true, skills: [] });
  assert.deepEqual(sent, [{ type: 'ai_skills_list' }, { type: 'ai_skills_list', project_id: 'proj-a' }]);
  sent.length = 0;
  assert.equal((await ctrl.query({ type: 'ai_skills_list', project_id: 'proj-b' })).ok, false);
  assert.equal((await ctrl.query({ type: 'ai_skills_list', project_id: '' })).ok, false);
  assert.equal((await ctrl.send({ type: 'ai_skills_list', project_id: 'proj-b' })).ok, false);
  assert.deepEqual(sent, [], 'nothing of another project reaches the core');
  assert.equal((await ctrl.query({ type: 'ai_skill_set', name: 'x' })).ok, false, 'other skill commands stay closed');
});
