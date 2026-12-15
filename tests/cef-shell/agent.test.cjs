'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));

const RUN = '11111111-1111-4111-8111-111111111111';
const CALL = '22222222-2222-4222-8222-222222222222';
const APPR = '33333333-3333-4333-8333-333333333333';

function agent(over = {}) {
  return { available: true, enabled: true, mode: 'navigate', running: false, run_id: null, status: '', tools: [], approval: null, ...over };
}
function approval(over = {}) {
  return {
    run_id: RUN, call_id: CALL, approval_id: APPR, tool: 'navigate',
    current_url: 'https://now.example/page', destination_url: 'https://dest.example:8443/a?b=1#c',
    target_title: '지금 보는 탭', expires_in_ms: 118000, ...over,
  };
}
const running = (over = {}) => agent({ running: true, run_id: RUN, approval: approval(), ...over });

function mount(name, { reply, ai = D.sampleAi({ agent: agent({ enabled: false }) }), storage, draftReply } = {}) {
  const doc = D.makeDoc();
  const api = D.fakeApi(reply);
  const chrome = D.fakeChrome();
  const win = D.fakeWin();
  if (storage) win.localStorage = storage;
  if (draftReply) {
    win.crypto = require('node:crypto').webcrypto;
    chrome.storage = { session: {} };
    chrome.runtime.sendMessage = async (message) => { chrome.log.messages.push(message); return draftReply(message); };
  }
  const clock = { t: 1000 };
  const page = P.PAGES[name]({ doc, win, chrome, api, now: () => clock.t });
  api.commands.length = 0;
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, clock, root: doc.app };
}
function memoryStorage(initial = {}) {
  const data = { ...initial };
  return { data, getItem: (k) => (k in data ? data[k] : null), setItem: (k, v) => { data[k] = String(v); }, removeItem: (k) => { delete data[k]; } };
}
const withAgent = (a, over = {}) => D.sampleAi({ agent: a, ...over });
const flush = () => new Promise((resolve) => setImmediate(resolve));

// ---- state ------------------------------------------------------------------------------

test('normalizeAgent keeps only well-formed approvals for the running run', () => {
  assert.equal(V.normalizeAgent(undefined).available, false);
  assert.equal(V.normalizeAgent(running()).approval.origin, 'https://dest.example:8443');
  assert.equal(V.normalizeAgent(agent({ approval: approval() })).approval, null, 'not running');
  assert.equal(V.normalizeAgent(running({ approval: approval({ run_id: CALL }) })).approval, null, 'other run');
  assert.equal(V.normalizeAgent(running({ approval: approval({ destination_url: 'javascript:alert(1)' }) })).approval, null);
  assert.equal(V.normalizeAgent(running({ approval: approval({ destination_url: 'https://u:p@x.example/' }) })).approval, null);
  assert.equal(V.normalizeAgent(running({ approval: approval({ tool: 'click' }) })).approval, null);
  assert.equal(V.normalizeAgent(running({ approval: approval({ current_url: '' }) })).approval, null, 'navigate needs a current url');
  const open = V.normalizeAgent(running({ approval: approval({ tool: 'open_tab', current_url: null, target_title: null }) })).approval;
  assert.equal(open.current_url, '');
  assert.equal(V.normalizeAgent(running({ approval: approval({ expires_in_ms: -1 }) })).approval, null);
  const tools = V.normalizeAgent(agent({ tools: [{ name: 'inspect_tab', status: 'ok' }, { name: 'rm', status: 'ok' }, { name: 'navigate', status: 'weird' }] })).tools;
  assert.deepEqual(tools, [{ name: 'inspect_tab', status: 'ok' }]);
  assert.deepEqual(V.normalizeAi({ context: 3 }).context, []);
  assert.equal(V.normalizeAi({ context: { url: 'https://a.example', text: 'x' } }).context[0].title, '현재 페이지');
});

// ---- mode picker ------------------------------------------------------------------------

test('mode picker sends ai_agent_mode for off / read / navigate / act', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(agent({ enabled: false })) });
  const select = D.one(root, 'agent-mode');
  assert.deepEqual(select.children.map((o) => o.textContent), ['도구 끔', '읽기', '탭 작업', '페이지 조작']);
  assert.equal(select.value, 'off');
  assert.equal(select.disabled, false);

  select.value = 'read';
  await select.fire('change');
  assert.deepEqual(api.commands, [{ type: 'ai_agent_mode', enabled: true, mode: 'read' }]);
  api.push(withAgent(agent({ enabled: true, mode: 'read' })), 2);
  assert.equal(select.value, 'read');

  api.commands.length = 0;
  select.value = 'navigate';
  await select.fire('change');
  assert.deepEqual(api.commands, [{ type: 'ai_agent_mode', enabled: true, mode: 'navigate' }]);
  api.push(withAgent(agent({ enabled: true, mode: 'navigate' })), 3);

  api.commands.length = 0;
  select.value = 'act';
  await select.fire('change');
  assert.deepEqual(api.commands, [{ type: 'ai_agent_mode', enabled: true, mode: 'act' }]);
  api.push(withAgent(agent({ enabled: true, mode: 'act' })), 4);
  assert.equal(select.value, 'act');

  api.commands.length = 0;
  select.value = 'off';
  await select.fire('change');
  assert.deepEqual(api.commands, [{ type: 'ai_agent_mode', enabled: false, mode: 'read' }]);
});

test('mode picker keeps the chosen value until the state catches up and reverts on failure', async () => {
  const { root, api } = mount('sidepanel', { ai: withAgent(agent({ enabled: false })), reply: (c) => (c.type === 'ai_agent_mode' ? { ok: false, error: '바꿀 수 없습니다.' } : { ok: true, revision: 1 }) });
  const select = D.one(root, 'agent-mode');
  select.value = 'read';
  await select.fire('change');
  assert.equal(select.value, 'off', 'failed change is reverted');
  assert.match(D.one(root, 'error').textContent, /바꿀 수 없습니다/);
  assert.equal(api.commands.length, 1);
});

test('available:false disables the picker with a reason and hides tool use', () => {
  for (const name of ['conversation', 'sidepanel']) {
    const { root } = mount(name, { ai: withAgent({ available: false }) });
    assert.equal(D.one(root, 'agent-mode').disabled, true);
    assert.match(D.one(root, 'agent-hint').textContent, /사용할 수 없습니다/);
    assert.equal(D.one(root, 'approval').hidden, true);
  }
  const ai = withAgent(agent({ enabled: false })); ai.providers[0].connected = false;
  const { root } = mount('conversation', { ai });
  assert.equal(D.one(root, 'agent-mode').disabled, true);
  assert.match(D.one(root, 'agent-hint').textContent, /계정을 연결/);
});

test('the mode cannot be changed while a run is active', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running()) });
  const select = D.one(root, 'agent-mode');
  assert.equal(select.disabled, true);
  assert.match(D.one(root, 'agent-hint').textContent, /끝난 뒤/);
  select.value = 'read';
  await select.fire('change');
  assert.deepEqual(api.commands, []);
  assert.equal(select.value, 'navigate');
  // a plain chat run locks it too
  const chat = mount('conversation', { ai: D.sampleAi({ running: true, agent: agent({ enabled: false }) }) });
  assert.equal(D.one(chat.root, 'agent-mode').disabled, true);
});

