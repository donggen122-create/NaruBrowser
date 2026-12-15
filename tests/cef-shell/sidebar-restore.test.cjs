'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const D = require('./fake-dom.cjs');
const V = require('../../cef-host/extension/ai-view.js');
const F = require('../../cef-host/extension/shell-frame.js');

const settled = () => new Promise((resolve) => setImmediate(resolve));
const event = () => {
  const listeners = new Set();
  return {
    listeners,
    addListener(fn) { listeners.add(fn); },
    removeListener(fn) { listeners.delete(fn); },
    emit(...args) { for (const fn of listeners) fn(...args); },
  };
};

// Local fixtures only: a fake chrome.tabs (one window) and an optional fake chrome.sessions.
function mount({ sessions = true, closed = [] } = {}) {
  const doc = D.makeDoc();
  const win = D.fakeWin();
  const api = D.fakeApi();
  const ctrl = V.createController({ api });
  ctrl.start();
  const chrome = D.fakeChrome();
  const chat = { id: 4, windowId: 1, index: 0, title: '나루 대화', active: true };
  Object.assign(chrome.tabs, {
    getCurrent: async () => ({ ...chat }),
    query: async () => [{ ...chat }],
    get: async () => ({ ...chat }),
  });
  for (const name of ['onCreated', 'onUpdated', 'onRemoved', 'onActivated', 'onMoved', 'onAttached', 'onDetached', 'onReplaced']) chrome.tabs[name] = event();
  const state = { closed, restored: [], fail: false, result: null, calls: 0, queryOptions: null };
  if (sessions) {
    chrome.sessions = {
      onChanged: event(),
      getRecentlyClosed: async (options) => {
        state.calls += 1;
        state.queryOptions = options;
        return state.closed.slice(0, options.maxResults).map((item) => JSON.parse(JSON.stringify(item)));
      },
      restore: async (id) => {
        state.restored.push(id);
        if (state.fail) throw new Error('gone');
        state.closed = state.closed.flatMap((item) => {
          if (item.tab?.sessionId === id || item.window?.sessionId === id) return [];
          if (!item.window?.tabs?.some((member) => member.sessionId === id)) return [item];
          const tabs = item.window.tabs.filter((member) => member.sessionId !== id);
          return tabs.length ? [{ ...item, window: { ...item.window, tabs } }] : [];
        });
        chrome.sessions.onChanged.emit();
        return state.result;
      },
    };
  }
  const frame = F.createFrame(doc, ctrl, { win, chrome });
  doc.app.appendChild(frame.el);
  V.bind(ctrl, [frame]);
  return { doc, chrome, state, frame, win, one: (role) => D.one(doc.app, role), all: (role) => D.byRole(doc.app, role) };
}

const tabItem = (sessionId, title, extra = {}) => ({ lastModified: 1, tab: { sessionId, title, url: 'https://example.test/' + sessionId, ...extra } });
const winItem = (sessionId, titles, extra = {}) => ({ lastModified: 2, window: { sessionId, tabs: titles.map((title) => ({ title })), ...extra } });
const member = (sessionId, title, extra) => tabItem(sessionId, title, extra).tab;
const windowWith = (sessionId, ...tabs) => winItem(sessionId, [], { tabs });
const memberButtons = (m) => m.all('closed-member-restore');
const memberIds = (m) => memberButtons(m).map((button) => button.getAttribute('data-member-id'));
const closedRowIds = (m) => m.one('closed-list').children.map((row) => row.getAttribute('data-session-id'));

test('recently closed regular tabs and windows are listed with titles and tab counts; private and ID-less entries are not', async () => {
  const m = mount({ closed: [
    tabItem('t1', '참고 자료'),
    winItem('w1', ['첫 탭', '둘째 탭']),
    tabItem('p1', '비공개', { incognito: true }),
    winItem('p2', ['비공개 창'], { incognito: true }),
    { tab: { title: 'ID 없음' } },
    tabItem('t2', '  ', { url: 'https://news.example.test/a' }),
  ] });
  await settled();
  const rows = m.all('closed-restore');
  assert.deepEqual(rows.map((b) => b.getAttribute('aria-label')), [
    '닫은 탭 복원: 참고 자료',
    '닫은 창 복원: 창 (2개 탭): 첫 탭',
    '닫은 탭 복원: news.example.test',
  ]);
  assert.equal(m.one('closed-list').hidden, false);
});

