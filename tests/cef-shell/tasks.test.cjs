'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const { createAttention } = require(path.join(ext, 'attention.js'));

const flush = () => new Promise((resolve) => setImmediate(resolve));
const item = (over = {}) => ({
  run_id: 'r1', conversation_id: 'c1', title: '쇼핑 비교', status: 'completed', started_at_ms: 1794470000000,
  finished_at_ms: 1794470060000, tools: 4, writes: 1, provider: 'claude-code', model: 'm', mode: 'act', can_retry: false, ...over,
});
const withTasks = (items, attention = { approval: false }) => D.sampleAi({ tasks: { items, attention } });

function mount(name, ai) {
  const doc = D.makeDoc(); const api = D.fakeApi(); const chrome = D.fakeChrome(); const win = D.fakeWin();
  const page = P.PAGES[name]({ doc, win, chrome, api });
  api.commands.length = 0;
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, root: doc.app };
}

// ---- tasks page -----------------------------------------------------------------------

test('tasks page lists title, Korean status, start time and tool counts', () => {
  const { root } = mount('tasks', withTasks([item(), item({ run_id: 'r2', title: '<b>x</b>', status: 'waiting_approval', tools: 0, writes: 0 })]));
  const rows = D.byRole(root, 'tasks-list')[0].children;
  assert.equal(rows.length, 2);
  assert.equal(D.one(rows[0], 'task-open').textContent, '쇼핑 비교');
  assert.equal(D.one(rows[0], 'task-status').textContent, '완료');
  assert.equal(D.one(rows[0], 'task-counts').textContent, '도구 4회 · 쓰기 1회');
  assert.ok(D.one(rows[0], 'task-time').textContent.length > 0);
  assert.equal(D.one(rows[1], 'task-open').textContent, '<b>x</b>'); // text only
  assert.equal(D.one(rows[1], 'task-status').textContent, '승인 대기');
  assert.ok(!D.tags(root).includes('B'));
  assert.equal(D.one(root, 'tasks-empty').hidden, true);
});

test('every status has its Korean badge; unknown values fall back to 알 수 없음', () => {
  const labels = { running: '진행 중', waiting_approval: '승인 대기', completed: '완료', failed: '오류', cancelled: '취소됨', limit_reached: '한도 도달', refused: '거절됨', interrupted: '중단됨', unknown: '알 수 없음', weird: '알 수 없음' };
  const items = Object.keys(labels).map((status, i) => item({ run_id: `r${i}`, status }));
  const { root } = mount('tasks', withTasks(items));
  const shown = D.byRole(root, 'task-status').map((el) => el.textContent);
  assert.deepEqual(shown, Object.values(labels));
});