// ---- status, tools, composer -------------------------------------------------------------

test('running status text, tool list and composer labels', () => {
  const ai = withAgent(running({ status: '탭 내용을 읽는 중', approval: null, tools: [
    { name: 'list_tabs', status: 'ok' }, { name: 'inspect_tab', status: 'running' },
    { name: 'open_tab', status: 'denied' }, { name: 'navigate', status: 'error' },
  ] }));
  const { root } = mount('conversation', { ai });
  assert.equal(D.one(root, 'agent-status').textContent, '탭 내용을 읽는 중');
  assert.deepEqual(D.byRole(root, 'agent-tool').map((li) => li.textContent), [
    '선택된 탭 확인 · 완료', '페이지 내용 읽기 · 진행 중', '새 백그라운드 탭 열기 · 거절됨', '기존 탭 이동 · 실패',
  ]);
  assert.equal(D.one(root, 'approval').hidden, true);
  assert.equal(D.one(root, 'cancel').hidden, false);
  assert.equal(D.one(root, 'cancel').textContent, '탭 작업 중지');
  assert.equal(D.text(D.one(root, 'send')), '대기열에 추가');
  assert.equal(D.one(root, 'prompt').disabled, false);

  const idle = mount('conversation', { ai: withAgent(agent({ enabled: true, mode: 'read' })) });
  assert.equal(D.text(D.one(idle.root, 'send')), '조사 시작');
  const none = mount('conversation');
  assert.equal(D.text(D.one(none.root, 'send')), '보내기');
  assert.equal(D.one(none.root, 'agent-status').hidden, true);
  assert.equal(D.one(none.root, 'agent-tools').hidden, true);
});

// ---- approval card -----------------------------------------------------------------------

test('approval card for navigate shows title, current address, destination and origin as text', () => {
  const { root } = mount('conversation', { ai: withAgent(running()) });
  const card = D.one(root, 'approval');
  assert.equal(card.hidden, false);
  assert.equal(D.one(root, 'approval-tool').textContent, '기존 탭 이동');
  assert.equal(D.one(root, 'approval-title').textContent, '지금 보는 탭');
  assert.equal(D.one(root, 'approval-current').textContent, 'https://now.example/page');
  assert.equal(D.one(root, 'approval-destination').textContent, 'https://dest.example:8443/a?b=1#c');
  assert.equal(D.one(root, 'approval-origin').textContent, 'https://dest.example:8443');
  assert.equal(D.one(root, 'approval-target').hidden, false);
  assert.match(D.one(root, 'approval-redirect').textContent, /리디렉션에 따라 최종 주소가 달라질 수 있습니다/);
  assert.match(D.one(root, 'approval-expiry').textContent, /^118초 남음/);
  assert.equal(D.one(root, 'approval-allow').textContent, '한 번 허용');
  assert.equal(D.one(root, 'approval-deny').textContent, '거절');
  assert.equal(D.one(root, 'approval-allow').disabled, false);
  assert.equal(D.byRole(card, 'approval-destination')[0].attributes.dir, 'ltr');
});

test('approval card for open_tab is a new background tab without current address', () => {
  const ai = withAgent(running({ approval: approval({ tool: 'open_tab', current_url: null, target_title: null }) }));
  const { root } = mount('sidepanel', { ai });
  assert.equal(D.one(root, 'approval-tool').textContent, '새 백그라운드 탭 열기');
  assert.equal(D.one(root, 'approval-target').hidden, true);
  assert.equal(D.byRole(root, 'approval').length, 1);
});

test('hostile titles and addresses never become markup', () => {
  const evil = '<img src=x onerror=alert(1)>';
  const ai = withAgent(running({ approval: approval({ target_title: evil, current_url: `https://x.example/?q=${evil}` }), status: evil }), {
    context: [{ kind: 'page', title: evil, url: 'https://c.example/', text: evil, truncated: false }],
  });
  for (const name of ['conversation', 'sidepanel']) {
    const { root } = mount(name, { ai });
    assert.ok(!D.tags(root).includes('IMG'));
    assert.equal(D.one(root, 'approval-title').textContent, evil);
    assert.ok(D.one(root, 'approval-current').textContent.includes(evil));
    assert.equal(D.one(root, 'context-title').textContent, evil);
    assert.equal(D.one(root, 'context-text').textContent, evil);
    assert.equal(D.one(root, 'agent-status').textContent, evil);
  }
  // a destination that is not a plain http(s) address never produces a card
  const bad = mount('conversation', { ai: withAgent(running({ approval: approval({ destination_url: 'file:///C:/secret' }) })) });
  assert.equal(D.one(bad.root, 'approval').hidden, true);
});

test('allow sends one ai_agent_approval, locks both buttons and never resends the same id', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running()) });
  const allow = D.one(root, 'approval-allow'); const deny = D.one(root, 'approval-deny');
  await allow.click();
  assert.deepEqual(api.commands, [{ type: 'ai_agent_approval', run_id: RUN, call_id: CALL, approval_id: APPR, allow: true }]);
  assert.equal(allow.disabled, true); assert.equal(deny.disabled, true);
  assert.match(D.one(root, 'approval-pending').textContent, /기록하는 중/);
  await allow.click(); await deny.click();
  assert.equal(api.commands.length, 1);
  // a later state with the same approval (countdown tick) stays locked
  api.push(withAgent(running({ approval: approval({ expires_in_ms: 100000 }) })), 5);
  assert.equal(allow.disabled, true);
  await deny.click();
  assert.equal(api.commands.length, 1);
});

test('deny sends allow:false', async () => {
  const { root, api } = mount('sidepanel', { ai: withAgent(running()) });
  await D.one(root, 'approval-deny').click();
  assert.deepEqual(api.commands, [{ type: 'ai_agent_approval', run_id: RUN, call_id: CALL, approval_id: APPR, allow: false }]);
});

test('a failed decision is not retried by the page and tells the user it will expire', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running()), reply: () => ({ ok: false, error: '승인 대기 중인 요청이 없습니다.' }) });
  await D.one(root, 'approval-allow').click();
  assert.equal(api.commands.length, 1);
  assert.match(D.one(root, 'approval-pending').textContent, /자동으로 거절/);
  assert.equal(D.one(root, 'approval-allow').disabled, true);
  await D.one(root, 'approval-allow').click();
  assert.equal(api.commands.length, 1);
});

test('a new approval id gets fresh buttons; a finished one never comes back', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running()) });
  await D.one(root, 'approval-allow').click();
  const NEXT = '44444444-4444-4444-8444-444444444444';
  api.push(withAgent(running({ approval: null })), 2);
  assert.equal(D.one(root, 'approval').hidden, true);
  api.push(withAgent(running({ approval: approval({ call_id: NEXT, approval_id: NEXT }) })), 3);
  assert.equal(D.one(root, 'approval').hidden, false);
  assert.equal(D.one(root, 'approval-allow').disabled, false);
  await D.one(root, 'approval-deny').click();
  assert.equal(api.commands.at(-1).approval_id, NEXT);
  assert.equal(api.commands.length, 2);
  // the earlier approval re-appearing (stale state) is ignored
  api.push(withAgent(running({ approval: approval() })), 4);
  assert.equal(D.one(root, 'approval').hidden, true);
});