test('restore is explicit, uses only the session ID and reports the restored window with its tab count', async () => {
  const m = mount({ closed: [winItem('w1', ['가', '나', '다']), tabItem('t1', '남는 탭')] });
  await settled();
  assert.deepEqual(m.state.restored, []);
  m.state.result = { window: { id: 9, tabs: [{}, {}, {}] } };
  await m.all('closed-restore')[0].click();
  await settled();
  assert.deepEqual(m.state.restored, ['w1']);
  assert.match(m.one('browser-tab-status').textContent, /창을 복원했습니다 \(탭 3개\)/);
  assert.deepEqual(m.all('closed-restore').map((b) => b.getAttribute('aria-label')), ['닫은 탭 복원: 남는 탭']);
});

test('a restored window without tab data and an empty result never claim more than is known', async () => {
  const m = mount({ closed: [winItem('w1', ['가']), tabItem('t1', '탭')] });
  await settled();
  m.state.result = { window: { id: 9 } };
  await m.all('closed-restore')[0].click();
  await settled();
  assert.equal(m.one('browser-tab-status').textContent, '창을 복원했습니다.');

  m.state.result = undefined; // the browser answered with nothing: no success message
  await m.all('closed-restore')[0].click();
  await settled();
  assert.match(m.one('browser-tab-status').textContent, /복원하지 못했습니다/);
  assert.doesNotMatch(m.one('browser-tab-status').textContent, /복원했습니다/);
});

test('a stale session is not restored and a failing restore is reported', async () => {
  const m = mount({ closed: [tabItem('t1', '사라질 탭'), tabItem('t2', '실패할 탭')] });
  await settled();
  m.state.closed = m.state.closed.filter((item) => item.tab.sessionId !== 't1'); // gone elsewhere
  await m.all('closed-restore')[0].click();
  await settled();
  assert.deepEqual(m.state.restored, []);
  assert.match(m.one('browser-tab-status').textContent, /이미 복원되었거나/);
  assert.deepEqual(m.all('closed-restore').map((b) => b.getAttribute('aria-label')), ['닫은 탭 복원: 실패할 탭']);

  m.state.fail = true;
  await m.all('closed-restore')[0].click();
  await settled();
  assert.deepEqual(m.state.restored, ['t2']);
  assert.match(m.one('browser-tab-status').textContent, /복원하지 못했습니다/);
});

test('sessions.onChanged refreshes the list and the listener is detached on pagehide', async () => {
  const m = mount({ closed: [] });
  await settled();
  assert.match(m.one('closed-status').textContent, /닫은 항목이 없습니다/);
  assert.equal(m.chrome.sessions.onChanged.listeners.size, 1);
  m.state.closed = [tabItem('t1', '방금 닫음')];
  m.chrome.sessions.onChanged.emit();
  await settled();
  assert.equal(m.all('closed-restore').length, 1);
  for (const fn of m.win.listeners.pagehide || []) fn();
  assert.equal(m.chrome.sessions.onChanged.listeners.size, 0);
  const before = m.state.calls;
  m.chrome.sessions.onChanged.emit();
  await settled();
  assert.equal(m.state.calls, before);
});

test('without chrome.sessions the tab list works and no recovery section is shown', async () => {
  const m = mount({ sessions: false });
  await settled();
  assert.equal(m.one('closed-section').hidden, true);
  assert.equal(m.one('browser-tab-list').children.length, 1);
});

test('a failing sessions query leaves the tab list in place', async () => {
  const m = mount({ closed: [] });
  m.chrome.sessions.getRecentlyClosed = async () => { throw new Error('denied'); };
  m.chrome.sessions.onChanged.emit();
  await settled();
  assert.match(m.one('closed-status').textContent, /불러오지 못했습니다/);
  assert.equal(m.one('browser-tab-list').children.length, 1);
});