test('empty list shows the empty text only once loaded', () => {
  const doc = D.makeDoc(); const api = D.fakeApi();
  P.PAGES.tasks({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  assert.equal(D.one(doc.app, 'tasks-empty').hidden, true);
  api.push(withTasks([]));
  const empty = D.one(doc.app, 'tasks-empty');
  assert.equal(empty.hidden, false);
  assert.equal(empty.textContent, '도구를 쓴 작업이 아직 없습니다.');
});

test('clicking a task selects its conversation and navigates to the conversation page', async () => {
  const { root, api, chrome } = mount('tasks', withTasks([item()]));
  await D.one(root, 'task-open').click();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c1' }]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
});

test('an open conversation tab is focused instead of navigating', async () => {
  const { root, chrome } = mount('tasks', withTasks([item()]));
  chrome.openTabs.push({ id: 44, windowId: 9, url: 'chrome-extension://naru/conversation.html' });
  await D.one(root, 'task-open').click();
  assert.deepEqual(chrome.log.updated, [[44, { active: true }]]);
  assert.deepEqual(chrome.log.windows, [[9, { focused: true }]]);
});

test('a failed select shows the error and stays on the page', async () => {
  const doc = D.makeDoc(); const api = D.fakeApi(() => ({ ok: false, error: '대화를 찾지 못했습니다.', revision: null })); const chrome = D.fakeChrome();
  P.PAGES.tasks({ doc, win: D.fakeWin(), chrome, api });
  api.push(withTasks([item({ title: '삭제된 대화' })]));
  await D.one(doc.app, 'task-open').click();
  assert.equal(D.one(doc.app, 'tasks-message').hidden, false);
  assert.match(D.one(doc.app, 'tasks-message').textContent, /대화를 찾지 못했습니다/);
  assert.deepEqual(chrome.log.updated, []);
});

test('다시 요청 shows only with can_retry and sends ai_task_retry', async () => {
  const { root, api, chrome } = mount('tasks', withTasks([item({ run_id: 'a', can_retry: false }), item({ run_id: 'b', status: 'interrupted', can_retry: true })]));
  const rows = D.byRole(root, 'tasks-list')[0].children;
  assert.equal(D.byRole(rows[0], 'task-retry').length, 0);
  const retry = D.one(rows[1], 'task-retry');
  assert.equal(retry.textContent, '다시 요청');
  await retry.click();
  assert.deepEqual(api.commands, [{ type: 'ai_task_retry', run_id: 'b' }]);
  assert.equal(chrome.log.updated.length, 1); // then shows the conversation
});

test('새로 고침 sends ai_tasks_refresh and does not navigate', async () => {
  const { root, api, chrome } = mount('tasks', withTasks([]));
  await D.one(root, 'tasks-refresh').click();
  assert.deepEqual(api.commands, [{ type: 'ai_tasks_refresh' }]);
  assert.deepEqual(chrome.log.updated, []);
});

test('new tab and conversation menus link to tasks and mark a pending approval', async () => {
  for (const name of ['newtab', 'conversation']) {
    const { root, api, chrome } = mount(name, withTasks([]));
    const link = D.one(root, 'open-tasks');
    assert.match(D.text(link), /작업/);
    assert.equal(D.one(link, 'tasks-attention').hidden, true, `${name} marker hidden`);
    api.push(withTasks([], { approval: true, run_id: 'r1' }), 2);
    assert.equal(D.one(link, 'tasks-attention').hidden, false, `${name} marker shown`);
    await link.click();
    if (name === 'newtab') assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/tasks.html' }]]);
    else assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/tasks.html' }]);
  }
});

test('General omits the tasks shortcut and the standalone routines page links back to tasks', () => {
  const settings = D.mountSettings({ hash: '#general' });
  assert.ok(D.all(settings.root, (node) => node.getAttribute('data-settings-row') === 'default-search-engine').length);
  assert.equal(settings.api.subscribers.size, 0);
  assert.equal(D.byRole(settings.root, 'open-tasks').length, 0);
  settings.page.dispose();

  const routines = mount('routines');
  const link = D.one(routines.root, 'open-tasks');
  assert.equal(link.tagName, 'A');
  assert.equal(link.textContent, '작업');
  assert.equal(link.getAttribute('href'), 'tasks.html');
  routines.page.dispose();
});

test('side panel reports itself visible every 2 s only while visible', async () => {
  const doc = D.makeDoc(); const api = D.fakeApi(); const chrome = D.fakeChrome(); const win = D.fakeWin();
  P.PAGES.sidepanel({ doc, win, chrome, api });
  await flush();
  assert.deepEqual(chrome.log.messages, [{ type: 'naru:panel-visible' }]);
  win.runTimers(); await flush();
  assert.equal(chrome.log.messages.length, 2);
  doc.visibilityState = 'hidden';
  win.runTimers(); await flush();
  assert.equal(chrome.log.messages.length, 2);
  assert.equal(win.timers.length, 1); // keeps ticking so it resumes when visible again
});

test('tasks.html boots the tasks page and the manifest carries the new permissions and the icon', () => {
  const html = fs.readFileSync(path.join(ext, 'tasks.html'), 'utf8');
  assert.match(html, /<script src="tasks\.js" defer>/);
  assert.equal(fs.readFileSync(path.join(ext, 'tasks.js'), 'utf8').trim(), 'NaruPages.boot("tasks");');
  const manifest = JSON.parse(fs.readFileSync(path.join(ext, 'manifest.json'), 'utf8'));
  assert.ok(manifest.permissions.includes('notifications') && manifest.permissions.includes('alarms'));
  assert.ok(fs.existsSync(path.join(ext, 'notification-icon.png')));
});

// ---- tasks page in an agent core: the sessions of the v1 conversations (docs/CEF_CUTOVER.md 2.2) ----------

const sessionItem = (over = {}) => ({ conversation_id: 'c1', title: '고래 이야기', status: 'idle', updated_at_ms: 1794470000000, provider: 'openai-codex', model: 'gpt-x', ...over });
const withSessions = (items, attention = { approval: false }) => D.sampleAi({ tasks: { items, attention, last_finished: null }, agent_settings: { default_permission_mode: 'guard' } });

test('agent core: the tasks page lists the conversations with the status of their session and when it changed', () => {
  const { root } = mount('tasks', withSessions([
    sessionItem({ conversation_id: 'c2', title: '쓰는 중', status: 'running' }),
    sessionItem({ conversation_id: 'c1', title: '<b>x</b>', status: 'suspended' }),
  ]));
  const rows = D.byRole(root, 'tasks-list')[0].children;
  assert.equal(rows.length, 2);
  assert.equal(rows[0].attributes['data-conversation-id'], 'c2');
  assert.equal(D.one(rows[0], 'task-open').textContent, '쓰는 중');
  assert.equal(D.one(rows[0], 'task-status').textContent, '진행 중');
  assert.equal(D.one(rows[0], 'task-status').attributes['data-status'], 'running');
  assert.ok(D.one(rows[0], 'task-time').textContent.length > 0);
  assert.equal(D.one(rows[1], 'task-open').textContent, '<b>x</b>'); // text only
  assert.equal(D.one(rows[1], 'task-status').textContent, '확인 필요');
  assert.ok(!D.tags(root).includes('B'));
  // Nothing of a run of the old structure: no tool counts, no "다시 요청", and nothing to refresh.
  assert.equal(D.byRole(root, 'task-counts').length, 0);
  assert.equal(D.byRole(root, 'task-retry').length, 0);
  assert.equal(D.one(root, 'tasks-refresh').hidden, true);
  assert.equal(D.one(root, 'tasks-empty').hidden, true);
});

test('agent core: every session status has its Korean badge; unknown values fall back to 알 수 없음', () => {
  const labels = { running: '진행 중', suspended: '확인 필요', errored: '오류', interrupted: '중단됨', idle: '완료', weird: '알 수 없음' };
  const items = Object.keys(labels).map((status, i) => sessionItem({ conversation_id: `c${i}`, status }));
  const { root } = mount('tasks', withSessions(items));
  assert.deepEqual(D.byRole(root, 'task-status').map((el) => el.textContent), Object.values(labels));
  assert.deepEqual(V.normalizeTasks({ items }).items.map((item) => [item.session, item.status]), Object.keys(labels).map((status) => [true, status === 'weird' ? 'unknown' : status]));
});

test('agent core: clicking a session selects its conversation and shows the conversation page; the empty text speaks of conversations', async () => {
  const { root, api, chrome } = mount('tasks', withSessions([sessionItem({ conversation_id: 'c2' })]));
  await D.one(root, 'task-open').click();
  await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c2' }]);
  assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/conversation.html' }]]);
  const empty = mount('tasks', withSessions([]));
  assert.equal(D.one(empty.root, 'tasks-empty').hidden, false);
  assert.equal(D.one(empty.root, 'tasks-empty').textContent, '대화가 아직 없습니다.');
});

test('migrated browser history is read on demand, paged, and scoped to the chosen task', async () => {
  const doc = D.makeDoc();
  const chrome = D.fakeChrome();
  let finishFirst;
  const api = D.fakeApi(({ type, conversation_id, after }) => {
    if (type === 'ai_status') return { ok: true };
    if (conversation_id === 'c2') return { ok: true, history: { runs: [], next: null } };
    if (after === 40) return { ok: true, history: { runs: [{ run_id: 'r2', started_at_ms: 1, status: 'interrupted', calls: [
      { tool: 'click', approval_expired: true },
      { tool: 'fill', decision: 'allow_once', effect_uncertain: true },
    ] }], next: null } };
    return new Promise((resolve) => { finishFirst = resolve; });
  });
  P.PAGES.tasks({ doc, win: D.fakeWin(), chrome, api });
  api.commands.length = 0;
  api.push(withSessions([sessionItem(), sessionItem({ conversation_id: 'c2', title: '<b>다른 대화</b>' })]));
  const panel = D.one(doc.app, 'task-history');
  const [firstTrigger, secondTrigger] = D.byRole(doc.app, 'task-history-open');
  assert.equal(panel.hidden, true);
  assert.deepEqual(api.commands, []);

  const stale = firstTrigger.click();
  await secondTrigger.click();
  finishFirst({ ok: true, history: { runs: [{ run_id: 'stale', calls: [] }], next: null } });
  await stale;
  assert.equal(D.byRole(panel, 'task-history-run').length, 0);
  assert.match(D.text(panel), /<b>다른 대화<\/b>/);
  assert.ok(!D.tags(panel).includes('B'));

  const current = firstTrigger.click();
  finishFirst({ ok: true, history: { unreadable: 1, runs: [{ run_id: 'r1', started_at_ms: 1, status: 'completed', calls: [
    { tool: 'navigate', approval_requested: true, decision: 'allow_once', result: { status: 'ok', effect: 'applied' } },
    { tool: 'click', approval_requested: true, decision: 'deny', result: { status: 'denied', effect: 'none', error_code: 'user_denied' } },
  ] }], next: 40 } });
  await current;
  assert.match(D.text(panel), /페이지 이동 · 한 번 허용 · 성공 · 변경 적용/);
  assert.match(D.text(panel), /클릭 · 거절 · 실행 거절 · 변경 없음 · user_denied/);
  const more = D.one(panel, 'task-history-more');
  await more.click();
  assert.equal(more.hidden, true);
  assert.match(D.text(panel), /복구 시 승인 만료/);
  assert.match(D.text(panel), /변경 여부 확인 불가/);
  assert.match(D.text(panel), /브라우저 실행 기록 1개를 읽지 못했습니다/);
  assert.deepEqual(api.commands, [
    { type: 'ai_task_migrated_history', conversation_id: 'c1', after: null },
    { type: 'ai_task_migrated_history', conversation_id: 'c2', after: null },
    { type: 'ai_task_migrated_history', conversation_id: 'c1', after: null },
    { type: 'ai_task_migrated_history', conversation_id: 'c1', after: 40 },
  ]);
  assert.deepEqual(chrome.log.updated, []);
  await D.one(panel, 'task-history-close').click();
  assert.equal(panel.hidden, true);
  assert.equal(D.byRole(panel, 'task-history-run').length, 0);
  assert.equal(doc.activeElement, firstTrigger);
});

test('the list follows the core: runs of the old structure and sessions are told apart item by item', () => {
  const mixed = V.normalizeTasks({ items: [item(), sessionItem(), { title: 'neither' }, null, { conversation_id: '' }] });
  assert.equal(mixed.items.length, 2);
  assert.equal(mixed.items[0].run_id, 'r1');
  assert.equal(mixed.items[0].session, undefined);
  assert.deepEqual(mixed.items[1], { session: true, conversation_id: 'c1', title: '고래 이야기', status: 'idle', updated_at_ms: 1794470000000, provider: 'openai-codex', model: 'gpt-x', preview: '', project_id: '', routine: false, unread: false });
  // Without an agent core the page is the old one, whatever the items are.
  const { root } = mount('tasks', withTasks([item({ can_retry: true })]));
  assert.equal(D.one(root, 'tasks-refresh').hidden, false);
  assert.equal(D.byRole(root, 'task-retry').length, 1);
});

// ---- attention (badge + notifications) --------------------------------------------------

function harness({ activeUrl = 'https://example.com/', session = true, focused = true, completionSoundReply = null } = {}) {
  const log = { badge: [], color: [], created: [], cleared: [], windows: [], tabUpdates: [], tabsCreated: [], alarms: [], commands: [] };
  const listeners = {};
  const store = {};
  const t = {
    log, store, activeUrl, focused, time: 1000000, openTabs: [], state: null, listeners, pushed: null,
    chrome: {
      runtime: { getURL: (p) => `chrome-extension://naru/${p}`, onMessage: { addListener: (fn) => { listeners.message = fn; } } },
      action: { setBadgeText: async (o) => { log.badge.push(o.text); }, setBadgeBackgroundColor: async (o) => { log.color.push(o.color); } },
      notifications: {
        create: async (id, o) => { log.created.push([id, o]); }, clear: async (id) => { log.cleared.push(id); },
        onClicked: { addListener: (fn) => { listeners.click = fn; } },
      },
      alarms: { create: async (name, o) => { log.alarms.push([name, o]); }, onAlarm: { addListener: (fn) => { listeners.alarm = fn; } } },
      windows: {
        getLastFocused: async () => ({ id: 3, focused: t.focused, tabs: [{ active: false, url: 'chrome-extension://naru/conversation.html' }, { active: true, url: t.activeUrl }] }),
        update: async (id, o) => { log.windows.push([id, o]); },
      },
      tabs: {
        query: async (q) => t.openTabs.filter((x) => x.url === q.url),
        update: async (id, o) => { log.tabUpdates.push([id, o]); },
        create: async (o) => { log.tabsCreated.push(o); return { id: 99, windowId: 5 }; },
      },
      storage: session ? { session: { get: async (k) => ({ [k]: store[k] }), set: async (o) => { Object.assign(store, JSON.parse(JSON.stringify(o))); } } } : {},
    },
  };
  const api = async () => ({ status: 200, json: t.state });
  api.command = async (cmd) => {
    log.commands.push(cmd);
    if (cmd.type === 'ai_completion_sound_play' && completionSoundReply) return completionSoundReply;
    return { ok: true, error: '', revision: 1 };
  };
  api.subscribe = (onState) => { t.pushed = onState; return () => {}; };
  t.make = () => { const a = createAttention({ chrome: t.chrome, api, now: () => t.time, log: () => {} }); a.install(); return a; };
  return t;
}
const state = (tasks, agent) => ({ ok: true, revision: 1, ai: { workspace: { active_id: 'c9' }, tasks: { items: [], attention: { approval: false }, ...tasks }, agent: agent || {} } });
const pending = (id = 'ap1') => state(
  { attention: { approval: true, run_id: 'r1' }, items: [item({ status: 'waiting_approval' })] },
  { approval: { run_id: 'r1', approval_id: id, tool: 'navigate', destination_url: 'https://shop.example/cart', origin: 'https://shop.example' } },
);

test('approval pending while looking elsewhere: badge 1 (orange) and one notification', async () => {
  const t = harness(); const a = t.make();
  const done = await a.evaluate(pending());
  assert.deepEqual(done, { badge: true, approval: true, finished: false });
  assert.deepEqual(t.log.badge, ['1']); assert.deepEqual(t.log.color, ['#f57c00']);
  assert.equal(t.log.created.length, 1);
  const [id, opts] = t.log.created[0];
  assert.equal(id, 'naru-approval-ap1');
  assert.equal(opts.title, '나루: 승인이 필요합니다');
  assert.equal(opts.message, '기존 탭 이동 · shop.example');
  assert.equal(opts.iconUrl, 'chrome-extension://naru/notification-icon.png');
});

test('Naru not in the foreground counts as not looking, even on the conversation page or with the side panel', async () => {
  const t = harness({ activeUrl: 'chrome-extension://naru/conversation.html', focused: false }); const a = t.make();
  t.listeners.message({ type: 'naru:panel-visible' }, {}, () => {});
  await a.evaluate(pending());
  assert.equal(t.log.created.length, 1);
  const looking = harness({ activeUrl: 'chrome-extension://naru/conversation.html' }); const b = looking.make();
  await b.evaluate(pending());
  assert.equal(looking.log.created.length, 0);
});

test('the same approval notifies once, also across a service worker restart', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(pending()); await a.evaluate(pending()); await a.evaluate(pending());
  assert.equal(t.log.created.length, 1);
  const restarted = t.make();
  await restarted.evaluate(pending());
  assert.equal(t.log.created.length, 1, 'remembered in storage.session');
  assert.deepEqual(t.log.badge, ['1', '1']); // the new worker sets its badge again
  await restarted.evaluate(pending('ap2'));
  assert.equal(t.log.created.length, 2, 'a new approval notifies again');
});

test('looking at the conversation page or a fresh side panel suppresses the approval notice (badge stays)', async () => {
  const t = harness({ activeUrl: 'chrome-extension://naru/conversation.html' }); const a = t.make();
  await a.evaluate(pending());
  assert.equal(t.log.created.length, 0);
  assert.deepEqual(t.log.badge, ['1']);
  t.activeUrl = 'https://example.com/'; // looked away: the pending approval is announced now
  await a.evaluate(pending());
  assert.equal(t.log.created.length, 1);

  const p = harness(); const b = p.make();
  p.listeners.message({ type: 'naru:panel-visible' });
  await b.evaluate(pending());
  assert.equal(p.log.created.length, 0, 'panel visible within 5 s');
  p.time += 5001;
  await b.evaluate(pending());
  assert.equal(p.log.created.length, 1, 'panel report went stale');
});

test('badge clears and the approval notification is withdrawn when the approval is gone', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(pending());
  await a.evaluate(state({}));
  assert.deepEqual(t.log.badge, ['1', '']);
  assert.deepEqual(t.log.cleared, ['naru-approval-ap1']);
  await a.evaluate(state({}));
  assert.deepEqual(t.log.badge, ['1', ''], 'no repeated badge calls');
});