test('the card disappears when the run ends or the mode view says not running', () => {
  const { root, api } = mount('conversation', { ai: withAgent(running()) });
  api.push(withAgent(agent({ approval: approval() })), 2); // not running: approval is dropped
  assert.equal(D.one(root, 'approval').hidden, true);
});

// ---- countdown ---------------------------------------------------------------------------

test('countdown shrinks smoothly between host updates and never goes back up', () => {
  const { root, api, win, clock } = mount('conversation', { ai: withAgent(running({ approval: approval({ expires_in_ms: 5000 }) })) });
  const expiry = D.one(root, 'approval-expiry');
  assert.match(expiry.textContent, /^5초 남음/);
  assert.equal(win.timers.length > 0, true, 'a tick is scheduled');
  clock.t += 2100; win.runTimers();
  assert.match(expiry.textContent, /^3초 남음/);
  clock.t += 600; win.runTimers();
  assert.match(expiry.textContent, /^3초 남음|^2초 남음/);
  // host reading that is slightly higher than the local count does not raise the display
  api.push(withAgent(running({ approval: approval({ expires_in_ms: 2800 }) })), 2);
  assert.match(expiry.textContent, /^[23]초 남음/);
  api.push(withAgent(running({ approval: approval({ expires_in_ms: 1000 }) })), 3);
  assert.match(expiry.textContent, /^1초 남음/);
});

test('at zero both buttons are disabled and nothing can be sent', async () => {
  const { root, api, win, clock } = mount('conversation', { ai: withAgent(running({ approval: approval({ expires_in_ms: 1500 }) })) });
  assert.equal(D.one(root, 'approval-allow').disabled, false);
  clock.t += 1600; win.runTimers();
  assert.match(D.one(root, 'approval-expiry').textContent, /시간이 지났습니다/);
  assert.equal(D.one(root, 'approval-allow').disabled, true);
  assert.equal(D.one(root, 'approval-deny').disabled, true);
  await D.one(root, 'approval-allow').click();
  assert.deepEqual(api.commands, []);
  const zero = mount('sidepanel', { ai: withAgent(running({ approval: approval({ expires_in_ms: 0 }) })) });
  assert.equal(D.one(zero.root, 'approval-allow').disabled, true);
});

// ---- page context ------------------------------------------------------------------------

test('read page, page card with truncation, and clear', async () => {
  const { root, api } = mount('conversation', { ai: D.sampleAi({ agent: agent({ enabled: false }) }) });
  assert.equal(D.one(root, 'context-card').hidden, true);
  await D.one(root, 'read-page').click();
  assert.deepEqual(api.commands, [{ type: 'ai_read_page' }]);
  api.push(D.sampleAi({ agent: agent({ enabled: false }), context: [{ kind: 'page', title: '문서', url: 'https://doc.example/a', text: '본문', truncated: true }] }), 2);
  assert.equal(D.one(root, 'context-card').hidden, false);
  assert.equal(D.one(root, 'context-title').textContent, '문서');
  assert.equal(D.one(root, 'context-host').textContent, 'doc.example');
  assert.equal(D.one(root, 'context-truncated').hidden, false);
  api.commands.length = 0;
  await D.one(root, 'clear-context').click();
  assert.deepEqual(api.commands, [{ type: 'ai_clear_context' }]);
  api.push(D.sampleAi({ agent: agent({ enabled: false }), context: [{ kind: 'page', title: '문서', url: 'https://doc.example/a', text: '본문', truncated: false }] }), 3);
  assert.equal(D.one(root, 'context-truncated').hidden, true);
});

test('with tool use on, page reading and clearing are disabled (no mixing)', async () => {
  const ai = withAgent(agent({ enabled: true, mode: 'read' }), { context: [{ kind: 'page', title: 't', url: 'https://a.example', text: 'x', truncated: false }] });
  const { root, api } = mount('sidepanel', { ai });
  assert.equal(D.one(root, 'read-page').disabled, true);
  assert.equal(D.one(root, 'clear-context').disabled, true);
  assert.equal(D.one(root, 'read-hint').hidden, false);
  await D.one(root, 'read-page').click();
  await D.one(root, 'clear-context').click();
  assert.deepEqual(api.commands, []);
  const idle = mount('sidepanel', { ai: D.sampleAi({ running: true, agent: agent({ enabled: false }) }) });
  assert.equal(D.one(idle.root, 'read-page').disabled, true);
});

// ---- new tab Ask -------------------------------------------------------------------------

test('new tab Ask with tool use on hands over a draft and does not send', async () => {
  const storage = memoryStorage({ [P.DRAFT_KEY]: '구형 공용 초안' });
  const { root, api, chrome } = mount('newtab', {
    ai: withAgent(agent({ enabled: true, mode: 'navigate' })), storage,
    reply: () => ({ ok: true, conversation_id: 'created' }), draftReply: () => ({ ok: true }),
  });
  await D.one(root, 'mode-ask').click();
  assert.equal(D.one(root, 'ask-draft-hint').hidden, false);
  D.one(root, 'start-input').value = '  이 사이트 조사해 줘  ';
  await D.one(root, 'start-form').fire('submit');
  assert.deepEqual(api.commands, [{ type: 'ai_new_conversation', project_id: null, return_conversation_id: true }]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  assert.equal(P.DRAFT_KEY in storage.data, false);
  assert.deepEqual(chrome.log.messages.map(({ type, action, owner, text }) => ({ type, action, owner, text })), [
    { type: 'naru:conversation-drafts', action: 'stage', owner: 'created', text: '이 사이트 조사해 줘' },
  ]);
});

test('new tab Ask sends normally when tool use is off, and a failed conversation leaves no draft', async () => {
  const storage = memoryStorage();
  const off = mount('newtab', { ai: withAgent(agent({ enabled: false })), storage, reply: () => ({ ok: true, conversation_id: 'created' }) });
  await D.one(off.root, 'mode-ask').click();
  assert.equal(D.one(off.root, 'ask-draft-hint').hidden, true);
  D.one(off.root, 'start-input').value = '질문';
  await D.one(off.root, 'start-form').fire('submit');
  assert.equal(off.api.commands.at(-1).type, 'ai_send');
  assert.deepEqual(storage.data, {});

  const failing = mount('newtab', { ai: withAgent(agent({ enabled: true })), storage, reply: () => ({ ok: false, error: '실패' }), draftReply: () => ({ ok: true }) });
  await D.one(failing.root, 'mode-ask').click();
  D.one(failing.root, 'start-input').value = '질문';
  await D.one(failing.root, 'start-form').fire('submit');
  assert.deepEqual(storage.data, {});
  assert.deepEqual(failing.chrome.log.messages, []);
  assert.deepEqual(failing.chrome.log.updated, []);
  assert.equal(D.one(failing.root, 'start-input').value, '질문');
});

test('new tab Ask leaves the question in place if the exact destination or session save is unavailable', async () => {
  for (const conversation_id of [undefined, 'created']) {
    const { root, api, chrome } = mount('newtab', {
      ai: withAgent(agent({ enabled: true })),
      reply: () => ({ ok: true, conversation_id }),
      draftReply: () => ({ ok: false, storageFailed: true }),
    });
    await D.one(root, 'mode-ask').click();
    D.one(root, 'start-input').value = '아직 보낼 수 없는 글';
    await D.one(root, 'start-form').fire('submit');
    assert.equal(D.one(root, 'start-input').value, '아직 보낼 수 없는 글');
    assert.match(D.one(root, 'start-message').textContent, /초안을 대화 화면으로 넘기지 못했습니다/);
    assert.deepEqual(chrome.log.updated, []);
    assert.equal(chrome.log.messages.length, conversation_id ? 1 : 0);
    assert.deepEqual(api.commands.map(({ type }) => type), ['ai_new_conversation']);
  }
});

// ---- page actions (click / fill / scroll) ------------------------------------------------

const act = (tool, action, over = {}) => approval({ tool, destination_url: null, target_title: null, action, ...over });
const clickAppr = (over = {}) => act('click', { target_role: 'button', target_name: '검색', text: null, direction: null, pixels: null }, over);
const fillAppr = (text = 'rust cef', over = {}) => act('fill', { target_role: 'textbox', target_name: '검색어', text, direction: null, pixels: null }, over);
const scrollAppr = (direction = 'down', pixels = 600, over = {}) => act('scroll', { target_role: null, target_name: null, text: null, direction, pixels }, over);
const shownCard = (ap, name = 'conversation') => mount(name, { ai: withAgent(running({ mode: 'act', approval: ap })) }).root;
const NEXT = '44444444-4444-4444-8444-444444444444';
const rowHidden = (root, role) => D.one(root, role).parent.hidden;

test('act mode is reflected from state and relabels the composer', () => {
  assert.equal(V.normalizeAgent(agent({ mode: 'act' })).mode, 'act');
  assert.equal(V.normalizeAgent(agent({ mode: 'bogus' })).mode, 'read');
  const idle = mount('conversation', { ai: withAgent(agent({ enabled: true, mode: 'act' })) });
  assert.equal(D.one(idle.root, 'agent-mode').value, 'act');
  assert.equal(D.text(D.one(idle.root, 'send')), '페이지 조작 시작');
  const busy = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: null })) });
  assert.equal(D.one(busy.root, 'cancel').textContent, '페이지 조작 중지');
});