test('expanding a closed window shows identifiable safe members, and restoring a duplicate address uses only the chosen native ID', async () => {
  const url = 'https://news.example.test/article';
  const m = mount({ closed: [
    windowWith('w1',
      member('auth', '자격 증명', { url: 'https://user:secret@example.test/' }),
      member('empty-auth', '빈 자격 증명', { url: 'https://@example.test/' }),
      member('internal', '내부 페이지', { url: 'chrome://settings/' }),
      member('script', '스크립트', { url: 'javascript:void(0)' }),
      member('broken', '잘못된 주소', { url: 'https:/example.test/' }),
      member('no-url', '주소 없음', { url: undefined }),
      member(undefined, 'ID 없음'),
      member(7, '숫자 ID'),
      member(' ', '공백 ID'),
      member('same', '중복 ID'),
      member('same', '중복 ID'),
      member('other-window', '다른 기록과 중복 ID'),
      member('a', '같은 주소', { url }),
      member('b', '같은 주소', { url }),
      member('c', '  ', { url: 'http://saved.example.test/page' })),
    windowWith('other-window', member('unlisted', '중복된 창의 탭')),
    windowWith('private-window', member('private', '시크릿 탭', { incognito: true })),
  ] });
  await settled();
  const toggle = m.one('closed-window-toggle');
  assert.equal(toggle.tagName, 'BUTTON');
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.deepEqual(memberIds(m), []);
  assert.deepEqual(closedRowIds(m), ['w1']);
  assert.deepEqual(m.state.restored, []);

  toggle.focus();
  await toggle.click();
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.equal(m.doc.activeElement, toggle);
  assert.deepEqual(memberIds(m), ['a', 'b', 'c']);
  assert.deepEqual(memberButtons(m).map((button) => button.getAttribute('aria-label')), [
    '닫은 창의 탭 복원: 같은 주소 · news.example.test',
    '닫은 창의 탭 복원: 같은 주소 · news.example.test',
    '닫은 창의 탭 복원: saved.example.test',
  ]);
  assert.doesNotMatch(D.text(m.one('closed-list')), /자격 증명|내부 페이지|스크립트|잘못된 주소|중복 ID/);

  const [first, second, next] = memberButtons(m);
  assert.equal(second.tagName, 'BUTTON');
  second.focus();
  const queries = m.state.calls;
  m.state.result = { tab: { id: 17, url } };
  await second.click();
  await settled();
  assert.ok(m.state.calls > queries);
  assert.deepEqual(m.state.restored, ['b']);
  assert.equal(m.one('browser-tab-status').textContent, '탭을 복원했습니다: 같은 주소 · news.example.test.');
  assert.equal(m.one('closed-window-toggle'), toggle);
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.deepEqual(closedRowIds(m), ['w1']);
  assert.deepEqual(memberIds(m), ['a', 'c']);
  assert.equal(memberButtons(m)[0], first);
  assert.equal(m.doc.activeElement, next);

  await toggle.click();
  await first.click(); // A detached control cannot restore a now-collapsed member.
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.deepEqual(memberIds(m), []);
  assert.deepEqual(m.state.restored, ['b']);
  m.state.result = { window: { id: 9 } };
  await m.one('closed-restore').click();
  assert.deepEqual(m.state.restored, ['b', 'w1']);
});

test('a member restore revalidates the original parent, native ID, exact URL and eligibility before restoring', async () => {
  const selected = member('a', '선택한 탭');
  const other = member('b', '다른 탭');
  const changed = [
    [windowWith('moved-window', selected, other)],
    [windowWith('w1', member('new-id', '선택한 탭', { url: selected.url }), other)],
    [windowWith('w1', { ...selected, url: selected.url + '#fragment' }, other)],
    [windowWith('w1', { ...selected, url: 'https://user:password@example.test/a' }, other)],
    [windowWith('w1', { ...selected, incognito: true }, other)],
    [windowWith('w1', selected, other), tabItem('a', '숨겨진 중복', { incognito: true })],
  ];
  for (const closed of changed) {
    const m = mount({ closed: [windowWith('w1', selected, other)] });
    await settled();
    await m.one('closed-window-toggle').click();
    const [button] = memberButtons(m);
    const calls = m.state.calls;
    let created = 0;
    m.chrome.tabs.create = async () => { created += 1; };
    m.state.closed = closed;
    await button.click();
    await settled();
    assert.ok(m.state.calls > calls);
    assert.deepEqual(m.state.restored, []);
    assert.equal(created, 0);
    assert.match(m.one('browser-tab-status').textContent, /복원하지 못했습니다/);
  }
});