// A conversation of the v1 agent runtime that waits for the user (docs/CEF_R4_PERMISSIONS.md 3,
// docs/CEF_CUTOVER.md 2.2): which conversation, with what and for what in one line.
const waitingSession = (kind, id = 'w1', conversation = 'c7', text) => state(
  { attention: { approval: true, run_id: null, ...(text === undefined ? {} : { conversation_id: conversation, kind, text }), session: { conversation_id: conversation, suspension_id: id, kind } } },
);

test('a waiting v1 session is announced with the title of its kind and the line the core gives', async () => {
  for (const [kind, title, text] of [
    ['approval', '나루가 이 동작을 하도록 허용할까요?', '쓰기 D:\\자료\\보고서.txt'],
    ['action-confirmation', '확인이 필요합니다', '메일 보내기'],
    ['ask-user-question', '나루가 답을 기다립니다', '보고서를 어떤 형식으로 만들까요?'],
  ]) {
    const t = harness(); const a = t.make();
    const done = await a.evaluate(waitingSession(kind, 'w1', 'c7', text));
    assert.deepEqual(done, { badge: true, approval: true, finished: false }, kind);
    const [id, opts] = t.log.created[0];
    assert.equal(id, 'naru-approval-session:w1');
    assert.equal(opts.title, title);
    assert.equal(opts.message, text);
    assert.equal(opts.requireInteraction, true);
    const result = await a.onClicked(id);
    assert.equal(result.conversationId, 'c7');
  }
  // The conversation and the kind of the line count, also when `session` says less.
  const t = harness(); const a = t.make();
  await a.evaluate(state({ attention: { approval: true, run_id: null, conversation_id: 'c8', kind: 'ask-user-question', text: '  어느 쪽?  ', session: { suspension_id: 'w9' } } }));
  assert.equal(t.log.created[0][1].title, '나루가 답을 기다립니다');
  assert.equal(t.log.created[0][1].message, '어느 쪽?');
  assert.equal((await a.onClicked('naru-approval-session:w9')).conversationId, 'c8');
});