test('tool list shows click / fill / scroll labels', () => {
  const ai = withAgent(running({ approval: null, tools: [
    { name: 'click', status: 'ok' }, { name: 'fill', status: 'denied' }, { name: 'scroll', status: 'error' },
  ] }));
  const { root } = mount('conversation', { ai });
  assert.deepEqual(D.byRole(root, 'agent-tool').map((li) => li.textContent), ['클릭 · 완료', '입력 · 거절됨', '스크롤 · 실패']);
});

for (const name of ['conversation', 'sidepanel']) {
  test(`click approval card shows role, name, current address and notice (${name})`, () => {
    const root = shownCard(clickAppr(), name);
    assert.equal(D.one(root, 'approval').hidden, false);
    assert.equal(D.one(root, 'approval-tool').textContent, '클릭');
    assert.equal(D.one(root, 'approval-role').textContent, 'button');
    assert.equal(D.one(root, 'approval-name').textContent, '검색');
    assert.equal(D.one(root, 'approval-current').textContent, 'https://now.example/page');
    assert.equal(D.one(root, 'approval-notice').textContent, '클릭하면 페이지가 바뀌거나 양식이 제출될 수 있습니다.');
    assert.equal(rowHidden(root, 'approval-text'), true);
    assert.equal(rowHidden(root, 'approval-destination'), true, 'null destination_url leaves no empty row');
    assert.equal(rowHidden(root, 'approval-origin'), true);
    assert.equal(D.one(root, 'approval-redirect').hidden, true);
    assert.equal(rowHidden(root, 'approval-title'), true);
    assert.equal(D.one(root, 'approval-allow').textContent, '한 번 허용');
    assert.equal(D.one(root, 'approval-deny').textContent, '거절');
  });
}

test('fill approval card shows the text verbatim and the replace notice', () => {
  const root = shownCard(fillAppr('  두 칸  앞뒤 공백  '));
  assert.equal(D.one(root, 'approval-tool').textContent, '입력');
  assert.equal(D.one(root, 'approval-role').textContent, 'textbox');
  assert.equal(D.one(root, 'approval-name').textContent, '검색어');
  assert.equal(D.one(root, 'approval-text').textContent, '  두 칸  앞뒤 공백  ');
  assert.equal(rowHidden(root, 'approval-text'), false);
  assert.equal(D.one(root, 'approval-notice').textContent, '기존 내용을 지우고 이 글자로 바꿉니다. 제출은 하지 않습니다.');
  assert.equal(rowHidden(root, 'approval-destination'), true);
  assert.match(D.one(shownCard(fillAppr('')), 'approval-text').textContent, /비웁니다/);
});

test('scroll approval card shows direction and pixels', () => {
  const down = shownCard(scrollAppr('down', 600));
  assert.equal(D.one(down, 'approval-tool').textContent, '스크롤');
  assert.equal(D.one(down, 'approval-scroll').textContent, '아래로 600px');
  assert.equal(rowHidden(down, 'approval-scroll'), false);
  assert.equal(rowHidden(down, 'approval-role'), true);
  assert.equal(D.one(down, 'approval-notice').hidden, true);
  assert.equal(D.one(shownCard(scrollAppr('up', 300)), 'approval-scroll').textContent, '위로 300px');
});

test('navigate and open_tab cards keep their layout next to action cards', () => {
  const nav = shownCard(approval());
  assert.equal(rowHidden(nav, 'approval-destination'), false);
  assert.equal(D.one(nav, 'approval-redirect').hidden, false);
  assert.equal(D.one(nav, 'approval-action').hidden, true);
  assert.equal(D.one(nav, 'approval-notice').hidden, true);
  const open = shownCard(approval({ tool: 'open_tab', current_url: null, target_title: null }));
  assert.equal(D.one(open, 'approval-action').hidden, true);
  assert.equal(rowHidden(open, 'approval-origin'), false);
});

test('page-derived action strings stay inert text', () => {
  const evil = '<img src=x onerror=alert(1)><script>alert(2)</script>';
  for (const name of ['conversation', 'sidepanel']) {
    const root = shownCard(fillAppr(evil, { action: { target_role: 'textbox', target_name: evil, text: evil, direction: null, pixels: null } }), name);
    assert.ok(!D.tags(root).includes('IMG'));
    assert.ok(!D.tags(root).includes('SCRIPT'));
    assert.equal(D.one(root, 'approval-name').textContent, evil);
    assert.equal(D.one(root, 'approval-text').textContent, evil);
  }
});

test('long names and text are capped', () => {
  const a = V.normalizeAgent(running({ approval: clickAppr({ action: { target_role: 'button', target_name: 'あ'.repeat(5000) } }) })).approval;
  assert.equal(a.action.target_name.length, 1024);
  const f = V.normalizeAgent(running({ approval: fillAppr('x'.repeat(20000)) })).approval;
  assert.equal(f.action.text.length, 8192);
});

test('malformed action approvals are dropped', () => {
  const bad = (ap) => assert.equal(V.normalizeAgent(running({ approval: ap })).approval, null);
  bad(clickAppr({ action: null }));
  bad(clickAppr({ destination_url: 'https://x.example/' }));
  bad(clickAppr({ current_url: '' }));
  bad(act('click', { target_role: '', target_name: 'x' }));
  bad(act('fill', { target_role: 'textbox', target_name: 'x', text: 5 }));
  bad(scrollAppr('left', 600));
  bad(scrollAppr('down', 0));
  bad(scrollAppr('down', 1.5));
  bad(approval({ tool: 'navigate', destination_url: null }));
});