test('a pending member restore suppresses duplicate clicks and overlapping whole-window restoration', async () => {
  const m = mount({ closed: [windowWith('w1', member('a', '가'), member('b', '나'))] });
  await settled();
  await m.one('closed-window-toggle').click();
  const [button] = memberButtons(m);
  const whole = m.one('closed-restore');
  const read = m.chrome.sessions.getRecentlyClosed;
  let release;
  const wait = new Promise((resolve) => { release = resolve; });
  m.chrome.sessions.getRecentlyClosed = async (options) => {
    await wait;
    return read(options);
  };
  m.state.result = { tab: { id: 23 } };
  const restoring = button.click();
  assert.equal(button.getAttribute('aria-disabled'), 'true');
  await button.click();
  await whole.click();
  assert.deepEqual(m.state.restored, []);
  release();
  await restoring;
  assert.deepEqual(m.state.restored, ['a']);
  assert.equal(whole.getAttribute('aria-disabled'), 'false');
  assert.deepEqual(memberIds(m), ['b']);
});

test('a restore preflight that resolves after a sessions change cannot use its obsolete response', async () => {
  const selected = member('a', '선택한 탭');
  const m = mount({ closed: [windowWith('w1', selected)] });
  await settled();
  await m.one('closed-window-toggle').click();
  const [button] = memberButtons(m);
  const read = m.chrome.sessions.getRecentlyClosed;
  let release;
  const wait = new Promise((resolve) => { release = resolve; });
  m.chrome.sessions.getRecentlyClosed = async (options) => {
    const snapshot = await read(options);
    await wait;
    return snapshot;
  };
  const restoring = button.click();
  m.chrome.sessions.getRecentlyClosed = read;
  m.state.closed = [windowWith('w1', { ...selected, url: 'https://changed.example.test/' })];
  m.chrome.sessions.onChanged.emit();
  await settled();
  release();
  await restoring;
  assert.deepEqual(m.state.restored, []);
  assert.match(m.one('browser-tab-status').textContent, /복원하지 못했습니다/);
  assert.match(button.getAttribute('aria-label'), /changed.example.test/);
});

test('show more reveals eligible native records in pages of eight up to the API limit and keeps the revealed page on refresh', async () => {
  const ids = Array.from({ length: 26 }, (_, index) => `tab-${index + 1}`);
  const m = mount({ closed: ids.map((id) => tabItem(id, id)) });
  await settled();
  const more = m.one('closed-more');
  assert.equal(more.textContent, '더 보기');
  assert.deepEqual(m.state.queryOptions, { maxResults: 25 });
  assert.deepEqual(closedRowIds(m), ids.slice(0, 8));

  for (const shown of [16, 24, 25]) {
    more.focus();
    const previous = closedRowIds(m).length;
    await more.click();
    assert.deepEqual(closedRowIds(m), ids.slice(0, shown));
    assert.equal(m.doc.activeElement, m.all('closed-restore')[previous]);
  }
  assert.equal(more.hidden, true);

  m.state.closed.unshift(tabItem('newest', '방금 닫은 탭'));
  m.chrome.sessions.onChanged.emit();
  await settled();
  assert.deepEqual(closedRowIds(m), ['newest', ...ids.slice(0, 24)]);
  assert.equal(m.doc.activeElement, m.all('closed-restore')[24]);
  const older = m.all('closed-restore')[18];
  m.state.result = { tab: { id: 50 } };
  await older.click();
  assert.deepEqual(m.state.restored, ['tab-18']);
  assert.equal(closedRowIds(m).length, 25);
  assert.equal(closedRowIds(m).includes('tab-18'), false);
});