test('a waiting v1 session raises the badge and one notice by its kind, for its own conversation', async () => {
  for (const [kind, title, message] of [
    ['approval', '나루가 이 동작을 하도록 허용할까요?', '대화에서 허용하거나 거절해 주세요.'],
    ['action-confirmation', '확인이 필요합니다', '대화에서 행동을 확인하거나 취소해 주세요.'],
    ['ask-user-question', '나루가 답을 기다립니다', '대화에서 질문에 답해 주세요.'],
  ]) {
    const t = harness(); const a = t.make();
    const done = await a.evaluate(waitingSession(kind));
    assert.deepEqual(done, { badge: true, approval: true, finished: false }, kind);
    assert.deepEqual(t.log.badge, ['1']);
    const [id, opts] = t.log.created[0];
    assert.equal(id, 'naru-approval-session:w1');
    assert.equal(opts.title, title);
    assert.equal(opts.message, message);
    assert.equal(opts.requireInteraction, true);
    // The same question notifies once; clicking the notice selects the conversation that waits, not the one shown.
    await a.evaluate(waitingSession(kind));
    assert.equal(t.log.created.length, 1);
    const result = await a.onClicked(id);
    assert.equal(result.conversationId, 'c7');
    assert.deepEqual(t.log.commands, [{ type: 'ai_select_conversation', id: 'c7' }]);
  }
});

test('the next question of a session replaces the notice of the one before; an answered session clears badge and notice', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(waitingSession('approval', 'w1'));
  await a.evaluate(waitingSession('ask-user-question', 'w2'));
  assert.deepEqual(t.log.created.map(([id]) => id), ['naru-approval-session:w1', 'naru-approval-session:w2']);
  assert.deepEqual(t.log.cleared, ['naru-approval-session:w1']);
  await a.evaluate(state({}));
  assert.deepEqual(t.log.badge, ['1', '']);
  assert.deepEqual(t.log.cleared, ['naru-approval-session:w1', 'naru-approval-session:w2']);
});

test('a waiting v1 session is not announced while the user looks, and a broken session entry falls back to the old key', async () => {
  const looking = harness({ activeUrl: 'chrome-extension://naru/conversation.html' }); const a = looking.make();
  await a.evaluate(waitingSession('approval'));
  assert.deepEqual(looking.log.badge, ['1']);
  assert.equal(looking.log.created.length, 0);
  // An unknown kind is not a session notice: the state is handled as before the v1 runtime.
  const t = harness(); const b = t.make();
  await b.evaluate(waitingSession('something-else'));
  assert.equal(t.log.created[0][0], 'naru-approval-run:');
  assert.equal(t.log.created[0][1].title, '나루: 승인이 필요합니다');
  // The old structure keeps its own key and wording next to the new field.
  const old = harness(); const c = old.make();
  await c.evaluate(pending());
  assert.equal(old.log.created[0][0], 'naru-approval-ap1');
  assert.equal(old.log.created[0][1].message, '기존 탭 이동 · shop.example');
});

test('a finished run notifies once per run_id; errors get the error title', async () => {
  const t = harness(); const a = t.make();
  const done = (run_id, status, title = '작업') => state({ last_finished: { run_id, status, title, finished_at_ms: 1 }, items: [item({ run_id })] });
  await a.evaluate(done('r1', 'completed', '쇼핑 비교'));
  await a.evaluate(done('r1', 'completed', '쇼핑 비교'));
  assert.equal(t.log.created.length, 1);
  assert.equal(t.log.created[0][1].title, '나루: 작업이 끝났습니다');
  assert.equal(t.log.created[0][1].message, '쇼핑 비교');
  await a.evaluate(done('r2', 'failed'));
  assert.equal(t.log.created[1][1].title, '나루: 오류로 끝났습니다');
  await a.evaluate(done('r3', 'cancelled'));
  assert.equal(t.log.created.length, 2, 'cancelled by the user is not announced');
  await t.make().evaluate(done('r2', 'failed'));
  assert.equal(t.log.created.length, 2, 'not repeated after a restart');
});

test('a finished run of the v1 runtime names its conversation; a routine run is left to the routine notice', async () => {
  const t = harness(); const a = t.make();
  const done = (over = {}, routines) => {
    const s = state({ last_finished: { run_id: 'v1-run', conversation_id: 'c5', status: 'completed', title: '고래 이야기', finished_at_ms: 500, ...over },
      items: [{ conversation_id: 'c5', title: '고래 이야기', status: 'idle', updated_at_ms: 500, provider: 'openai-codex', model: 'm' }] });
    if (routines) s.ai.routines = routines;
    return s;
  };
  await a.evaluate(done());
  await a.evaluate(done());
  assert.equal(t.log.created.length, 1);
  const [id, opts] = t.log.created[0];
  assert.equal(id, 'naru-finished-v1-run');
  assert.equal(opts.title, '나루: 작업이 끝났습니다');
  assert.equal(opts.message, '고래 이야기');
  // The click goes to the conversation of the run, not to the one shown (c9).
  assert.equal((await a.onClicked(id)).conversationId, 'c5');
  await a.evaluate(done({ run_id: 'v1-run2', status: 'failed' }));
  assert.equal(t.log.created[1][1].title, '나루: 오류로 끝났습니다');
  await a.evaluate(done({ run_id: 'v1-run3', status: 'cancelled' }));
  assert.equal(t.log.created.length, 2, 'stopped by the user is not announced');
  // The run of a routine: only the routine is announced.
  const routineDone = { items: [], last_finished: { routine_id: 'r1', name: '아침 요약', status: 'completed', finished_at_ms: 600, conversation_id: 'c5' } };
  await a.evaluate(done({ run_id: 'v1-run4', finished_at_ms: 590 }, routineDone));
  assert.deepEqual(t.log.created.slice(2).map(([noticeId]) => noticeId), ['naru-routine-r1-600']);
});

test('a run that ends while the user is looking is consumed silently', async () => {
  const t = harness({ activeUrl: 'chrome-extension://naru/conversation.html' }); const a = t.make();
  const s = state({ last_finished: { run_id: 'r1', status: 'completed', title: 't', finished_at_ms: 1 } });
  await a.evaluate(s);
  t.activeUrl = 'https://example.com/';
  await a.evaluate(s);
  assert.equal(t.log.created.length, 0);
});

test('works without storage.session (in-memory fallback) and ignores a broken state', async () => {
  const t = harness({ session: false }); const a = t.make();
  await a.evaluate(pending()); await a.evaluate(pending());
  assert.equal(t.log.created.length, 1);
  assert.deepEqual(await a.evaluate({}), { badge: false, approval: false, finished: false });
});

test('alarm wake path: start() creates the 30 s alarm, the alarm fetches state once, the long poll feeds the same logic', async () => {
  const t = harness(); const a = t.make();
  t.state = pending();
  await a.start();
  assert.deepEqual(t.log.alarms, [['naru-attention', { periodInMinutes: 5 }]]);
  assert.equal(t.log.created.length, 1);
  t.state = state({});
  t.listeners.alarm({ name: 'other' });
  await flush();
  assert.deepEqual(t.log.badge, ['1']); // other alarms ignored
  t.listeners.alarm({ name: 'naru-attention' });
  await flush(); await flush();
  assert.deepEqual(t.log.badge, ['1', '']);
  t.pushed(pending('ap7')); await flush(); await flush();
  assert.equal(t.log.created.length, 2);
});

test('notification click selects the conversation, focuses its tab and window, clears the notice', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(pending());
  t.openTabs.push({ id: 31, windowId: 8, url: 'chrome-extension://naru/conversation.html' });
  const result = await a.onClicked('naru-approval-ap1');
  assert.deepEqual(result, { conversationId: 'c1', reused: true });
  assert.deepEqual(t.log.commands, [{ type: 'ai_select_conversation', id: 'c1' }]);
  assert.deepEqual(t.log.tabUpdates, [[31, { active: true }]]);
  assert.deepEqual(t.log.windows, [[8, { focused: true }]]);
  assert.deepEqual(t.log.cleared, ['naru-approval-ap1']);
});