test('action approval buttons lock after one decision and never resend', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: fillAppr() })) });
  const allow = D.one(root, 'approval-allow'); const deny = D.one(root, 'approval-deny');
  await allow.click();
  assert.deepEqual(api.commands, [{ type: 'ai_agent_approval', run_id: RUN, call_id: CALL, approval_id: APPR, allow: true }]);
  assert.equal(allow.disabled, true);
  assert.equal(deny.disabled, true);
  await deny.click();
  await allow.click();
  assert.equal(api.commands.length, 1);
  api.push(withAgent(running({ mode: 'act', approval: fillAppr('rust cef', { expires_in_ms: 90000 }) })), 5);
  assert.equal(D.one(root, 'approval-allow').disabled, true);
});

test('a new action approval after a decision is fresh and shows its own variant', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: clickAppr() })) });
  await D.one(root, 'approval-deny').click();
  api.push(withAgent(running({ mode: 'act', approval: scrollAppr('down', 600, { call_id: NEXT, approval_id: NEXT }) })), 2);
  assert.equal(D.one(root, 'approval-tool').textContent, '스크롤');
  assert.equal(D.one(root, 'approval-allow').disabled, false);
});

// ---- C5 site permissions -----------------------------------------------------------------

const ORIGIN = 'https://example.com';
const OPTS = ['once', 'run', 'site'];
const siteAppr = (maker = clickAppr, over = {}) => maker({ origin: ORIGIN, remember_options: OPTS, ...over });
const baseCmd = { type: 'ai_agent_approval', run_id: RUN, call_id: CALL, approval_id: APPR };

test('page-action card shows four choices and the origin as text; once/run send remember', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr() })) });
  assert.equal(D.one(root, 'approval-allow').textContent, '한 번 허용');
  assert.equal(D.one(root, 'approval-allow-run').textContent, '이번 실행 동안 허용');
  assert.equal(D.one(root, 'approval-allow-site').textContent, '이 사이트에서 항상 허용');
  assert.equal(D.one(root, 'approval-deny').textContent, '거절');
  assert.equal(D.one(root, 'approval-site-line').textContent, 'example.com에서 항상 클릭 허용');
  assert.equal(D.one(root, 'approval-site-line').attributes.dir, 'auto');
  assert.equal(D.one(root, 'approval-site-box').hidden, true);
  await D.one(root, 'approval-allow').click();
  assert.deepEqual(api.commands, [{ ...baseCmd, allow: true, remember: 'once' }]);
  const run = mount('sidepanel', { ai: withAgent(running({ mode: 'act', approval: siteAppr((o) => fillAppr('x', o)) })) });
  assert.equal(D.one(run.root, 'approval-site-line').textContent, 'example.com에서 항상 입력 허용');
  await D.one(run.root, 'approval-allow-run').click();
  assert.deepEqual(run.api.commands, [{ ...baseCmd, allow: true, remember: 'run' }]);
  const scroll = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr((o) => scrollAppr('down', 600, o), { origin: 'http://a.test:8080' }) })) });
  assert.equal(D.one(scroll.root, 'approval-site-line').textContent, 'a.test:8080에서 항상 스크롤 허용');
});

test('deny on a page-action card sends allow:false without remember', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr() })) });
  await D.one(root, 'approval-deny').click();
  assert.deepEqual(api.commands, [{ ...baseCmd, allow: false }]);
});

test('always-allow asks for confirmation inside the card; cancel sends nothing, confirm sends site', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr() })) });
  await D.one(root, 'approval-allow-site').click();
  assert.deepEqual(api.commands, []);
  assert.equal(D.one(root, 'approval-site-box').hidden, false);
  assert.equal(D.one(root, 'approval-site-confirm-text').textContent, '이 사이트의 클릭을 앞으로 묻지 않습니다. 설정에서 바꿀 수 있습니다.');
  assert.equal(D.one(root, 'approval-allow').disabled, true, 'other choices wait while confirming');
  await D.one(root, 'approval-site-cancel').click();
  assert.deepEqual(api.commands, []);
  assert.equal(D.one(root, 'approval-site-box').hidden, true);
  assert.equal(D.one(root, 'approval-allow').disabled, false);
  await D.one(root, 'approval-allow-site').click();
  await D.one(root, 'approval-site-confirm').click();
  assert.deepEqual(api.commands, [{ ...baseCmd, allow: true, remember: 'site' }]);
  assert.equal(D.one(root, 'approval-allow-site').disabled, true, 'locked after the decision');
  assert.equal(D.one(root, 'approval-site-box').hidden, true);
  await D.one(root, 'approval-allow-run').click();
  await D.one(root, 'approval-deny').click();
  assert.equal(api.commands.length, 1, 'never a second answer');
});

test('confirmation resets when a new approval arrives', async () => {
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr() })) });
  await D.one(root, 'approval-allow-site').click();
  api.push(withAgent(running({ mode: 'act', approval: siteAppr(clickAppr, { call_id: NEXT, approval_id: NEXT }) })), 2);
  assert.equal(D.one(root, 'approval-site-box').hidden, true);
  assert.equal(D.one(root, 'approval-allow').disabled, false);
});

test('without run/site options only the plain once payload is used (old hosts, once-only)', async () => {
  const old = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: clickAppr() })) });
  assert.equal(D.one(old.root, 'approval-allow-run').hidden, true);
  assert.equal(D.one(old.root, 'approval-allow-site').hidden, true);
  assert.equal(D.one(old.root, 'approval-site-line').hidden, true);
  await D.one(old.root, 'approval-allow').click();
  assert.deepEqual(old.api.commands, [{ ...baseCmd, allow: true }]);
  const once = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: clickAppr({ origin: ORIGIN, remember_options: ['once'] }) })) });
  await D.one(once.root, 'approval-allow').click();
  assert.deepEqual(once.api.commands, [{ ...baseCmd, allow: true }]);
});

test('navigate and open_tab cards keep the old payload and have no remember choices', async () => {
  const nav = mount('conversation', { ai: withAgent(running({ approval: approval({ remember_options: OPTS }) })) });
  assert.equal(D.one(nav.root, 'approval-allow-run').hidden, true);
  assert.equal(D.one(nav.root, 'approval-allow-site').hidden, true);
  await D.one(nav.root, 'approval-allow').click();
  assert.deepEqual(nav.api.commands, [{ ...baseCmd, allow: true }]);
  const open = mount('sidepanel', { ai: withAgent(running({ approval: approval({ tool: 'open_tab', current_url: null, target_title: null, remember_options: ['once'] }) })) });
  await D.one(open.root, 'approval-deny').click();
  assert.deepEqual(open.api.commands, [{ ...baseCmd, allow: false }]);
});

test('HTML-special origins and target names stay inert in the card', () => {
  const evil = '<img src=x onerror=alert(1)>';
  const { root } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr(clickAppr, { origin: 'https://a.example/<script>' }) })) });
  assert.equal(D.one(root, 'approval-site-line').textContent, 'a.example에서 항상 클릭 허용');
  const bad = V.normalizeAgent(running({ approval: siteAppr(clickAppr, { origin: 'javascript:alert(1)' }) }));
  assert.equal(bad.approval.origin, '');
  const named = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: siteAppr(clickAppr, { action: { target_role: 'button', target_name: evil, text: null, direction: null, pixels: null } }) })) });
  assert.equal(D.one(named.root, 'approval-name').textContent, evil);
});