test('notification click through the installed listener opens the conversation page when no tab shows it', async () => {
  const t = harness(); await t.make().evaluate(pending());
  t.make(); // a restarted worker re-registers its listeners
  t.listeners.click('naru-approval-ap1');
  await flush(); await flush(); await flush();
  assert.deepEqual(t.log.tabsCreated, [{ url: 'chrome-extension://naru/conversation.html' }]);
  assert.deepEqual(t.log.windows, [[5, { focused: true }]]);
  assert.deepEqual(t.log.commands, [{ type: 'ai_select_conversation', id: 'c1' }]);
});

test('click on an unknown notification still shows the conversation page without selecting', async () => {
  const t = harness(); const a = t.make();
  const result = await a.onClicked('naru-finished-zzz');
  assert.equal(result.conversationId, null);
  assert.deepEqual(t.log.commands, []);
  assert.equal(t.log.tabsCreated.length, 1);
});

test('a routine read run that ends as a task notifies once, as the routine', async () => {
  const t = harness(); const a = t.make();
  const finished = { ok: true, revision: 2, ai: {
    workspace: { active_id: 'other' },
    tasks: { items: [item({ run_id: 'run9', conversation_id: 'c9', status: 'completed' })], attention: { approval: false },
      last_finished: { run_id: 'run9', status: 'completed', title: '아침 조사', finished_at_ms: 5000 } },
    routines: { items: [], last_finished: { routine_id: 'r1', name: '아침 조사', status: 'completed', finished_at_ms: 5100, conversation_id: 'c9' } },
    agent: {} } };
  await a.evaluate(finished);
  assert.equal(t.log.created.length, 1);
  assert.match(t.log.created[0][1].title, /루틴 '아침 조사'/);
});
// ---- the tools of the list of conversations (docs/CEF_R11_TASKS.md 3) ---------------------------------------

const titles = (root) => D.byRole(root, 'task-open').map((el) => el.textContent);
const many = () => [
  sessionItem({ conversation_id: 'a', title: '고래 이야기', status: 'idle', updated_at_ms: 3000 }),
  sessionItem({ conversation_id: 'b', title: '쓰는 중인 보고서', status: 'running', updated_at_ms: 5000 }),
  sessionItem({ conversation_id: 'c', title: '승인을 기다림', status: 'suspended', updated_at_ms: 4000 }),
  sessionItem({ conversation_id: 'd', title: '실패한 일', status: 'errored', updated_at_ms: 2000 }),
  sessionItem({ conversation_id: 'e', title: '중단한 고래 조사', status: 'interrupted', updated_at_ms: 1000 }),
];

test('agent core: the conversations are listed newest first, and the order can be turned', async () => {
  const { root } = mount('tasks', withSessions(many()));
  assert.equal(D.one(root, 'tasks-tools').hidden, false);
  assert.deepEqual(titles(root), ['쓰는 중인 보고서', '승인을 기다림', '고래 이야기', '실패한 일', '중단한 고래 조사']);
  assert.equal(D.one(root, 'tasks-order').textContent, '새것 먼저');
  await D.one(root, 'tasks-order').click();
  assert.equal(D.one(root, 'tasks-order').textContent, '오래된 것 먼저');
  assert.deepEqual(titles(root), ['중단한 고래 조사', '실패한 일', '고래 이야기', '승인을 기다림', '쓰는 중인 보고서']);
});

test('agent core: the status filter keeps running, failed, waiting or finished conversations', async () => {
  const { root } = mount('tasks', withSessions(many()));
  const filters = D.byRole(root, 'tasks-filter');
  assert.deepEqual(filters.map((b) => [b.textContent, b.attributes['aria-checked']]), [['전체', 'true'], ['실행 중', 'false'], ['실패', 'false'], ['검토 필요', 'false'], ['완료', 'false']]);
  const pick = async (status) => { await filters.find((b) => b.attributes['data-status'] === status).click(); return titles(root); };
  assert.deepEqual(await pick('running'), ['쓰는 중인 보고서']);
  assert.deepEqual(await pick('failed'), ['실패한 일']);
  assert.deepEqual(await pick('review'), ['승인을 기다림']);
  assert.deepEqual(await pick('done'), ['고래 이야기']);
  assert.equal(filters[4].attributes['aria-checked'], 'true');
  assert.equal(filters[0].attributes['aria-checked'], 'false');
  // a stopped conversation is under "전체" only
  assert.equal((await pick('all')).includes('중단한 고래 조사'), true);
});

test('agent core: the search waits 300 ms worth of typing and looks in the titles; nothing found says so', async () => {
  const { root, win } = mount('tasks', withSessions(many()));
  const search = D.one(root, 'tasks-search');
  search.value = '고';
  await search.fire('input');
  search.value = '고래';
  await search.fire('input');
  assert.equal(titles(root).length, 5, 'not before the wait is over');
  win.runTimers();
  assert.deepEqual(titles(root), ['고래 이야기', '중단한 고래 조사']);
  // with a status
  await D.byRole(root, 'tasks-filter').find((b) => b.attributes['data-status'] === 'done').click();
  assert.deepEqual(titles(root), ['고래 이야기']);
  search.value = '없는 말';
  await search.fire('input');
  win.runTimers();
  assert.deepEqual(titles(root), []);
  assert.equal(D.one(root, 'tasks-empty').hidden, false);
  assert.equal(D.one(root, 'tasks-empty').textContent, '조건에 맞는 대화가 없습니다.');
  assert.equal(D.one(root, 'tasks-tools').hidden, false, 'the tools stay, so the words can be taken back');
});

test('agent core: thirty conversations at a time, and "더 보기" shows thirty more', async () => {
  const lots = Array.from({ length: 70 }, (_, i) => sessionItem({ conversation_id: `s${i}`, title: `대화 ${i}`, updated_at_ms: 100000 - i }));
  const { root } = mount('tasks', withSessions(lots));
  assert.equal(titles(root).length, 30);
  assert.equal(D.one(root, 'tasks-more').hidden, false);
  await D.one(root, 'tasks-more').click();
  assert.equal(titles(root).length, 60);
  await D.one(root, 'tasks-more').click();
  assert.equal(titles(root).length, 70);
  assert.equal(D.one(root, 'tasks-more').hidden, true);
  assert.equal(titles(root)[0], '대화 0');
});

test('agent core: the view turns between list and cards; runs of the old structure have no tools', async () => {
  const { root } = mount('tasks', withSessions(many()));
  const list = D.one(root, 'tasks-list');
  assert.equal(list.className, 'task-list');
  assert.equal(D.one(root, 'tasks-view').textContent, '카드로');
  await D.one(root, 'tasks-view').click();
  assert.equal(list.className, 'task-list task-list--cards');
  assert.equal(D.one(root, 'tasks-view').textContent, '목록으로');
  assert.equal(titles(root).length, 5);
  const old = mount('tasks', withTasks([item(), item({ run_id: 'r2', title: '둘' })]));
  assert.equal(D.one(old.root, 'tasks-tools').hidden, true);
  assert.equal(D.one(old.root, 'tasks-more').hidden, true);
  assert.equal(D.byRole(old.root, 'task-open').length, 2);
});

// ---- notices follow the notification settings of the account (docs/CEF_R11_TASKS.md 2) -----------------------

const withSettings = (json, settings) => ({ ...json, ai: { ...json.ai, agent_settings: { default_permission_mode: 'guard', ...settings } } });

test('needs-attention notices can be turned off: the badge stays, no notice is made', async () => {
  const t = harness(); const a = t.make();
  const result = await a.evaluate(withSettings(pending('ap7'), { notify_needs_attention: false }));
  assert.equal(result.badge, true);
  assert.equal(result.approval, false);
  assert.equal(t.log.created.length, 0);
  // on again (and a core that says nothing counts as on)
  await a.evaluate(withSettings(pending('ap7'), { notify_needs_attention: true }));
  assert.equal(t.log.created.length, 1);
  const other = harness(); const b = other.make();
  await b.evaluate(pending('ap8'));
  assert.equal(other.log.created.length, 1);
});

test('completion notices can be turned off, and the completion sound alone', async () => {
  const done = (run_id, status = 'completed') => state({ last_finished: { run_id, status, title: '쇼핑 비교', finished_at_ms: 1 }, items: [item({ run_id })] });
  const off = harness(); const a = off.make();
  await a.evaluate(withSettings(done('r1'), { notify_task_completions: false }));
  await a.evaluate(withSettings(done('r2', 'failed'), { notify_task_completions: false }));
  assert.equal(off.log.created.length, 0);
  // not announced later either: the run was seen while the setting was off
  await a.evaluate(withSettings(done('r1'), { notify_task_completions: true }));
  assert.equal(off.log.created.length, 0);
  // the sound: a silent notice
  const quiet = harness(); const b = quiet.make();
  await b.evaluate(withSettings(done('r3'), { completion_sound: false }));
  assert.equal(quiet.log.created.length, 1);
  assert.equal(quiet.log.created[0][1].silent, true);
  const loud = harness(); const c = loud.make();
  await c.evaluate(withSettings(done('r4'), {}));
  assert.equal('silent' in loud.log.created[0][1], false);
});

test('a routine is announced only when the account and the routine both want it', async () => {
  const finished = (settings, notifications) => ({ ok: true, revision: 2, ai: {
    workspace: { active_id: 'other' }, agent_settings: { default_permission_mode: 'guard', ...settings },
    tasks: { items: [], attention: { approval: false }, last_finished: null },
    routines: { items: [], last_finished: { routine_id: 'r1', name: '아침 조사', status: 'completed', finished_at_ms: 5100, conversation_id: 'c9', ...(notifications === undefined ? {} : { notifications }) } },
    agent: {} } });
  const made = async (settings, notifications) => { const t = harness(); await t.make().evaluate(finished(settings, notifications)); return t.log.created.length; };
  assert.equal(await made({}, undefined), 1);
  assert.equal(await made({}, true), 1);
  assert.equal(await made({ notify_routine_completions: false }, true), 0);
  assert.equal(await made({}, false), 0);
  assert.equal(await made({ notify_routine_completions: false }, false), 0);
  // the task switch does not silence routines, and the routine switch does not silence tasks
  assert.equal(await made({ notify_task_completions: false }, true), 1);
});

// ---- what the core says of a conversation besides its title (docs/CEF_R11_TASKS.md 3) -------------------------

test('agent core: a row shows the start of the last answer, on one line and a hundred characters at most', () => {
  const long = '가'.repeat(150);
  const { root } = mount('tasks', withSessions([
    sessionItem({ conversation_id: 'a', title: '고래', preview: '고래는  포유류입니다.\n새끼를 낳습니다.', updated_at_ms: 3 }),
    sessionItem({ conversation_id: 'b', title: '긴 답', preview: long, updated_at_ms: 2 }),
    sessionItem({ conversation_id: 'c', title: '답 없음', updated_at_ms: 1 }),
  ]));
  const previews = D.byRole(root, 'task-preview');
  assert.deepEqual(previews.map((el) => el.textContent), ['고래는 포유류입니다. 새끼를 낳습니다.', '가'.repeat(100)]);
  assert.equal(previews[0].attributes.dir, 'auto');
  assert.equal(titles(root).length, 3, 'a conversation without an answer has a row without the line');
});

test('agent core: the search looks in the previews too', async () => {
  const { root, win } = mount('tasks', withSessions([
    sessionItem({ conversation_id: 'a', title: '첫 대화', preview: '고래는 포유류입니다.', updated_at_ms: 2 }),
    sessionItem({ conversation_id: 'b', title: '둘째 대화', preview: '상어는 어류입니다.', updated_at_ms: 1 }),
  ]));
  const search = D.one(root, 'tasks-search');
  search.value = '포유류';
  await search.fire('input');
  win.runTimers();
  assert.deepEqual(titles(root), ['첫 대화']);
});

test('agent core: runs of routines are kept out of the list, and "루틴 실행" shows them instead', async () => {
  const items = [
    sessionItem({ conversation_id: 'a', title: '내 대화', updated_at_ms: 3 }),
    sessionItem({ conversation_id: 'b', title: '아침 점검', routine: true, updated_at_ms: 2 }),
    sessionItem({ conversation_id: 'c', title: '아침 점검', routine: true, status: 'errored', updated_at_ms: 1 }),
  ];
  const { root, api } = mount('tasks', withSessions(items));
  const toggle = D.one(root, 'tasks-routines');
  assert.equal(toggle.hidden, false);
  assert.equal(toggle.textContent, '루틴 실행');
  assert.equal(toggle.attributes['aria-pressed'], 'false');
  assert.deepEqual(titles(root), ['내 대화']);
  assert.equal(D.byRole(root, 'task-routine').length, 0);
  await toggle.click();
  assert.equal(toggle.attributes['aria-pressed'], 'true');
  assert.deepEqual(titles(root), ['아침 점검', '아침 점검']);
  assert.deepEqual(D.byRole(root, 'task-routine').map((el) => el.textContent), ['루틴', '루틴']);
  // the status filter goes on working
  await D.byRole(root, 'tasks-filter').find((b) => b.attributes['data-status'] === 'failed').click();
  assert.equal(titles(root).length, 1);
  // the last run of a routine goes away: the list is the conversations of the user again
  api.push(withSessions([items[0]]));
  assert.equal(D.one(root, 'tasks-routines').hidden, true);
  await D.byRole(root, 'tasks-filter').find((b) => b.attributes['data-status'] === 'all').click();
  assert.deepEqual(titles(root), ['내 대화']);
  // without a run of a routine there is no switch
  const plain = mount('tasks', withSessions([items[0]]));
  assert.equal(D.one(plain.root, 'tasks-routines').hidden, true);
});

test('agent core: a new run of a routine filed under a project shows that project and follows its switch; the run itself is in no project', async () => {
  const ai = withSessions([
    sessionItem({ conversation_id: 'a', title: '연구 대화', project_id: 'p1', updated_at_ms: 4 }),
    sessionItem({ conversation_id: 'b', title: '아침 점검', routine: true, routine_project_id: 'p2', updated_at_ms: 3 }),
    sessionItem({ conversation_id: 'c', title: '아침 점검', routine: true, updated_at_ms: 2 }),
    sessionItem({ conversation_id: 'd', title: '여행 대화', project_id: 'p2', updated_at_ms: 1 }),
  ]);
  ai.workspace.projects = [{ id: 'p1', name: '연구' }, { id: 'p2', name: '여행' }];
  const { root, api } = mount('tasks', ai);
  const chips = () => D.byRole(root, 'tasks-project');
  // The runs are behind their switch as before; the user's conversations keep to their own project.
  assert.deepEqual(titles(root), ['연구 대화', '여행 대화']);
  await chips()[1].click();
  assert.deepEqual(titles(root), ['여행 대화']);
  await chips()[1].click();
  await D.one(root, 'tasks-routines').click();
  assert.deepEqual(titles(root), ['아침 점검', '아침 점검']);
  assert.deepEqual(D.byRole(root, 'task-routine-project').map((el) => [el.textContent, el.attributes['data-project']]), [['여행', 'p2']]);
  await chips()[1].click();
  assert.equal(titles(root).length, 1, 'only the run filed under 여행 stays');
  await chips()[1].click();
  await chips()[0].click();
  assert.deepEqual(titles(root), [], 'no run is filed under 연구');
  // The project goes away (or is put away, which the core reports by leaving routine_project_id out): no badge.
  await chips()[0].click();
  const next = JSON.parse(JSON.stringify(ai));
  delete next.tasks.items[1].routine_project_id;
  next.workspace.projects = [{ id: 'p1', name: '연구' }];
  api.push(next);
  assert.equal(D.byRole(root, 'task-routine-project').length, 0);
  assert.equal(titles(root).length, 2);
});