test('run grants line appears while grants exist and clear sends ai_agent_run_grants_clear', async () => {
  const grants = [{ origin: ORIGIN, tool: 'click' }, { origin: 'https://b.example:8443', tool: 'fill' }];
  const { root, api } = mount('conversation', { ai: withAgent(running({ mode: 'act', approval: null, run_grants: grants })) });
  assert.equal(D.one(root, 'run-grants').hidden, false);
  assert.equal(D.one(root, 'run-grants-text').textContent, '이번 실행에서 허용: example.com 클릭, b.example:8443 입력');
  await D.one(root, 'run-grants-clear').click();
  assert.deepEqual(api.commands, [{ type: 'ai_agent_run_grants_clear' }]);
  api.push(withAgent(running({ mode: 'act', approval: null, run_grants: [] })), 2);
  assert.equal(D.one(root, 'run-grants').hidden, true);
  const side = mount('sidepanel', { ai: withAgent(running({ mode: 'act', approval: null, run_grants: grants })) });
  assert.equal(D.one(side.root, 'run-grants').hidden, false);
  await D.one(side.root, 'run-grants-clear').click();
  assert.deepEqual(side.api.commands, [{ type: 'ai_agent_run_grants_clear' }]);
  const idle = mount('conversation', { ai: withAgent(agent({ run_grants: grants })) });
  assert.equal(D.one(idle.root, 'run-grants').hidden, true, 'grants only count while a run is active');
});

test('normalizeAgent drops malformed grants', () => {
  const n = V.normalizeAgent(running({ approval: null, run_grants: [
    { origin: ORIGIN, tool: 'click' }, { origin: 'ftp://x', tool: 'click' }, { origin: ORIGIN, tool: 'navigate' }, null, { origin: ORIGIN },
  ] }));
  assert.deepEqual(n.run_grants, [{ origin: ORIGIN, tool: 'click' }]);
});

// ---- settings: site permissions ----------------------------------------------------------

const rules = (...list) => ({ rules: list.map(([origin, tool, level]) => ({ origin, tool, level, updated_at_ms: 1 })), error: null });
const permAi = (permissions) => D.sampleAi({ agent: agent({ enabled: false }), permissions });
const permissionReads = [{ type: 'ai_status' }, { type: 'ai_permission_settings_get' }];

function mountSitePermissions(t, permissions, reply) {
  const api = D.fakeApi((command) => reply?.(command) ?? { ok: true, revision: 1, settings: {} });
  const settings = D.mountSettings({ hash: '#agent-controls', api });
  t.after(() => settings.page.dispose());
  assert.equal(api.subscribers.size, 1);
  assert.deepEqual(api.commands, permissionReads);
  api.push(permAi(permissions));
  return settings;
}

test('settings lists site rules as a table with origins as ltr text', async (t) => {
  const api = D.fakeApi(() => ({ ok: true, settings: {} }));
  const { root, page, win, fire } = D.mountSettings({ hash: '#agents/access', api });
  t.after(() => page.dispose());
  assert.equal(api.subscribers.size, 0);
  assert.equal(D.byRole(root, 'perm-table').length, 0);
  const [access] = D.all(root, (el) => el.getAttribute('id') === 'settings-section-access');
  assert.ok(access);
  const links = D.all(access, (el) => el.tagName === 'A' && el.textContent === '고급 에이전트 설정');
  assert.equal(links.length, 1);
  const href = links[0].getAttribute('href');
  assert.equal(href, '#agent-controls');

  // The fake DOM has no native anchor navigation. Apply the link's fragment and dispatch hashchange.
  win.history.pushState(null, '', href);
  await fire('hashchange');
  assert.equal(api.subscribers.size, 1);
  assert.deepEqual(api.commands, [{ type: 'ai_permission_settings_get' }, ...permissionReads]);
  const table = D.one(root, 'perm-table');
  assert.equal(table.tagName, 'TABLE');
  const [section] = D.all(root, (el) => el.getAttribute('aria-labelledby') === 'ai-site-permissions-title');
  assert.ok(section?.contains(table));
  assert.equal(section.tagName, 'SECTION');
  const headings = D.all(section, (el) => el.tagName === 'H2');
  assert.deepEqual(headings.map((el) => el.textContent), ['AI 사이트 권한']);

  api.push(permAi(rules([ORIGIN, 'click', 'allow'], ['https://b.example:8443', 'fill', 'deny'])));
  assert.equal(D.byRole(root, 'perm-row').length, 2);
  assert.deepEqual(D.byRole(root, 'perm-origin').map((el) => [el.textContent, el.getAttribute('dir')]), [
    [ORIGIN, 'ltr'], ['https://b.example:8443', 'ltr'],
  ]);
  assert.deepEqual(D.byRole(root, 'perm-tool').map((e) => e.textContent), ['클릭', '입력']);
  assert.deepEqual(D.byRole(root, 'perm-level').map((e) => e.value), ['allow', 'deny']);
  assert.equal(D.one(root, 'perm-empty').hidden, true);
  assert.equal(D.one(root, 'perm-error').hidden, true);
  assert.equal(D.one(root, 'perm-clear-all').parent.hidden, false);
});

test('settings site rules: empty and error states', (t) => {
  const { root, api } = mountSitePermissions(t, rules());
  assert.equal(D.one(root, 'perm-empty').textContent, '저장된 사이트 권한이 없습니다.');
  assert.equal(D.one(root, 'perm-empty').hidden, false);
  assert.equal(D.byRole(root, 'perm-row').length, 0);
  assert.equal(D.one(root, 'perm-table').parent.hidden, true);
  api.push(permAi({ rules: [], error: '사이트 권한 파일을 읽지 못했습니다.' }), 2);
  assert.equal(D.one(root, 'perm-error').hidden, false);
  assert.equal(D.one(root, 'perm-error').textContent, '사이트 권한 파일을 읽지 못했습니다.');
  api.push(permAi(undefined), 3);
  assert.equal(D.one(root, 'perm-empty').hidden, false, 'host without permissions state');
  assert.equal(D.one(root, 'perm-error').hidden, true);
});