test('agent core: a project switch for each project; none pressed shows everything, several add up', async () => {
  const ai = withSessions([
    sessionItem({ conversation_id: 'a', title: '연구 대화', project_id: 'p1', updated_at_ms: 3 }),
    sessionItem({ conversation_id: 'b', title: '여행 대화', project_id: 'p2', updated_at_ms: 2 }),
    sessionItem({ conversation_id: 'c', title: '그냥 대화', project_id: null, updated_at_ms: 1 }),
  ]);
  ai.workspace.projects = [{ id: 'p1', name: '연구' }, { id: 'p2', name: '여행' }];
  const { root, api } = mount('tasks', ai);
  const chips = () => D.byRole(root, 'tasks-project');
  assert.equal(D.one(root, 'tasks-projects').hidden, false);
  assert.equal(D.one(root, 'tasks-projects').attributes['aria-label'], '프로젝트');
  assert.deepEqual(chips().map((b) => [b.textContent, b.attributes['aria-pressed']]), [['연구', 'false'], ['여행', 'false']]);
  assert.equal(titles(root).length, 3);
  await chips()[0].click();
  assert.deepEqual(chips().map((b) => b.attributes['aria-pressed']), ['true', 'false']);
  assert.deepEqual(titles(root), ['연구 대화']);
  await chips()[1].click();
  assert.deepEqual(titles(root), ['연구 대화', '여행 대화']);
  await chips()[0].click();
  assert.deepEqual(titles(root), ['여행 대화']);
  // a project that is deleted takes its switch and its choice with it
  const next = JSON.parse(JSON.stringify(ai));
  next.workspace.projects = [{ id: 'p1', name: '연구' }];
  api.push(next);
  assert.deepEqual(chips().map((b) => [b.textContent, b.attributes['aria-pressed']]), [['연구', 'false']]);
  assert.equal(titles(root).length, 3);
  // no project, no switches
  const none = withSessions([sessionItem()]);
  none.workspace.projects = [];
  assert.equal(D.one(mount('tasks', none).root, 'tasks-projects').hidden, true);
});

test('a finished run says the start of its answer under the title of the conversation; a failed one names the conversation', async () => {
  const t = harness(); const a = t.make();
  const done = (over = {}, preview = '고래는 포유류입니다. 새끼를 낳습니다.') => state({
    last_finished: { run_id: 'p-run', conversation_id: 'c5', status: 'completed', title: '고래 이야기', finished_at_ms: 500, ...over },
    items: [{ conversation_id: 'c5', title: '고래 이야기', status: 'idle', updated_at_ms: 500, provider: 'openai-codex', model: 'm', preview, project_id: null, routine: false }],
  });
  await a.evaluate(done());
  assert.deepEqual([t.log.created[0][1].title, t.log.created[0][1].message], ['고래 이야기', '고래는 포유류입니다. 새끼를 낳습니다.']);
  await a.evaluate(done({ run_id: 'p-run2', status: 'failed' }));
  assert.deepEqual([t.log.created[1][1].title, t.log.created[1][1].message], ['나루: 오류로 끝났습니다', '고래 이야기']);
  await a.evaluate(done({ run_id: 'p-run3' }, ''));
  assert.deepEqual([t.log.created[2][1].title, t.log.created[2][1].message], ['나루: 작업이 끝났습니다', '고래 이야기'], 'a run without an answer to show');
  // the run of a routine: the name of the routine over the start of what the run answered
  const s = done({ run_id: 'p-run4', finished_at_ms: 590 }, '오늘 새 소식은 없습니다.');
  s.ai.routines = { items: [], last_finished: { routine_id: 'r1', name: '아침 요약', status: 'completed', finished_at_ms: 600, conversation_id: 'c5', notifications: true } };
  await a.evaluate(s);
  const [id, opts] = t.log.created[3];
  assert.equal(id, 'naru-routine-r1-600');
  assert.deepEqual([opts.title, opts.message], ["나루: 루틴 '아침 요약'이 끝났습니다", '오늘 새 소식은 없습니다.']);
});

// ---- unread conversations and the notice an agent asks for (docs/CEF_R11_TASKS.md 3 and 5) -------------------

test('agent core: an unread conversation has a dot before its title, in the list and on the new tab', () => {
  const items = [
    sessionItem({ conversation_id: 'a', title: '새 답이 있음', unread: true, updated_at_ms: 2 }),
    sessionItem({ conversation_id: 'b', title: '다 읽음', unread: false, updated_at_ms: 1 }),
  ];
  const { root } = mount('tasks', withSessions(items));
  const dots = D.byRole(root, 'task-unread');
  assert.equal(dots.length, 1);
  assert.equal(dots[0].attributes['aria-label'], '읽지 않음');
  assert.equal(D.byRole(root, 'task-open')[0].children[0], dots[0], 'the dot comes before the title');
  assert.equal(V.normalizeTasks({ items: [sessionItem()] }).items[0].unread, false, 'a core that does not say has nothing unread');
  const tab = mount('newtab', withSessions(items));
  assert.equal(D.byRole(tab.root, 'recent-unread').length, 1);
});

test('the conversation page says the conversation was seen: once for each change, and only while it is shown', async () => {
  const unread = (over = {}) => {
    const ai = withSessions([sessionItem({ conversation_id: 'c1', unread: true, updated_at_ms: 10, ...over })]);
    ai.workspace.active_id = 'c1';
    return ai;
  };
  const doc = D.makeDoc(); const api = D.fakeApi(); const chrome = D.fakeChrome(); const win = D.fakeWin();
  doc.visibilityState = 'hidden';
  P.PAGES.conversation({ doc, win, chrome, api });
  api.commands.length = 0;
  const reads = () => api.commands.filter((c) => c.type === 'ai_conversation_read');
  api.push(unread());
  await flush();
  assert.deepEqual(reads(), [], 'a page that is not shown has seen nothing');
  doc.visibilityState = 'visible';
  api.push(unread());
  await flush();
  assert.deepEqual(reads(), [{ type: 'ai_conversation_read', id: 'c1' }]);
  api.push(unread());
  await flush();
  assert.equal(reads().length, 1, 'not again for the same state of the conversation');
  api.push(unread({ updated_at_ms: 20 }));
  await flush();
  assert.equal(reads().length, 2, 'again when the conversation changed');
  api.push(unread({ updated_at_ms: 30, unread: false }));
  await flush();
  assert.equal(reads().length, 2, 'nothing to say about a conversation that is read');
  // another conversation is the one shown: its own entry decides
  const other = unread({ updated_at_ms: 40 });
  other.workspace.active_id = 'c2';
  api.push(other);
  await flush();
  assert.equal(reads().length, 2);
});

const noticeState = (request, activeId = 'c9') => {
  const s = state({});
  s.ai.workspace.active_id = activeId;
  s.ai.notice_request = request;
  return s;
};
const asked = { id: 'n1', conversation_id: 'c5', title: '작업 완료', message: '보고서를 다 썼습니다.', require_interaction: false, silent: false };

test('a notice the agent asks for is shown once and the core is told; the click opens its conversation', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(noticeState(asked));
  await a.evaluate(noticeState(asked));
  assert.equal(t.log.created.length, 1);
  const [id, opts] = t.log.created[0];
  assert.equal(id, 'naru-agent-n1');
  assert.deepEqual([opts.title, opts.message, opts.requireInteraction, opts.silent], ['작업 완료', '보고서를 다 썼습니다.', undefined, undefined]);
  assert.deepEqual(t.log.commands, [{ type: 'ai_notice_result', id: 'n1', shown: true }]);
  assert.equal((await a.onClicked(id)).conversationId, 'c5');
  // what the agent asked of the notice is passed on
  await a.evaluate(noticeState({ ...asked, id: 'n2', require_interaction: true, silent: true }));
  assert.deepEqual([t.log.created[1][1].requireInteraction, t.log.created[1][1].silent], [true, true]);
  // answered requests are remembered across a restart of the worker
  const restarted = t.make();
  await restarted.evaluate(noticeState(asked));
  assert.equal(t.log.created.length, 2);
});

test('a notice is skipped while the user looks at that conversation, and the core is told why', async () => {
  const t = harness({ activeUrl: 'chrome-extension://naru/conversation.html' }); const a = t.make();
  await a.evaluate(noticeState(asked, 'c5'));
  assert.equal(t.log.created.length, 0);
  assert.deepEqual(t.log.commands, [{ type: 'ai_notice_result', id: 'n1', shown: false, reason: 'the user is looking at this conversation' }]);
  // looking at another conversation is not looking at this one
  await a.evaluate(noticeState({ ...asked, id: 'n2' }, 'c9'));
  assert.equal(t.log.created.length, 1);
  assert.deepEqual(t.log.commands[1], { type: 'ai_notice_result', id: 'n2', shown: true });
  // a request without its texts is answered, not shown
  await a.evaluate(noticeState({ id: 'n3', conversation_id: 'c5', title: '', message: 'x' }, 'c9'));
  assert.equal(t.log.created.length, 1);
  assert.equal(t.log.commands[2].shown, false);
});

test('a routine with a home conversation is not announced: the end of the turn in its home is the announcement', async () => {
  const t = harness(); const a = t.make();
  const finished = (over) => { const s = state({}); s.ai.routines = { items: [], last_finished: { routine_id: 'r1', name: '아침 요약', status: 'completed', finished_at_ms: 600, conversation_id: 'c5', notifications: true, ...over } }; return s; };
  await a.evaluate(finished({ home_conversation_id: 'h1', delivered: true }));
  await a.evaluate(finished({ home_conversation_id: 'h1', delivered: false, finished_at_ms: 700 }));
  assert.equal(t.log.created.length, 0);
  // a routine without a home is announced as before
  await a.evaluate(finished({ finished_at_ms: 800, home_conversation_id: null }));
  assert.deepEqual(t.log.created.map(([id]) => id), ['naru-routine-r1-800']);
});

test('completion sound plays once only for an eligible completion, with a Windows fallback', async () => {
  const variants = [
    { name: 'custom', playReply: { ok: true, played: true }, called: true, silent: true },
    { name: 'playback failure', playReply: { ok: true, played: false }, called: true, silent: undefined },
    { name: 'command failure', playReply: { ok: false }, called: true, silent: undefined },
    { name: 'disabled', completion_sound: false, called: false, silent: true },
    { name: 'default', completion_sound_file: undefined, called: false, silent: undefined },
  ];
  for (const v of variants) {
    const t = harness({ completionSoundReply: v.playReply });
    const a = t.make();
    const completed = state({ last_finished: { run_id: 'done-custom', status: 'completed', title: '결과' } });
    completed.ai.agent_settings = { completion_sound_file: '개인 소리.wav', ...v };
    await a.evaluate(completed);
    await a.evaluate(completed);
    assert.equal(t.log.created.length, 1, v.name);
    assert.equal(t.log.created[0][1].silent, v.silent, v.name);
    assert.equal(t.log.commands.filter((cmd) => cmd.type === 'ai_completion_sound_play').length, v.called ? 1 : 0, v.name);
  }

  const t = harness({ activeUrl: 'chrome-extension://naru/conversation.html' });
  const a = t.make();
  const completed = state({ last_finished: { run_id: 'watched', status: 'completed' } });
  completed.ai.agent_settings = { completion_sound_file: '개인 소리.wav' };
  await a.evaluate(completed);
  assert.deepEqual(t.log.created, []);
  assert.deepEqual(t.log.commands, []);

  const rt = harness({ completionSoundReply: { ok: true, played: true } });
  const b = rt.make();
  const routine = state({});
  routine.ai.agent_settings = { completion_sound_file: '개인 소리.wav' };
  routine.ai.routines = { last_finished: { routine_id: 'daily', finished_at_ms: 2000, status: 'completed' } };
  await b.evaluate(routine);
  assert.equal(rt.log.created[0][1].silent, true);
  assert.deepEqual(rt.log.commands, [{ type: 'ai_completion_sound_play' }]);
});

test('notification click targets a normal non-incognito window or creates one', async () => {
  const makeChrome = ({ lastFocused, allWindows }) => {
    const log = { tabsCreated: [], winsCreated: [], focused: [], cleared: [] };
    const mem = new Map([['naru.notices', { notices: { n1: 'c1' }, seen: {} }]]);
    return {
      log,
      chrome: {
        runtime: { getURL: (p) => 'chrome-extension://naru/' + p },
        storage: { session: { get: async (k) => ({ [k]: mem.get(k) }), set: async (obj) => Object.entries(obj).forEach(([k, v]) => mem.set(k, v)) } },
        notifications: { clear: async (id) => { log.cleared.push(id); return true; }, onClicked: { addListener() {} }, onClosed: { addListener() {} } },
        tabs: {
          query: async () => [],
          update: async () => ({}),
          create: async (opts) => { log.tabsCreated.push(opts); return { id: 10, windowId: opts.windowId }; },
        },
        windows: {
          getLastFocused: async () => lastFocused,
          getAll: async () => allWindows,
          create: async (opts) => { log.winsCreated.push(opts); return { id: 88 }; },
          update: async (id, opts) => { log.focused.push([id, opts]); },
        },
      },
    };
  };
  const api = { command: async () => ({ ok: true }) };
  const normalCase = makeChrome({ lastFocused: { id: 9, type: 'normal', incognito: false }, allWindows: [] });
  await createAttention({ chrome: normalCase.chrome, api }).onClicked('n1');
  assert.deepEqual(normalCase.log.tabsCreated, [{ windowId: 9, url: 'chrome-extension://naru/conversation.html', active: true }]);
  assert.deepEqual(normalCase.log.focused, [[9, { focused: true }]]);

  const noNormalCase = makeChrome({
    lastFocused: { id: 1, type: 'normal', incognito: true },
    allWindows: [{ id: 1, type: 'normal', incognito: true }, { id: 2, type: 'popup', incognito: false }],
  });
  await createAttention({ chrome: noNormalCase.chrome, api }).onClicked('n1');
  assert.deepEqual(noNormalCase.log.tabsCreated, []);
  assert.deepEqual(noNormalCase.log.winsCreated, [{ url: 'chrome-extension://naru/conversation.html', type: 'normal', focused: true, incognito: false }]);
  assert.deepEqual(noNormalCase.log.focused, [[88, { focused: true }]]);
});

test('notification click falls back to /v1/frame open_naru_page when Alloy frameless window has no Chrome window', async () => {
  const cleared = [];
  const frameCalls = [];
  const chrome = {
    runtime: { getURL: (p) => 'chrome-extension://naru/' + p },
    storage: { session: { get: async () => ({ 'naru.attention': { approvals: [], finished: [], answered: [], notices: { 'n-alloy': 'c7' }, approvalNotice: '' } }), set: async () => {} } },
    notifications: { clear: async (id) => { cleared.push(id); return true; }, onClicked: { addListener() {} } },
    tabs: {
      query: async () => [],
      update: async () => ({}),
      create: async () => { throw new Error('No current window'); },
    },
    windows: {
      getLastFocused: async () => null,
      getAll: async () => [],
    },
  };
  const api = async (method, urlPath, body) => {
    frameCalls.push({ method, urlPath, body });
    return { status: 200, ok: true, json: { ok: true } };
  };
  api.command = async () => ({ ok: true });
  const res = await createAttention({ chrome, api }).onClicked('n-alloy');
  assert.equal(res.conversationId, 'c7');
  assert.deepEqual(frameCalls, [{ method: 'POST', urlPath: '/v1/frame', body: { action: 'open_naru_page', page: 'conversation.html' } }]);
  assert.deepEqual(cleared, ['n-alloy']);
});