test('settings: changing a value or deleting a rule sends ai_site_permission_set', async (t) => {
  const stored = rules([ORIGIN, 'click', 'allow'], ['https://b.example', 'scroll', 'deny']);
  let refuseWrite = true;
  const { root, api, win, fire } = mountSitePermissions(t, stored, ({ type, origin, tool, level }) => {
    if (type !== 'ai_site_permission_set') return;
    if (refuseWrite) return { ok: false, error: '사이트 권한을 저장할 수 없습니다.' };
    const index = stored.rules.findIndex((rule) => rule.origin === origin && rule.tool === tool);
    assert.notEqual(index, -1);
    if (level === 'ask') stored.rules.splice(index, 1);
    else stored.rules[index].level = level;
    return { ok: true, revision: 2 };
  });
  const change = { type: 'ai_site_permission_set', origin: ORIGIN, tool: 'click', level: 'deny' };
  const revoke = { type: 'ai_site_permission_set', origin: 'https://b.example', tool: 'scroll', level: 'ask' };
  const select = D.byRole(root, 'perm-level')[0];
  select.value = 'deny';
  await select.fire('change');
  assert.deepEqual(api.commands, [...permissionReads, change]);
  assert.equal(select.value, 'allow');
  const error = D.one(root, 'perm-error');
  assert.equal(error.hidden, false);
  assert.equal(error.textContent, '사이트 권한을 저장할 수 없습니다.');

  refuseWrite = false;
  select.value = 'deny';
  await select.fire('change');
  assert.equal(error.hidden, true);
  await D.byRole(root, 'perm-delete')[1].click();
  assert.deepEqual(api.commands, [...permissionReads, change, change, revoke]);
  // the host state decides the shown value: unchanged state puts the select back
  assert.equal(select.value, 'allow');
  api.push(permAi(stored), 2);
  assert.deepEqual(D.byRole(root, 'perm-level').map((el) => el.value), ['deny']);
  assert.deepEqual(D.byRole(root, 'perm-origin').map((el) => el.textContent), [ORIGIN]);

  win.history.pushState(null, '', '#general');
  await fire('hashchange');
  assert.equal(api.subscribers.size, 0);
  assert.equal(D.byRole(root, 'perm-table').length, 0);
  await win.history.move(-1);
  assert.equal(win.location.hash, '#agent-controls');
  assert.equal(api.subscribers.size, 1);
  assert.deepEqual(api.commands, [...permissionReads, change, change, revoke, ...permissionReads]);
  api.push(permAi(stored), 3);
  assert.deepEqual(D.byRole(root, 'perm-level').map((el) => el.value), ['deny']);
  assert.deepEqual(D.byRole(root, 'perm-origin').map((el) => el.textContent), [ORIGIN]);
});

test('settings: clear all needs confirmation; cancel sends nothing', async (t) => {
  const { root, api } = mountSitePermissions(t, rules([ORIGIN, 'click', 'allow']));
  assert.equal(D.one(root, 'perm-clear-box').hidden, true);
  await D.one(root, 'perm-clear-all').click();
  assert.deepEqual(api.commands, permissionReads);
  assert.equal(D.one(root, 'perm-clear-box').hidden, false);
  await D.one(root, 'perm-clear-cancel').click();
  assert.deepEqual(api.commands, permissionReads);
  assert.equal(D.one(root, 'perm-clear-box').hidden, true);
  await D.one(root, 'perm-clear-all').click();
  await D.one(root, 'perm-clear-confirm').click();
  assert.deepEqual(api.commands, [...permissionReads, { type: 'ai_site_permission_clear' }]);
  assert.equal(D.one(root, 'perm-clear-box').hidden, true);
  api.push(permAi(rules()), 2);
  assert.equal(D.one(root, 'perm-empty').hidden, false);
});

test('settings: rows follow state, malformed rules are dropped, origins are normalized text', async (t) => {
  const evil = 'https://x.example/<b>';
  const { root, api, chrome, win, fire } = mountSitePermissions(t, { rules: [
    { origin: ORIGIN, tool: 'click', level: 'allow' }, { origin: 'javascript:1', tool: 'click', level: 'allow' },
    { origin: ORIGIN, tool: 'open_tab', level: 'allow' }, { origin: ORIGIN, tool: 'fill', level: 'bogus' }, { origin: evil, tool: 'fill', level: 'deny' },
  ], error: '' });
  assert.equal(D.byRole(root, 'perm-row').length, 2);
  assert.equal(D.byRole(root, 'perm-origin')[1].textContent, 'https://x.example');
  api.push(permAi(rules([ORIGIN, 'scroll', 'allow'])), 2);
  assert.equal(D.byRole(root, 'perm-row').length, 1);
  assert.equal(D.one(root, 'perm-tool').textContent, '스크롤');

  win.history.pushState(null, '', '#permissions');
  await fire('hashchange');
  assert.equal(win.location.hash, '#privacy');
  assert.equal(api.subscribers.size, 0);
  assert.equal(api.unsubscribed, true);
  api.push(permAi(rules([ORIGIN, 'click', 'allow'])), 3);
  assert.equal(D.byRole(root, 'perm-table').length, 0);
  const [row] = D.all(root, (el) => el.getAttribute('data-settings-row') === 'site-settings');
  assert.ok(row);
  const triggers = D.all(row, (el) => el.tagName === 'BUTTON' && el.getAttribute('aria-label') === '사이트 설정');
  assert.equal(triggers.length, 1);
  await triggers[0].click();
  assert.deepEqual(chrome.log.created, []);
  await triggers[0].fire('click', { isTrusted: true });
  assert.equal(win.location.hash, '#site-permissions');
  assert.deepEqual(chrome.log.created, []);
  assert.deepEqual(api.commands, permissionReads);
});

// ---- P0-4 & P1-1: multi-provider default model, completion sound layout, confirm sound ----

test('default model dropdown lists models from all connected providers across active chat provider switches', async (t) => {
  const doc = D.makeDoc();
  const create = doc.createElement;
  doc.createElement = (tag) => {
    const el = create(tag);
    el.clientWidth = 500;
    el.removeEventListener = (name, fn) => { el.listeners[name] = el.listeners[name]?.filter((entry) => entry !== fn) || []; };
    return el;
  };
  doc.removeEventListener = (name, fn) => { doc.listeners[name] = doc.listeners[name]?.filter((entry) => entry !== fn) || []; };
  const win = D.fakeWin();
  const scope = new AbortController();
  const cleanup = [];
  const api = D.fakeApi((cmd) => {
    if (cmd.type === 'ai_default_model_get') return { ok: true, mode: 'auto', effective_provider: 'openai-codex', effective_model: 'gpt-5', unavailable: false };
    return { ok: true };
  });
  const { mountPage } = require(path.join(ext, 'settings-agents.js'));
  const { default: aiView } = await import('../../cef-host/extension/ai/index.js');
  const context = {
    doc, main: doc.app, signal: scope.signal, own: (fn) => cleanup.push(fn),
    section(id) {
      const el = doc.createElement('section');
      el.setAttribute('id', id);
      return doc.app.appendChild(el);
    },
  };
  t.after(() => { scope.abort(); for (const fn of cleanup.reverse()) fn(); });
  await mountPage({ pageId: 'models' }, context, { api, aiView });

  const makeState = (activeProvider, claudeModels = [{ id: 'claude-sonnet-4-6', name: 'Claude Sonnet 4.6' }]) => D.sampleAi({
    provider: activeProvider,
    model: activeProvider === 'openai-codex' ? 'gpt-5' : 'claude-sonnet-4-6',
    models: activeProvider === 'openai-codex'
      ? [{ id: 'gpt-5', name: 'GPT-5' }]
      : claudeModels,
    providers: [
      {
        provider: 'openai-codex', available: true, connected: true, account: 'a@example.com', detail: '',
        models: [{ id: 'gpt-5', name: 'GPT-5' }],
      },
      {
        provider: 'claude-code', available: true, connected: true, account: 'b@example.com', detail: '',
        models: claudeModels,
      },
    ],
  });

  api.push(makeState('openai-codex'), 1);
  await flush();
  const row = D.all(doc.app, (el) => el.getAttribute('data-settings-row') === 'default-model')[0];
  let optionIds = D.all(row, (el) => el.getAttribute('role') === 'option').map((el) => el.getAttribute('data-id'));
  assert.deepEqual(optionIds, ['auto', JSON.stringify(['openai-codex', 'gpt-5']), JSON.stringify(['claude-code', 'claude-sonnet-4-6'])]);

  // Switch active chat provider to claude-code and update claude models; both providers must remain listed.
  api.push(makeState('claude-code', [
    { id: 'claude-sonnet-4-6', name: 'Claude Sonnet 4.6' },
    { id: 'claude-opus-4-6', name: 'Claude Opus 4.6' },
  ]), 2);
  await flush();
  optionIds = D.all(row, (el) => el.getAttribute('role') === 'option').map((el) => el.getAttribute('data-id'));
  assert.deepEqual(optionIds, [
    'auto',
    JSON.stringify(['openai-codex', 'gpt-5']),
    JSON.stringify(['claude-code', 'claude-sonnet-4-6']),
    JSON.stringify(['claude-code', 'claude-opus-4-6']),
  ]);
});

test('completion-sound row places switch on first line, controls on second line, and omits restore button on default sound', async (t) => {
  const { mountPage } = require(path.join(ext, 'settings-agents.js'));
  const mountAgents = async (initialSoundFile = '') => {
    const doc = D.makeDoc();
    const create = doc.createElement;
    doc.createElement = (tag) => {
      const el = create(tag);
      el.removeEventListener = (name, fn) => { el.listeners[name] = el.listeners[name]?.filter((entry) => entry !== fn) || []; };
      return el;
    };
    doc.removeEventListener = (name, fn) => { doc.listeners[name] = doc.listeners[name]?.filter((entry) => entry !== fn) || []; };
    const scope = new AbortController();
    const cleanup = [];
    let soundFile = initialSoundFile;
    const api = D.fakeApi(({ type, name }) => {
      if (type === 'ai_completion_sound_set') { soundFile = name; return { ok: true, completion_sound_file: name }; }
      if (type === 'ai_completion_sound_reset') { soundFile = ''; return { ok: true }; }
      return {
        ok: true,
        completion_sound_file: soundFile,
        settings: { follow_up_behavior: 'queue', default_permission_mode: 'guard', readable_roots: [], writable_roots: [], tool_rules: [], completion_sound: true },
      };
    });
    const chrome = { storage: { local: { async get() { return {}; }, async set() {} } } };
    const context = {
      doc, main: doc.app, signal: scope.signal, own: (fn) => cleanup.push(fn),
      section(id) {
        const el = doc.createElement('section');
        el.setAttribute('id', id);
        return doc.app.appendChild(el);
      },
    };
    t.after(() => { scope.abort(); for (const fn of cleanup.reverse()) fn(); });
    await mountPage({ pageId: 'agents' }, context, { api, chrome });
    return { doc, sound: D.all(doc.app, (el) => el.getAttribute('data-settings-row') === 'completion-sound')[0] };
  };

  const def = await mountAgents('');
  const ctrl = def.sound.children.find((el) => el.className.includes('ui-settings-row-ctrl'));
  const actions = D.one(def.sound, 'completion-sound-actions');
  assert.equal(ctrl.children.length, 1);
  assert.equal(ctrl.children[0].getAttribute('role'), 'switch');
  assert.equal(actions.parentNode, def.sound);
  assert.ok(actions.className.includes('settings-sound-actions'));
  assert.deepEqual(
    D.all(actions, (el) => el.tagName === 'BUTTON').map((el) => el.textContent),
    ['미리 듣기', '변경']
  );
  assert.equal(D.all(def.sound, (el) => el.tagName === 'BUTTON' && el.textContent === '기본값으로 복원').length, 0);

  // Upload custom file -> Restore button appears and is enabled; resetting removes it again.
  const input = D.one(actions, 'completion-sound-file');
  input.files = [{ name: 'ding.wav', size: 4, arrayBuffer: async () => Uint8Array.of(82, 73, 70, 70).buffer }];
  await input.fire('change');
  const restore = D.all(actions, (el) => el.tagName === 'BUTTON' && el.textContent === '기본값으로 복원');
  assert.equal(restore.length, 1);
  assert.equal(restore[0].disabled, false);
  assert.equal(D.one(actions, 'completion-sound-name').textContent, 'ding.wav');
  await restore[0].click();
  assert.equal(D.all(def.sound, (el) => el.tagName === 'BUTTON' && el.textContent === '기본값으로 복원').length, 0);
});

test('attention confirmation notifications honor completion_sound mute and custom completion_sound_file', async () => {
  const { createAttention } = require(path.join(ext, 'attention.js'));
  const makeAttention = (playReply = { ok: true, played: true }) => {
    const created = [];
    const commands = [];
    const chrome = {
      runtime: { getURL: (p) => `chrome-extension://naru/${p}`, onMessage: { addListener() {} } },
      action: { setBadgeText: async () => {}, setBadgeBackgroundColor: async () => {} },
      notifications: { create: async (id, opts) => { created.push([id, opts]); }, clear: async () => {}, onClicked: { addListener() {} } },
      alarms: { create: async () => {}, onAlarm: { addListener() {} } },
      windows: { getLastFocused: async () => ({ id: 1, focused: false, tabs: [] }) },
    };
    const api = async () => ({ status: 200, json: null });
    api.command = async (cmd) => { commands.push(cmd); return playReply; };
    const a = createAttention({ chrome, api, log: () => {} });
    return { a, created, commands };
  };
  const confirmState = (kind, settings) => ({
    ok: true,
    ai: {
      workspace: { active_id: 'c1' },
      agent_settings: settings,
      tasks: {
        items: [],
        attention: {
          approval: true,
          kind,
          conversation_id: 'c1',
          text: '삭제를 진행할까요?',
          session: { suspension_id: `sus-${kind}`, conversation_id: 'c1', kind },
        },
      },
      agent: {},
      routines: { items: [] },
    },
  });

  // Muted -> silent: true, no play command
  const muted = makeAttention();
  await muted.a.evaluate(confirmState('action-confirmation', { completion_sound: false }));
  assert.equal(muted.created.length, 1);
  assert.equal(muted.created[0][1].silent, true);
  assert.deepEqual(muted.commands, []);

  // Custom sound played -> ai_completion_sound_play called and silent: true
  const custom = makeAttention({ ok: true, played: true });
  await custom.a.evaluate(confirmState('ask-user-question', { completion_sound: true, completion_sound_file: 'confirm.wav' }));
  assert.equal(custom.created.length, 1);
  assert.equal(custom.created[0][1].silent, true);
  assert.deepEqual(custom.commands, [{ type: 'ai_completion_sound_play' }]);

  // Custom sound playback fallback -> silent omitted
  const fallback = makeAttention({ ok: true, played: false });
  await fallback.a.evaluate(confirmState('approval', { completion_sound: true, completion_sound_file: 'confirm.wav' }));
  assert.equal(fallback.created.length, 1);
  assert.equal('silent' in fallback.created[0][1], false);
  assert.deepEqual(fallback.commands, [{ type: 'ai_completion_sound_play' }]);

  // Default sound -> no play command, silent omitted
  const def = makeAttention();
  await def.a.evaluate(confirmState('action-confirmation', { completion_sound: true }));
  assert.equal(def.created.length, 1);
  assert.equal('silent' in def.created[0][1], false);
  assert.deepEqual(def.commands, []);
});
