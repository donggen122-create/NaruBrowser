'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const ext = path.join(__dirname, '..', '..', 'cef-host', 'extension');
const P = require(path.join(ext, 'pages.js'));
const V = require(path.join(ext, 'ai-view.js'));
const { createAttention } = require(path.join(ext, 'attention.js'));
const { buildRoutineCommand } = require(path.join(ext, 'ai', 'routines-state.js'));

const at = (y, mo, d, h, mi) => new Date(y, mo - 1, d, h, mi).getTime(); // local time, like the page
const NOW = at(2026, 11, 12, 10, 0);
const routine = (over = {}) => ({
  id: 'r1', name: '아침 요약', prompt: '오늘 뉴스 정리', schedule: { kind: 'daily', time: '09:00', weekdays: null },
  conversation: 'new', tool_mode: 'off', provider: 'openai-codex', model: 'gpt-x', paused: false,
  next_run_at_ms: at(2026, 11, 13, 9, 0), last: { status: 'completed', at_ms: at(2026, 11, 12, 9, 0) }, history: [], ...over,
});
const withRoutines = (items, extra = {}) => D.sampleAi({ routines: { items, timezone: '(UTC+09:00) 서울', error: '', last_finished: null, ...extra } });

function routineTest(name, run) {
  for (const settings of [false, true]) {
    test(settings ? name + ' (#routines)' : name, async (t) => {
      t.mock.method(Date, 'now', () => NOW);
      await run((ai, reply) => {
        const api = D.fakeApi(reply);
        const openedPages = [];
        if (settings) {
          api.settingsControls = Object.assign(async () => ({ ok: false }), {
            async openPage(target) { openedPages.push(target); return { ok: true }; },
          });
        }
        const view = settings ? D.mountSettings({ hash: '#routines', api }) : mount('routines', null, api);
        t.after(() => view.page.dispose());
        api.commands.length = 0;
        if (ai) api.push(ai);
        const { root } = view;
        assert.equal(api.subscribers.size, 1);
        D.one(root, 'routines-list');
        return { ...view, settings, openedPages, one: (role) => D.one(root, role), dialog: () => dialog(root) };
      });
    });
  }
}

const rows = (root) => D.all(root, (node) => node.getAttribute('data-routine-id') !== null);
const row = (root, id = 'r1') => {
  const matches = rows(root).filter((node) => node.getAttribute('data-routine-id') === id);
  assert.equal(matches.length, 1, `expected one routine row for ${id}`);
  return matches[0];
};
const edit = (root, id) => D.one(row(root, id), 'routine-edit').click();
const switches = (root) => D.all(root, (node) => node.getAttribute('role') === 'switch');
const visible = (node) => {
  for (let el = node; el; el = el.parentNode) if (el.hidden) return false;
  return true;
};
const visibleText = (node) => D.all(node, visible).map((el) => el.textContent).filter(Boolean).join('\n');
const alerts = (root) => D.all(root, (el) => visible(el) && el.getAttribute('role') === 'alert');
const dialog = (root) => D.all(root, (node) => node.tagName === 'DIALOG' && visible(node))[0];
function dialogButton(root, label) {
  const el = dialog(root);
  assert.ok(el, 'confirmation is open');
  const matches = D.all(el, (node) => node.tagName === 'BUTTON' && node.textContent === label);
  assert.equal(matches.length, 1);
  return matches[0];
}

routineTest('routine switch is on when not paused and rolls back a rejected pause', async (mountRoutine) => {
  const f = mountRoutine(withRoutines([routine()]), (cmd) => cmd.type === 'ai_routine_pause'
    ? { ok: false, error: '일시 정지 실패' } : { ok: true });
  const [toggle] = switches(row(f.root));
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  await toggle.click();
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_routine_pause', id: 'r1', paused: true });
  assert.equal(toggle.getAttribute('aria-checked'), 'true');
  assert.match(D.text(f.doc.app), /일시 정지 실패/);
  f.api.push(withRoutines([routine({ paused: true })]));
  const [paused] = switches(row(f.root));
  assert.equal(paused.getAttribute('aria-checked'), 'false');
  await paused.click();
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_routine_pause', id: 'r1', paused: false });

});

routineTest('routine list runs once during a pending request and opens the actual history conversation', async (mountRoutine) => {
  let finish;
  const pending = new Promise((resolve) => { finish = resolve; });
  const item = routine({ history: [{ status: 'completed', at_ms: NOW, conversation_id: 'result-1' }] });
  const f = mountRoutine(withRoutines([item, routine({ id: 'r2' })]), (cmd) => cmd.type === 'ai_routine_run_now' ? pending : { ok: true });
  const original = D.one(row(f.root), 'routine-run');
  const running = original.click();
  await original.click();
  assert.match(visibleText(row(f.root)), /진행 중/);
  await D.one(row(f.root, 'r2'), 'routine-run').click();
  assert.deepEqual(f.api.commands.filter((cmd) => cmd.type === 'ai_routine_run_now'), [{ type: 'ai_routine_run_now', id: 'r1' }]);
  finish({ ok: true });
  await running;
  assert.doesNotMatch(visibleText(row(f.root)), /진행 중/);
  await edit(f.root);
  await f.one('routine-history-open').click();
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_select_conversation', id: 'result-1' });
  assertOpenedConversation(f);
  await D.one(row(f.root), 'routine-delete').click();
  assert.equal(f.doc.activeElement.textContent, '취소');
  await dialogButton(f.root, '삭제').click();
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_routine_delete', id: 'r1' });

});

routineTest('routine run links keep the source page when selecting the conversation fails', async (mountRoutine) => {
  const item = routine({ history: [{ status: 'completed', at_ms: NOW, conversation_id: 'result-1' }] });
  const f = mountRoutine(withRoutines([item]), (cmd) => cmd.type === 'ai_select_conversation'
    ? { ok: false, error: '이 실행 대화를 선택할 수 없습니다.' } : { ok: true });
  await edit(f.root);
  await f.one('routine-history-open').click();
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_select_conversation', id: 'result-1' });
  assert.match(visibleText(f.root), /이 실행 대화를 선택할 수 없습니다/);
  assert.deepEqual(f.openedPages, []);
  assert.deepEqual(f.chrome.log.created, []);
  assert.deepEqual(f.chrome.log.updated, []);
});

routineTest('routine editor keeps schedule and permissions, excludes archived projects and confirms new full access', async (mountRoutine) => {
  const f = mountRoutine(withRoutines([]));
  const ai = withRoutines([]);
  ai.workspace.projects.push({ id: 'closed', name: '보관됨', archived: true });
  f.api.push(ai);
  await f.one('routine-new').click();
  assert.deepEqual(f.one('routine-kind').children.map((node) => node.textContent), ['한 번', '간격', '매일', '매주', '매월', '사용자 지정']);
  assert.equal(f.one('routine-project').children.some((node) => node.value === 'closed'), false);
  await f.one('routine-cancel').click();
  assert.equal(visible(f.one('routine-form')), false);
  assert.equal(f.api.commands.some((cmd) => cmd.type === 'ai_routine_create'), false);
  await f.one('routine-new').click();
  f.one('routine-name').value = '월말';
  f.one('routine-prompt').value = '요약';
  f.one('routine-kind').value = 'monthly';
  await f.one('routine-kind').fire('change');
  f.one('routine-day').value = '-1';
  f.one('routine-tool-mode').value = 'read';
  f.one('routine-project').value = 'closed';
  await f.one('routine-form').fire('submit');
  assert.equal(f.api.commands.some((cmd) => cmd.type === 'ai_routine_create'), false);
  f.one('routine-project').value = '';
  f.one('routine-tool-mode').value = 'full-access';
  await f.one('routine-form').fire('submit');
  assert.equal(f.doc.activeElement.textContent, '취소');
  assert.equal(f.api.commands.some((cmd) => cmd.type === 'ai_routine_create'), false);
  await dialogButton(f.root, '취소').click();
  f.one('routine-tool-mode').value = 'read';
  await f.one('routine-form').fire('submit');
  assert.deepEqual(f.api.commands.at(-1), {
    type: 'ai_routine_create', name: '월말', prompt: '요약', schedule: { kind: 'monthly', day: -1, time: '09:00' },
    conversation: 'new', tool_mode: 'read', permission_mode: 'read-only', notifications: true,
  });

});

routineTest('routine timezone lives in the shared header outside the individual form, and cancelling a form never mutates it', async (mountRoutine) => {
  const ai = withRoutines([routine({ completed: true, schedule: { kind: 'once', at: '2026-10-18T09:00' } })]);
  ai.agent_settings = { default_permission_mode: 'guard' };
  const f = mountRoutine(ai, (cmd) =>
    cmd.type === 'ai_routine_timezones'
      ? { ok: true, zones: [{ key: 'Eastern Standard Time', name: '동부 표준시' }], system: { name: '서울' } }
      : { ok: true });
  assert.equal(f.one('routine-form').contains(f.one('routines-timezone')), false);
  assert.equal(visible(f.one('routines-timezone')), true);
  assert.equal(visible(f.one('routines-timezone-change')), true);
  await f.one('routines-timezone-change').click();
  f.one('routines-timezone-select').value = 'Eastern Standard Time';
  await f.one('routines-timezone-select').fire('change');
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_permission_settings_set', routine_timezone: 'Eastern Standard Time' });

  // Cancelling an individual routine edit/create form never mutates shared timezone.
  const commandsBeforeForm = f.api.commands.length;
  await edit(f.root);
  assert.equal(f.one('routine-at').value, '2026-10-18T09:00');
  f.one('routine-name').value = '취소할 수정';
  await f.one('routine-cancel').click();
  assert.equal(f.api.commands.length, commandsBeforeForm);

  await edit(f.root);
  f.one('routine-name').value = '이름 수정';
  await f.one('routine-form').fire('submit');
  assert.equal(f.api.commands.at(-1).schedule, undefined);
  assert.equal(f.api.commands.at(-1).id, 'r1');
  f.api.push({ ...ai, routines: { ...ai.routines, timezone: '동부 표준시',
    timezone_key: 'Eastern Standard Time', timezone_follows_system: false } }, 2);
  await f.one('routine-new').click();
  await fill(f.root, { name: 'a', prompt: 'p', kind: 'once', at: '2027-02-29T02:30' });
  const previous = f.api.commands.length;
  await submit(f.root);
  assert.equal(f.api.commands.length, previous);
  assert.match(D.text(formError(f.root)), /날짜와 시각/);
  // Preserve the wall time at the spring DST transition for Windows to interpret.
  await fill(f.root, { at: '2027-03-14T02:30' });
  await submit(f.root);
  assert.equal(f.api.commands.length, previous + 1);
  assert.equal(f.api.commands.at(-1).type, 'ai_routine_create');
  assert.deepEqual(f.api.commands.at(-1).schedule, { kind: 'once', at: '2027-03-14T02:30' });

});

routineTest('a stale routine editor cannot restore full access downgraded in another window', async (mountRoutine) => {
  const previous = routine({ permission_mode: 'full-access', tool_mode: 'read' });
  const f = mountRoutine(withRoutines([previous]));
  await edit(f.root);
  f.api.push(withRoutines([routine({ permission_mode: 'read-only' })]), 2);
  f.one('routine-name').value = '새 이름';
  await f.one('routine-form').fire('submit');
  assert.deepEqual(f.api.commands.at(-1), { type: 'ai_routine_update', id: 'r1', name: '새 이름' });
  assert.equal(f.dialog(), undefined);

});

function mount(name, ai, api = D.fakeApi()) {
  const doc = D.makeDoc(); const chrome = D.fakeChrome(); const win = D.fakeWin();
  const page = P.PAGES[name]({ doc, win, chrome, api, now: () => NOW });
  api.commands.length = 0;
  if (ai) api.push(ai);
  return { doc, api, chrome, win, page, root: doc.app };
}

function assertOpenedConversation({ settings, chrome, openedPages }) {
  const url = 'chrome-extension://naru/conversation.html';
  if (settings) {
    assert.deepEqual(openedPages, ['conversation']);
    assert.deepEqual(chrome.log.created, []);
    assert.deepEqual(chrome.log.updated, []);
  } else {
    assert.deepEqual(chrome.log.updated, [[7, { url }]]);
  }
}

// ---- schedule descriptions ---------------------------------------------------------------

test('describeSchedule: daily, weekdays, weekend and chosen days', () => {
  const d = (time, weekdays) => V.describeSchedule({ kind: 'daily', time, weekdays }, NOW);
  assert.equal(d('09:00', null), '매일 오전 9:00');
  assert.equal(d('09:00', []), '매일 오전 9:00');
  assert.equal(d('09:00', [1, 2, 3, 4, 5, 6, 7]), '매일 오전 9:00');
  assert.equal(d('18:30', [1, 2, 3, 4, 5]), '평일 오후 6:30');
  assert.equal(d('10:05', [6, 7]), '주말 오전 10:05');
  assert.equal(d('07:00', [3, 1, 5]), '매주 월·수·금요일 오전 7:00');
  assert.equal(d('07:00', [2]), '매주 화요일 오전 7:00');
});

test('describeSchedule: 12-hour edges (오전 12:00 at midnight, 오후 12:30, 오후 11:59)', () => {
  const d = (time) => V.describeSchedule({ kind: 'daily', time, weekdays: null }, NOW);
  assert.equal(d('00:00'), '매일 오전 12:00');
  assert.equal(d('00:05'), '매일 오전 12:05');
  assert.equal(d('11:59'), '매일 오전 11:59');
  assert.equal(d('12:00'), '매일 오후 12:00');
  assert.equal(d('12:30'), '매일 오후 12:30');
  assert.equal(d('13:00'), '매일 오후 1:00');
  assert.equal(d('23:59'), '매일 오후 11:59');
  assert.equal(V.formatClock('9:05'), '오전 9:05');
  assert.equal(V.formatClock('24:00'), '');
});

test('describeSchedule: weekly, interval and one-time', () => {
  assert.equal(V.describeSchedule({ kind: 'weekly', weekday: 2, time: '15:00' }, NOW), '매주 화요일 오후 3:00');
  assert.equal(V.describeSchedule({ kind: 'weekly', weekday: 7, time: '00:00' }, NOW), '매주 일요일 오전 12:00');
  assert.equal(V.describeSchedule({ kind: 'interval', minutes: 120 }, NOW), '2시간마다');
  assert.equal(V.describeSchedule({ kind: 'interval', minutes: 60 }, NOW), '1시간마다');
  assert.equal(V.describeSchedule({ kind: 'interval', minutes: 30 }, NOW), '30분마다');
  assert.equal(V.describeSchedule({ kind: 'interval', minutes: 90 }, NOW), '90분마다');
  assert.equal(V.describeSchedule({ kind: 'interval', minutes: 1440 }, NOW), '24시간마다');
  assert.equal(V.describeSchedule({ kind: 'once', at_ms: at(2026, 11, 13, 15, 0) }, NOW), '11월 13일 오후 3:00 한 번');
  // The host echoes the local string it was given (C9 core).
  assert.deepEqual(V.normalizeSchedule({ kind: 'once', at: '2026-11-13T15:00' }), { kind: 'once', at_ms: at(2026, 11, 13, 15, 0) });
  assert.deepEqual(V.normalizeSchedule({ kind: 'once', at: at(2026, 11, 13, 15, 0) }), { kind: 'once', at_ms: at(2026, 11, 13, 15, 0) });
  assert.equal(V.describeSchedule({ kind: 'once', at_ms: at(2026, 11, 13, 0, 0) }, NOW), '11월 13일 오전 12:00 한 번');
  assert.equal(V.describeSchedule({ kind: 'once', at_ms: at(2027, 1, 5, 12, 30) }, NOW), '2027년 1월 5일 오후 12:30 한 번');
});

test('describeSchedule: unknown or broken shapes do not throw', () => {
  for (const bad of [null, undefined, 'x', {}, { kind: 'cron' }, { kind: 'daily', time: '25:00' }, { kind: 'interval', minutes: 'a' }, { kind: 'weekly', weekday: 9, time: '09:00' }]) {
    assert.equal(V.describeSchedule(bad, NOW), '일정을 알 수 없습니다');
  }
});

// ---- normalization -----------------------------------------------------------------------

test('ai.routines absent gives safe defaults; the other pages are unaffected', () => {
  const ai = V.normalizeAi({});
  assert.deepEqual(ai.routines, { items: [], timezone: '', timezone_key: '', timezone_follows_system: true, timezone_missing: '', running: null, error: '', last_finished: null });
  assert.deepEqual(V.normalizeAi(null).routines.items, []);
  assert.deepEqual(V.normalizeRoutines('x'), { items: [], timezone: '', timezone_key: '', timezone_follows_system: true, timezone_missing: '', running: null, error: '', last_finished: null });
});

test('normalizeRoutines drops broken items and fills defaults', () => {
  const r = V.normalizeRoutines({
    items: [null, { id: '' }, { id: 'a', name: 5, schedule: { kind: 'weird' }, tool_mode: 'write', conversation: { conversation_id: 'c2' }, history: [{ status: 'nope', at_ms: 'x' }, 7], last: { status: 'failed', at_ms: 5 } }],
    timezone: 7, last_finished: { routine_id: 'a', status: 'completed' },
  });
  assert.equal(r.items.length, 1);
  const a = r.items[0];
  assert.equal(a.name, ''); assert.equal(a.schedule, null); assert.equal(a.tool_mode, 'off');
  assert.equal(a.conversation_id, 'c2'); assert.equal(a.paused, false); assert.equal(a.next_run_at_ms, null);
  assert.deepEqual(a.history, [{ status: 'unknown', at_ms: null, conversation_id: '', error: '' }]);
  assert.equal(a.last.status, 'failed');
  assert.equal(r.timezone, ''); assert.equal(r.last_finished, null, 'finished_at_ms is required');
});

test('normalizeSchedule cleans weekdays and rejects bad times', () => {
  assert.deepEqual(V.normalizeSchedule({ kind: 'daily', time: '9:00', weekdays: [5, 1, 1, 9, 'x'] }), { kind: 'daily', time: '09:00', weekdays: [1, 5] });
  assert.equal(V.normalizeSchedule({ kind: 'daily', time: '9:60' }), null);
});

// ---- page: list --------------------------------------------------------------------------

// The row name is its edit action. History is visible in the selected routine's details.
routineTest('routines page lists schedule, next run, last result, paused marker and time zone', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([
    routine(),
    routine({ id: 'r2', name: '<b>x</b>', paused: true, schedule: { kind: 'interval', minutes: 120 }, last: null, tool_mode: 'read', conversation: { conversation_id: 'c2' } }),
  ]));
  assert.deepEqual(rows(root).map((item) => item.getAttribute('data-routine-id')), ['r1', 'r2']);
  const active = row(root);
  const paused = row(root, 'r2');
  assert.equal(D.one(active, 'routine-edit').textContent, '아침 요약');
  assert.match(visibleText(active), /매일 오전 9:00.*다음 실행: .+/);
  assert.match(visibleText(active), /마지막 결과: 완료 · /);
  assert.doesNotMatch(visibleText(active), /일시 정지/);
  assert.equal(D.one(paused, 'routine-edit').textContent, '<b>x</b>');
  assert.ok(!D.tags(root).includes('B'));
  assert.match(visibleText(paused), /2시간마다 · 일시 정지/);
  assert.match(visibleText(paused), /마지막 결과: 아직 실행하지 않았습니다/);
  assert.equal(switches(paused)[0].getAttribute('aria-checked'), 'false');
  assert.equal(switches(active)[0].getAttribute('aria-checked'), 'true');
  await edit(root, 'r2');
  assert.equal(D.one(root, 'routine-conversation').value, 'c2');
  assert.equal(D.one(root, 'routine-tool-mode').value, 'read');
  assert.equal(D.one(root, 'routines-timezone').textContent, '(UTC+09:00) 서울');
  assert.doesNotMatch(visibleText(root), /만든 루틴이 아직 없습니다/);

});

routineTest('empty list shows the empty text only once loaded; host error shows in place', (mountRoutine) => {
  const { root, api } = mountRoutine();
  assert.doesNotMatch(visibleText(root), /만든 루틴이 아직 없습니다/);
  assert.equal(visible(D.one(root, 'routines-timezone')), false);
  api.push(D.sampleAi());
  assert.match(visibleText(root), /만든 루틴이 아직 없습니다/);
  assert.deepEqual(alerts(root), []);
  api.push(withRoutines([], { error: '루틴 파일을 읽지 못했습니다.' }), 2);
  assert.deepEqual(alerts(root).map(D.text), ['루틴 파일을 읽지 못했습니다.']);

});

routineTest('a last result that failed is shown in Korean', (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([routine({ last: { status: 'failed', at_ms: at(2026, 11, 12, 9, 0) } })]));
  assert.match(visibleText(row(root)), /마지막 결과: 실패 · /);

});

// ---- page: row commands ------------------------------------------------------------------

routineTest('지금 실행 and 일시 정지/다시 시작 send the commands', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([routine(), routine({ id: 'r2', paused: true })]));
  await D.one(row(root), 'routine-run').click();
  await switches(row(root))[0].click();
  await switches(row(root, 'r2'))[0].click();
  assert.deepEqual(api.commands, [
    { type: 'ai_routine_run_now', id: 'r1' },
    { type: 'ai_routine_pause', id: 'r1', paused: true },
    { type: 'ai_routine_pause', id: 'r2', paused: false },
  ]);

});

routineTest('a failed command shows its error in place', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([routine()]), () => ({ ok: false, error: '이미 실행 중입니다.', revision: null }));
  await D.one(row(root), 'routine-run').click();
  assert.deepEqual(alerts(root).map(D.text), ['이미 실행 중입니다.']);

});

routineTest('delete needs confirmation; cancel sends nothing', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([routine()]));
  const remove = D.one(row(root), 'routine-delete');
  await remove.click();
  assert.deepEqual(api.commands, []);
  assert.match(D.text(dialog(root)), /아침 요약.*삭제/);
  await dialogButton(root, '취소').click();
  assert.equal(dialog(root), undefined);
  assert.deepEqual(api.commands, []);
  await remove.click();
  await dialogButton(root, '삭제').click();
  assert.deepEqual(api.commands, [{ type: 'ai_routine_delete', id: 'r1' }]);

});

// Formerly "history expands with status, time and 대화 열기, which selects and shows the conversation".
routineTest('routine details show history status, time and the actual conversation', async (mountRoutine) => {
  const history = [
    { status: 'completed', at_ms: at(2026, 11, 12, 9, 0), conversation_id: 'c2' },
    { status: 'failed', at_ms: at(2026, 11, 11, 9, 0), error: '<i>시간 초과</i>' },
  ];
  const view = mountRoutine(withRoutines([routine({ history, conversation: { conversation_id: 'c1' } })]));
  const { root, api } = view;
  const list = D.one(root, 'routine-history');
  assert.equal(visible(list), false);
  await edit(root);
  assert.equal(visible(list), true);
  const items = list.children;
  assert.equal(items.length, 2);
  assert.ok(D.text(items[0]).includes('완료 · ' + new Date(history[0].at_ms).toLocaleString('ko-KR')));
  assert.ok(D.text(items[0]).split('\n').includes('c2'));
  assert.match(D.text(items[1]), /실패.*\n<i>시간 초과<\/i>/);
  assert.ok(!D.tags(list).includes('I'));
  await D.one(items[0], 'routine-history-open').click();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c2' }]);
  assertOpenedConversation(view);
  assert.equal(D.byRole(items[1], 'routine-history-open').length, 0);
  await D.one(root, 'routine-cancel').click();
  assert.equal(visible(list), false);

});

routineTest('an empty history says so and offers no open button for a new-conversation routine', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([routine({ history: [{ status: 'completed', at_ms: 1 }] }), routine({ id: 'r2' })]));
  await edit(root, 'r2');
  assert.equal(visibleText(D.one(root, 'routine-history')), '실행 기록이 없습니다.');
  await edit(root);
  assert.equal(D.byRole(root, 'routine-history-open').length, 0);

});

// ---- page: form --------------------------------------------------------------------------

async function fill(root, values) {
  const set = (role, value) => { D.one(root, role).value = value; };
  if ('name' in values) set('routine-name', values.name);
  if ('prompt' in values) set('routine-prompt', values.prompt);
  if ('kind' in values) { set('routine-kind', values.kind); await D.one(root, 'routine-kind').fire('change'); }
  for (const key of ['time', 'weekday', 'minutes', 'at', 'day', 'rule']) if (key in values) set(`routine-${key}`, values[key]);
  if ('conversation' in values) set('routine-conversation', values.conversation);
  if ('tool' in values) set('routine-tool-mode', values.tool);
  for (const day of values.days || []) D.one(root, `routine-weekday-${day}`).checked = true;
}
const submit = (root) => D.one(root, 'routine-form').fire('submit');
const formError = (root) => alerts(D.one(root, 'routine-form'))[0];

function shownScheduleFields(root) {
  return ['time', 'weekdays', 'weekday', 'day', 'minutes', 'rule', 'at'].filter((key) =>
    visible(D.one(root, key === 'weekdays' ? 'routine-weekday-1' : `routine-${key}`)));
}

routineTest('the form is hidden until 새 루틴; field groups follow the schedule kind', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([]));
  assert.equal(D.one(root, 'routine-form').hidden, true);
  await D.one(root, 'routine-new').click();
  assert.equal(D.one(root, 'routine-form').hidden, false);
  const shown = () => shownScheduleFields(root);
  assert.deepEqual(shown(), ['time', 'weekdays']);
  await fill(root, { kind: 'weekly' }); assert.deepEqual(shown(), ['time', 'weekday']);
  await fill(root, { kind: 'interval' }); assert.deepEqual(shown(), ['minutes']);
  await fill(root, { kind: 'once' }); assert.deepEqual(shown(), ['at']);
  assert.equal(visible(D.one(root, 'routine-conversation')), true);

});

routineTest('create: daily with chosen weekdays sends ai_routine_create and closes the form', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  await fill(root, { name: '  퇴근 정리 ', prompt: ' 오늘 한 일 요약 ', kind: 'daily', time: '18:30', days: [1, 2, 3, 4, 5], tool: 'read' });
  await submit(root);
  assert.deepEqual(api.commands, [{
    type: 'ai_routine_create', name: '퇴근 정리', prompt: '오늘 한 일 요약',
    schedule: { kind: 'daily', time: '18:30', weekdays: [1, 2, 3, 4, 5] }, conversation: 'new', tool_mode: 'read', permission_mode: 'read-only', notifications: true,
  }]);
  assert.equal(D.one(root, 'routine-form').hidden, true);

});

routineTest('create: weekly, interval, once and continue-conversation shapes', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'a', prompt: 'p', kind: 'weekly', weekday: '2', time: '09:05', conversation: 'c2' });
  await submit(root);
  assert.deepEqual(api.commands[0].schedule, { kind: 'weekly', weekday: 2, time: '09:05' });
  assert.deepEqual(api.commands[0].conversation, { conversation_id: 'c2' });
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'b', prompt: 'p', kind: 'interval', minutes: '30' });
  await submit(root);
  assert.deepEqual(api.commands[1].schedule, { kind: 'interval', minutes: 30 });
  assert.equal(api.commands[1].conversation, 'new');
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'c', prompt: 'p', kind: 'once', at: '2026-11-13T15:00' });
  await submit(root);
  assert.deepEqual(api.commands[2].schedule, { kind: 'once', at: '2026-11-13T15:00' });

});

routineTest('validation: name, prompt, interval range, time format, past time, missing conversation', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  const expectError = async (values, pattern) => {
    await fill(root, values); await submit(root);
    assert.equal(formError(root).hidden, false);
    assert.match(formError(root).textContent, pattern);
    assert.deepEqual(api.commands, []);
  };
  await expectError({ name: '', prompt: 'p' }, /이름을 입력/);
  await expectError({ name: '가'.repeat(81) }, /80자/);
  await expectError({ name: '가'.repeat(80), prompt: '' }, /질문을 입력/);
  await expectError({ prompt: 'x'.repeat(4001) }, /4,000자/);
  await expectError({ prompt: 'x'.repeat(4000), kind: 'interval', minutes: '0' }, /1분부터 1,440분/);
  await expectError({ minutes: '1441' }, /1분부터 1,440분/);
  await expectError({ minutes: '30.5' }, /1분부터 1,440분/);
  await expectError({ kind: 'daily', time: '25:00' }, /HH:MM/);
  await expectError({ time: '' }, /HH:MM/);
  await expectError({ kind: 'once', at: '2026-11-12T09:00' }, /지난 시각/);
  await expectError({ at: '' }, /날짜와 시각/);
  // The empty picker option creates a new conversation. The shared builder also rejects an incomplete existing target.
  assert.equal(D.one(root, 'routine-conversation').children[0].textContent, '새 대화에서 실행');
  assert.match(buildRoutineCommand({ name: 'a', prompt: 'p', kind: 'daily', time: '09:00',
    conversationMode: 'existing', conversationId: '' }, NOW).error, /대화를 골라/);
  await fill(root, { minutes: '1440', kind: 'interval' });
  await submit(root);
  assert.equal(api.commands.length, 1, 'the boundary value 1440 passes');
  assert.equal(api.commands[0].schedule.minutes, 1440);

});

test('interval: one minute is the shortest (docs/CEF_R10_ROUTINES.md 3)', () => {
  const base = { name: 'a', prompt: 'p', kind: 'interval', conversationMode: 'new', toolMode: 'off' };
  assert.equal(P.buildRoutineCommand({ ...base, minutes: '1' }, NOW).command.schedule.minutes, 1);
  assert.equal(P.buildRoutineCommand({ ...base, minutes: '0' }, NOW).ok, false);
  assert.equal(V.ROUTINE.intervalMin, 1);
  assert.equal(V.ROUTINE.history, 50);
});

routineTest('a one-time routine that has run says 완료됨, has no next run and nothing to pause', (mountRoutine) => {
  const done = routine({ id: 'r9', name: '한 번', schedule: { kind: 'once', at: '2026-11-12T09:00' }, next_run_at_ms: null, completed: true });
  const { root } = mountRoutine(withRoutines([done, routine({ id: 'r2', paused: true })]));
  const completed = row(root, 'r9');
  assert.match(visibleText(completed), /완료됨/);
  assert.doesNotMatch(visibleText(completed), /다음 실행:/);
  assert.match(visibleText(row(root, 'r2')), /일시 정지/);
  assert.equal(switches(completed).length, 0);
  assert.equal(switches(row(root, 'r2')).length, 1);
  assert.equal(D.byRole(root, 'routine-run').length, 2, 'it can still be run by hand');
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a' }] }).items[0].completed, false);

});

test('boundary lengths: 80-character name and 4,000-character prompt are accepted', () => {
  const base = { name: '가'.repeat(80), prompt: 'x'.repeat(4000), kind: 'interval', minutes: '15', conversationMode: 'new', toolMode: 'off' };
  assert.equal(P.buildRoutineCommand(base, NOW).ok, true);
  assert.equal(P.buildRoutineCommand({ ...base, name: '😀'.repeat(80) }, NOW).ok, true, 'counts characters, not UTF-16 units');
  assert.equal(P.buildRoutineCommand({ ...base, toolMode: 'write' }, NOW).command.tool_mode, 'off');
});

test('every weekday chosen means 매일 (weekdays null)', () => {
  const r = P.buildRoutineCommand({ name: 'a', prompt: 'p', kind: 'daily', time: '08:00', weekdays: [1, 2, 3, 4, 5, 6, 7] }, NOW);
  assert.equal(r.command.schedule.weekdays, null);
});

routineTest('edit fills the form from the routine and sends ai_routine_update with its id', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([routine({ schedule: { kind: 'daily', time: '07:30', weekdays: [6, 7] }, tool_mode: 'read', conversation: { conversation_id: 'c2' } })]));
  await edit(root);
  assert.equal(D.one(root, 'routine-save').textContent, '저장');
  assert.equal(D.one(root, 'routine-name').value, '아침 요약');
  assert.equal(D.one(root, 'routine-time').value, '07:30');
  assert.equal(D.one(root, 'routine-weekday-6').checked, true);
  assert.equal(D.one(root, 'routine-weekday-1').checked, false);
  assert.equal(D.one(root, 'routine-conversation').value, 'c2');
  assert.equal(D.one(root, 'routine-tool-mode').value, 'read');
  D.one(root, 'routine-name').value = '주말 요약';
  await submit(root);
  assert.deepEqual(api.commands, [{ type: 'ai_routine_update', id: 'r1', name: '주말 요약' }]);

});

routineTest('editing a one-time routine round-trips its local date and time', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([routine({ schedule: { kind: 'once', at_ms: at(2026, 11, 13, 15, 0) } })]));
  await edit(root);
  assert.equal(D.one(root, 'routine-at').value, '2026-11-13T15:00');
  await submit(root);
  assert.deepEqual(api.commands, []);
  await edit(root);
  await fill(root, { at: '2026-11-13T16:00' });
  await submit(root);
  assert.deepEqual(api.commands, [{ type: 'ai_routine_update', id: 'r1', schedule: { kind: 'once', at: '2026-11-13T16:00' } }]);

});

routineTest('a failed save keeps the form open and shows the host error', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([]), () => ({ ok: false, error: '루틴은 50개까지 만들 수 있습니다.', revision: null }));
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'a', prompt: 'p', kind: 'interval', minutes: '60' });
  await submit(root);
  assert.equal(visible(D.one(root, 'routine-form')), true);
  assert.match(D.text(formError(root)), /50개/);

});

routineTest('the conversation picker lists non-archived conversations only', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  const select = D.one(root, 'routine-conversation');
  assert.deepEqual(select.children.map((o) => o.value), ['', 'c1', 'c2']);
  assert.deepEqual(select.children.map((o) => o.textContent), ['새 대화에서 실행', '첫 대화', '둘째']);

});

routineTest('text only: no innerHTML sink is touched with hostile names and prompts', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([routine({ name: '<img src=x onerror=1>', prompt: '<script>1</script>' })]));
  await edit(root);
  assert.equal(D.one(root, 'routine-prompt').value, '<script>1</script>');
  assert.equal(D.one(row(root), 'routine-edit').textContent, '<img src=x onerror=1>');

});

// ---- menus and messages ------------------------------------------------------------------

test('menus of new tab, conversation, settings and tasks link to 루틴', async () => {
  for (const name of ['newtab', 'conversation', 'tasks']) {
    const { root, chrome } = mount(name, withRoutines([]));
    const link = D.one(root, 'open-routines');
    assert.match(D.text(link), /루틴/);
    if (name === 'tasks') { assert.equal(link.attributes.href, 'routines.html'); continue; }
    await link.click();
    if (name === 'newtab') assert.deepEqual(chrome.log.updated, [[7, { url: 'chrome-extension://naru/routines.html' }]]);
    else assert.deepEqual(chrome.log.created, [{ url: 'chrome-extension://naru/routines.html' }]);
  }
  const { root, win, api, page } = D.mountSettings();
  try {
    const [link] = D.all(root, (node) => node.getAttribute('data-page') === 'routines');
    assert.match(D.text(link), /루틴/);
    assert.equal(link.getAttribute('href'), 'settings.html#routines');
    await link.click();
    assert.equal(win.location.hash, '#routines');
    api.push(withRoutines([]));
    assert.equal(visible(D.one(root, 'routines-list')), true);
  } finally { page.dispose(); }
});

test('the routines page links back to the tasks page', () => {
  const { root } = mount('routines', withRoutines([]));
  const link = D.one(root, 'open-tasks');
  assert.equal(link.getAttribute('href'), 'tasks.html');
  assert.equal(D.text(link), '작업');
});

test('messages sent by a routine show 루틴: <이름>; others show nothing', () => {
  const doc = D.makeDoc(); const api = D.fakeApi();
  P.PAGES.conversation({ doc, win: D.fakeWin(), chrome: D.fakeChrome(), api });
  const base = D.sampleAi();
  api.push({ ...base, messages: [
    { id: 'm1', role: 'user', text: '요약해 줘', status: 'complete', routine: { id: 'r1', name: '아침 <b>요약</b>' } },
    { id: 'm2', role: 'assistant', text: '네', status: 'complete', author: { provider: 'openai-codex', model: 'x' }, routine: { id: 'r1', name: '무시' } },
    { id: 'm3', role: 'user', text: '일반', status: 'complete' },
    { id: 'm4', role: 'user', text: '이름 없음', status: 'complete', routine: { id: 'r2' } },
  ] });
  const labels = D.byRole(doc.app, 'message-routine');
  assert.deepEqual(labels.map((el) => el.hidden), [false, true, true, false]);
  assert.equal(labels[0].textContent, '루틴: 아침 <b>요약</b>');
  assert.equal(labels[3].textContent, '루틴: 이름 없음');
  assert.ok(!D.tags(doc.app).includes('B'));
});

routineTest('agent core: a routine that continues a conversation says that every run is a new conversation', (mountRoutine) => {
  const items = [routine({ id: 'r1', conversation: 'new' }), routine({ id: 'r2', name: '이어 쓰기', conversation: { conversation_id: 'c2' }, tool_mode: 'read' })];
  // Without an agent core nothing is said: the routine writes to its conversation as before.
  const old = mountRoutine(withRoutines(items));
  assert.doesNotMatch(visibleText(row(old.root, 'r2')), /실행할 때마다 새 대화/);
  // With one: the line is on the routine that names a conversation, and only there.
  const ai = withRoutines(items);
  ai.agent_settings = { default_permission_mode: 'guard' };
  const { root, api } = mountRoutine(ai);
  assert.doesNotMatch(visibleText(row(root)), /실행할 때마다 새 대화/);
  assert.match(visibleText(row(root, 'r2')), /실행할 때마다 새 대화를 만듭니다/);
  // The core leaving that state takes the line away again.
  api.push(withRoutines(items), 2);
  assert.doesNotMatch(visibleText(row(root, 'r2')), /실행할 때마다 새 대화/);

});

// ---- attention ---------------------------------------------------------------------------

function harness({ activeUrl = 'https://example.com/', focused = true } = {}) {
  const log = { created: [], cleared: [], commands: [], tabsCreated: [], tabUpdates: [], windows: [] };
  const listeners = {};
  const store = {};
  const t = {
    log, activeUrl, focused, time: 1000000, openTabs: [],
    chrome: {
      runtime: { getURL: (p) => `chrome-extension://naru/${p}`, onMessage: { addListener: (fn) => { listeners.message = fn; } } },
      action: { setBadgeText: async () => {}, setBadgeBackgroundColor: async () => {} },
      notifications: { create: async (id, o) => { log.created.push([id, o]); }, clear: async (id) => { log.cleared.push(id); }, onClicked: { addListener: (fn) => { listeners.click = fn; } } },
      alarms: { create: async () => {}, onAlarm: { addListener: (fn) => { listeners.alarm = fn; } } },
      windows: { getLastFocused: async () => ({ id: 3, focused: t.focused, tabs: [{ active: true, url: t.activeUrl }] }), update: async (id, o) => { log.windows.push([id, o]); } },
      tabs: { query: async (q) => t.openTabs.filter((x) => x.url === q.url), update: async (id, o) => { log.tabUpdates.push([id, o]); }, create: async (o) => { log.tabsCreated.push(o); return { id: 99, windowId: 5 }; } },
      storage: { session: { get: async (k) => ({ [k]: store[k] }), set: async (o) => { Object.assign(store, JSON.parse(JSON.stringify(o))); } } },
    },
  };
  const api = async () => ({ status: 200, json: null });
  api.command = async (cmd) => { log.commands.push(cmd); return { ok: true, error: '', revision: 1 }; };
  api.subscribe = () => () => {};
  t.make = () => { const a = createAttention({ chrome: t.chrome, api, now: () => t.time, log: () => {} }); a.install(); return a; };
  return t;
}
const finished = (over = {}, items = []) => ({
  ok: true, revision: 1,
  ai: { workspace: { active_id: 'c9' }, tasks: { items: [], attention: { approval: false } }, agent: {}, routines: { items, last_finished: { routine_id: 'r1', name: '아침 요약', status: 'completed', finished_at_ms: 111, ...over } } },
});

test('a finished routine notifies once per finish time with the routine name', async () => {
  const t = harness(); const a = t.make();
  const done = await a.evaluate(finished());
  assert.equal(done.routine, true);
  assert.equal(t.log.created.length, 1);
  assert.equal(t.log.created[0][1].title, "나루: 루틴 '아침 요약'이 끝났습니다");
  await a.evaluate(finished());
  assert.equal(t.log.created.length, 1, 'same finish is not repeated');
  await t.make().evaluate(finished());
  assert.equal(t.log.created.length, 1, 'not repeated after a restart');
  await a.evaluate(finished({ finished_at_ms: 222 }));
  assert.equal(t.log.created.length, 2, 'the next finish of the same routine is new');
});

test('a failed routine gets the failure title; cancelled and skipped stay silent', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(finished({ status: 'failed', finished_at_ms: 1 }));
  assert.equal(t.log.created[0][1].title, "나루: 루틴 '아침 요약'이 실패했습니다");
  await a.evaluate(finished({ status: 'cancelled', finished_at_ms: 2 }));
  await a.evaluate(finished({ status: 'skipped', finished_at_ms: 3 }));
  assert.equal(t.log.created.length, 1);
});

test('a routine that ends while the user is looking is consumed silently', async () => {
  const t = harness({ activeUrl: 'chrome-extension://naru/conversation.html' }); const a = t.make();
  await a.evaluate(finished());
  t.activeUrl = 'https://example.com/';
  await a.evaluate(finished());
  assert.equal(t.log.created.length, 0);
  t.focused = false;
  await a.evaluate(finished({ finished_at_ms: 5 }));
  assert.equal(t.log.created.length, 1, 'an unfocused Naru window is not looking');
});

test('a routine run id never collides with a task run id in the shared store', async () => {
  const t = harness(); const a = t.make();
  const s = finished({ finished_at_ms: 111 });
  s.ai.tasks.last_finished = { run_id: 'routine:r1:111', status: 'completed', title: 't', finished_at_ms: 1 };
  await a.evaluate(s);
  assert.equal(t.log.created.length, 2);
});

test('state without ai.routines, or with a broken last_finished, is ignored', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate({ ok: true, ai: { workspace: {}, tasks: {} } });
  await a.evaluate(finished({ routine_id: 5 }));
  await a.evaluate(finished({ finished_at_ms: 'x' }));
  assert.equal(t.log.created.length, 0);
});

test('clicking a routine notice opens its conversation from the newest history entry', async () => {
  const t = harness(); const a = t.make();
  await a.evaluate(finished({}, [{ id: 'r1', conversation: 'new', history: [{ status: 'completed', conversation_id: 'c7' }] }]));
  const id = t.log.created[0][0];
  const result = await a.onClicked(id);
  assert.equal(result.conversationId, 'c7');
  assert.deepEqual(t.log.commands, [{ type: 'ai_select_conversation', id: 'c7' }]);
  assert.deepEqual(t.log.tabsCreated, [{ url: 'chrome-extension://naru/conversation.html' }]);
});

test('routines.html and routines.js exist and boot the routines page', () => {
  const fs = require('node:fs');
  const html = fs.readFileSync(path.join(ext, 'routines.html'), 'utf8');
  assert.match(html, /<script src="routines\.js" defer><\/script>/);
  assert.match(html, /<title>나루 루틴<\/title>/);
  assert.match(fs.readFileSync(path.join(ext, 'routines.js'), 'utf8'), /NaruPages\.boot\("routines"\)/);
});

test('a routine answering elsewhere keeps typing open but holds sending with a notice', () => {
  const ai = D.sampleAi({ routines: { items: [], timezone: '', error: '', last_finished: null,
    running: { routine_id: 'r1', name: '<b>아침</b>', started_at_ms: 1, conversation_id: 'c9' } } });
  const n = V.normalizeRoutines(ai.routines);
  assert.deepEqual(n.running, { routine_id: 'r1', name: '<b>아침</b>', conversation_id: 'c9' });
  assert.equal(V.normalizeRoutines({ running: { name: 'x' } }).running, null);
});
test('the routines page says once, under the list, how many run conversations are kept; the list rows and badges are the kit\'s', () => {
  const { root } = mount('routines', withRoutines([routine({ id: 'r1' })]));
  const note = D.one(root, 'routine-retention-note');
  assert.equal(note.textContent, '손대지 않은 실행 대화는 루틴마다 최근 30개만 남습니다.');
  const list = D.one(root, 'routines-list');
  const main = D.all(root, (node) => node.tagName === 'MAIN')[0];
  assert.ok(main.contains(list));
  assert.ok(main.contains(note));
  assert.ok(D.text(main).indexOf('아침 요약') < D.text(main).indexOf(note.textContent));
  assert.equal(visible(note), true);
  assert.doesNotMatch(visibleText(root), /만든 루틴이 아직 없습니다/);
  assert.ok(row(root).className.includes('routine-row'));
});

// ---- the notice of a routine of its own (docs/CEF_R11_TASKS.md 2) -------------------------------------------

routineTest('a routine has its own notice switch: on in a new form, sent with the command, shown when off', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([routine({ notifications: false }), routine({ id: 'r2', name: '저녁' })]));
  assert.match(visibleText(row(root)), /알림 끔/);
  assert.doesNotMatch(visibleText(row(root, 'r2')), /알림 끔/);
  await D.one(root, 'routine-new').click();
  assert.equal(D.one(root, 'routine-notifications').checked, true, 'a new routine notifies');
  assert.equal(D.one(root, 'routine-notifications').getAttribute('aria-label'), '실행이 끝나면 알림');
  await fill(root, { name: 'a', prompt: 'p', kind: 'interval', minutes: '30' });
  D.one(root, 'routine-notifications').checked = false;
  await submit(root);
  assert.equal(api.commands[0].type, 'ai_routine_create');
  assert.equal(api.commands[0].notifications, false);
  // editing shows what the routine has
  await edit(root);
  assert.equal(D.one(root, 'routine-notifications').checked, false);
  await edit(root, 'r2');
  assert.equal(D.one(root, 'routine-notifications').checked, true);
  D.one(root, 'routine-notifications').checked = false;
  await submit(root);
  assert.equal(api.commands[1].type, 'ai_routine_update');
  assert.equal(api.commands[1].id, 'r2');
  assert.equal(api.commands[1].notifications, false);
  // a core that does not say has it on
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a' }] }).items[0].notifications, true);
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a', notifications: false }] }).items[0].notifications, false);
  assert.equal(P.buildRoutineCommand({ name: 'a', prompt: 'p', kind: 'interval', minutes: '5' }, NOW).command.notifications, true);

});

// ---- weekdays, monthly and custom rules (docs/CEF_R10_ROUTINES.md 4) -------------------------------------------

routineTest('the form offers 평일, 매월 and 사용자 지정 with their own fields', async (mountRoutine) => {
  const { root } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  // 평일 is a daily schedule with Monday through Friday checked.
  assert.deepEqual(Object.fromEntries(D.one(root, 'routine-kind').children.map((o) => [o.value, o.textContent])), {
    daily: '매일', weekly: '매주', monthly: '매월', interval: '간격', custom: '사용자 지정', once: '한 번',
  });
  const shown = () => shownScheduleFields(root);
  assert.deepEqual(shown(), ['time', 'weekdays']);
  await fill(root, { kind: 'monthly' }); assert.deepEqual(shown(), ['time', 'day']);
  await fill(root, { kind: 'custom' }); assert.deepEqual(shown(), ['rule']);
  await fill(root, { kind: 'interval' }); assert.deepEqual(shown(), ['minutes']);
  assert.equal(D.one(root, 'routine-minutes').value, '30', 'half an hour is the interval a new routine starts with');

});

routineTest('create: 평일 is the daily schedule of Monday to Friday; 매월 and 사용자 지정 send their own shapes', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'a', prompt: 'p', kind: 'daily', time: '08:30', days: [1, 2, 3, 4, 5] });
  await submit(root);
  assert.deepEqual(api.commands[0].schedule, { kind: 'daily', time: '08:30', weekdays: [1, 2, 3, 4, 5] });
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'b', prompt: 'p', kind: 'monthly', day: '15', time: '09:00' });
  await submit(root);
  assert.deepEqual(api.commands[1].schedule, { kind: 'monthly', day: 15, time: '09:00' });
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'c', prompt: 'p', kind: 'custom', rule: '  FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0 \n' });
  await submit(root);
  assert.deepEqual(api.commands[2].schedule, { kind: 'custom', rule: 'FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0' });

});

routineTest('monthly routines can be created, displayed and edited using the last day of the month', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  await fill(root, { name: '월말 결산', prompt: 'p', kind: 'monthly', time: '18:30' });
  const select = D.one(root, 'routine-day');
  assert.equal(select.tagName, 'SELECT');
  assert.equal(select.value, '1');
  assert.deepEqual(select.children.map((o) => [o.value, o.textContent]), [
    ['-1', '마지막 날'],
    ...Array.from({ length: 31 }, (_, index) => [String(index + 1), `${index + 1}일`]),
  ]);
  select.value = '-1';
  await submit(root);
  const schedule = { kind: 'monthly', day: -1, time: '18:30' };
  assert.deepEqual(api.commands[0].schedule, schedule);

  api.push(withRoutines([routine({ name: '월말 결산', schedule })]));
  assert.match(visibleText(row(root)), /매월 마지막 날 오후 6:30/);
  await edit(root);
  assert.equal(D.one(root, 'routine-kind').value, 'monthly');
  assert.equal(select.value, '-1');
  D.one(root, 'routine-name').value = '월말 마감';
  await submit(root);
  assert.deepEqual(api.commands[1], { type: 'ai_routine_update', id: 'r1', name: '월말 마감' });

  await edit(root);
  select.value = '31';
  await submit(root);
  assert.deepEqual(api.commands[2].schedule, { ...schedule, day: 31 });

});

// ---- project of a routine ---------------------------------------------------------------

const withProjects = (items, projects) => {
  const ai = withRoutines(items);
  ai.workspace.projects = projects;
  return ai;
};
const PROJECTS = [{ id: 'p1', name: '연구' }, { id: 'p2', name: '여행' }, { id: 'p3', name: '묵은 것', archived: true }];

test('normalizeRoutines keeps the project of a routine and what the core says it is; broken shapes become none', () => {
  const r = V.normalizeRoutines({ items: [
    { id: 'a', project_id: 'p1', project: { id: 'p1', name: '연구', state: 'archived' } },
    { id: 'b', project: { id: 'p9', state: 'weird' } },
    { id: 'c', project_id: 5, project: 'x' },
  ] });
  assert.deepEqual(r.items.map((i) => [i.project_id, i.project]), [
    ['p1', { id: 'p1', name: '연구', state: 'archived' }],
    ['', { id: 'p9', name: '', state: 'missing' }],
    ['', null],
  ]);
});

routineTest('create: no project is sent unless one is chosen; the picker offers the projects that are not put away', async (mountRoutine) => {
  const { root, api } = mountRoutine(withProjects([], PROJECTS));
  await D.one(root, 'routine-new').click();
  const select = D.one(root, 'routine-project');
  assert.deepEqual(select.children.map((o) => [o.value, o.textContent]), [['', '프로젝트 없음'], ['p1', '연구'], ['p2', '여행']]);
  assert.equal(select.value, '');
  await fill(root, { name: 'a', prompt: 'p', kind: 'interval', minutes: '60' });
  await submit(root);
  assert.equal('project_id' in api.commands[0], false);
  await D.one(root, 'routine-new').click();
  await fill(root, { name: 'b', prompt: 'p', kind: 'interval', minutes: '60' });
  D.one(root, 'routine-project').value = 'p2';
  await submit(root);
  assert.equal(api.commands[1].type, 'ai_routine_create');
  assert.equal(api.commands[1].project_id, 'p2');

});

routineTest('edit: the second project replaces the first, none clears it, and leaving it alone sends nothing about it', async (mountRoutine) => {
  const filed = routine({ project_id: 'p1', project: { id: 'p1', name: '연구', state: 'active' } });
  const { root, api } = mountRoutine(withProjects([filed], PROJECTS));
  assert.match(visibleText(row(root)), /프로젝트: 연구/);
  await edit(root);
  assert.equal(D.one(root, 'routine-project').value, 'p1');
  D.one(root, 'routine-name').value = '새 이름';
  await submit(root);
  assert.equal('project_id' in api.commands[0], false, 'unchanged: omitted, not cleared');
  await edit(root);
  D.one(root, 'routine-project').value = 'p2';
  await submit(root);
  assert.deepEqual([api.commands[1].type, api.commands[1].id, api.commands[1].project_id], ['ai_routine_update', 'r1', 'p2']);
  api.push(withProjects([routine({ project_id: 'p2', project: { id: 'p2', name: '여행', state: 'active' } })], PROJECTS), 2);
  await edit(root);
  D.one(root, 'routine-project').value = '';
  await submit(root);
  assert.equal(api.commands[2].project_id, null, 'cleared explicitly');
  assert.equal('project_id' in api.commands[2], true);

});

routineTest('a project that was put away or deleted is shown as that, stays selectable as it is, and does not block saving', async (mountRoutine) => {
  const away = routine({ id: 'r1', project_id: 'p3', project: { id: 'p3', name: '묵은 것', state: 'archived' } });
  const gone = routine({ id: 'r2', project_id: 'p9', project: { id: 'p9', name: '', state: 'missing' } });
  const { root, api } = mountRoutine(withProjects([away, gone], PROJECTS));
  assert.match(visibleText(row(root)), /프로젝트: 묵은 것 \(보관됨\)/);
  assert.match(visibleText(row(root, 'r2')), /프로젝트: 삭제된 프로젝트/);
  await edit(root);
  assert.deepEqual(D.one(root, 'routine-project').children.map((o) => o.textContent), ['프로젝트 없음', '연구', '여행', '묵은 것 (보관됨)']);
  assert.equal(D.one(root, 'routine-project').value, 'p3');
  D.one(root, 'routine-name').value = '보관된 프로젝트의 루틴';
  await submit(root);
  assert.equal('project_id' in api.commands[0], false);
  await edit(root, 'r2');
  assert.deepEqual(D.one(root, 'routine-project').children.map((o) => o.textContent), ['프로젝트 없음', '연구', '여행', '삭제된 프로젝트']);
  assert.equal(D.one(root, 'routine-project').value, 'p9');
  D.one(root, 'routine-name').value = '삭제된 프로젝트의 루틴';
  await submit(root);
  assert.equal('project_id' in api.commands[1], false);
  // a routine without a project says nothing about one
  const plain = mountRoutine(withProjects([routine()], PROJECTS));
  assert.doesNotMatch(visibleText(row(plain.root)), /프로젝트:/);

});

test('validation: the day of the month and the rule text', () => {
  const base = { name: 'a', prompt: 'p', conversationMode: 'new', toolMode: 'off', time: '09:00' };
  const error = (values) => P.buildRoutineCommand({ ...base, ...values }, NOW).error;
  assert.match(error({ kind: 'monthly', day: '-2' }), /마지막 날/);
  assert.match(error({ kind: 'monthly', day: '0' }), /1일부터 31일/);
  assert.match(error({ kind: 'monthly', day: '32' }), /1일부터 31일/);
  assert.match(error({ kind: 'monthly', day: '1.5' }), /1일부터 31일/);
  assert.match(error({ kind: 'monthly', day: '15', time: '25:00' }), /HH:MM/);
  assert.equal(P.buildRoutineCommand({ ...base, kind: 'monthly', day: '31' }, NOW).command.schedule.day, 31);
  assert.match(error({ kind: 'custom', rule: '   ' }), /반복 규칙을 입력/);
  assert.match(error({ kind: 'custom', rule: 'F'.repeat(501) }), /500자/);
  assert.equal(P.buildRoutineCommand({ ...base, kind: 'custom', rule: 'F'.repeat(500) }, NOW).ok, true, 'the host judges the text');
});

routineTest('the list and the form show monthly, weekday and custom schedules of the core', async (mountRoutine) => {
  const rule = 'DTSTART:20261112T090000\nRRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0';
  const { root } = mountRoutine(withRoutines([
    routine({ id: 'r1', name: '월말', schedule: { kind: 'monthly', day: 28, time: '18:00' }, rule: 'RRULE:FREQ=MONTHLY;BYMONTHDAY=28;BYHOUR=18;BYMINUTE=0' }),
    routine({ id: 'r2', name: '격주', schedule: { kind: 'custom', rule } }),
    routine({ id: 'r3', name: '출근', schedule: { kind: 'daily', time: '08:00', weekdays: [1, 2, 3, 4, 5] } }),
  ]));
  assert.match(visibleText(row(root)), /매월 28일 오후 6:00/);
  assert.ok(visibleText(row(root, 'r2')).includes('사용자 지정: FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0'));
  assert.match(visibleText(row(root, 'r3')), /평일 오전 8:00/);
  await edit(root);
  assert.equal(D.one(root, 'routine-kind').value, 'monthly');
  assert.equal(D.one(root, 'routine-day').value, '28');
  assert.equal(D.one(root, 'routine-time').value, '18:00');
  await edit(root, 'r2');
  assert.equal(D.one(root, 'routine-kind').value, 'custom');
  assert.equal(D.one(root, 'routine-rule').value, rule);
  assert.deepEqual(shownScheduleFields(root), ['rule']);
  await edit(root, 'r3');
  assert.equal(D.one(root, 'routine-kind').value, 'daily');
  assert.deepEqual(shownScheduleFields(root), ['time', 'weekdays']);
  assert.deepEqual(Array.from({ length: 7 }, (_, i) => D.one(root, `routine-weekday-${i + 1}`).checked),
    [true, true, true, true, true, false, false]);
  // shapes the page does not know stay "unknown", and the item carries the rule text of the core
  assert.equal(V.normalizeSchedule({ kind: 'monthly', day: -2, time: '09:00' }), null);
  assert.equal(V.normalizeSchedule({ kind: 'monthly', day: 0, time: '09:00' }), null);
  assert.equal(V.normalizeSchedule({ kind: 'custom', rule: '  ' }), null);
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a', rule: 'RRULE:FREQ=DAILY' }] }).items[0].rule, 'RRULE:FREQ=DAILY');
  assert.equal(V.describeSchedule({ kind: 'custom', rule: 'FREQ=DAILY;COUNT=3' }, NOW), '사용자 지정: FREQ=DAILY;COUNT=3');

});

const flush = () => new Promise((resolve) => setImmediate(resolve));

// ---- the permission mode of a routine and a run that waits (docs/CEF_R10_ROUTINES.md 5) -------------------------

routineTest('the form has one choice for what a run may do; guard says that a run waits when it has to ask', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([]));
  await D.one(root, 'routine-new').click();
  const select = D.one(root, 'routine-tool-mode');
  assert.deepEqual(select.children.map((o) => [o.value, o.textContent]), [
    ['off', '도구 사용 끔'], ['read', '읽기 전용 (읽는 도구만)'], ['guard', '가드 (필요하면 멈추고 묻기)'], ['full-access', '전체 접근'],
  ]);
  assert.equal(select.getAttribute('aria-label'), '접근 권한');
  await fill(root, { name: 'a', prompt: 'p', kind: 'interval', minutes: '30' });
  select.value = 'guard';
  await select.fire('change');
  await submit(root);
  assert.equal(api.commands[0].tool_mode, 'read');
  assert.equal(api.commands[0].permission_mode, 'guard');
  const base = { name: 'a', prompt: 'p', kind: 'interval', minutes: '5' };
  assert.deepEqual(['off', 'read', 'guard', 'full-access', 'write'].map((toolMode) => { const c = P.buildRoutineCommand({ ...base, toolMode }, NOW).command; return [c.tool_mode, c.permission_mode]; }),
    [['off', 'read-only'], ['read', 'read-only'], ['read', 'guard'], ['read', 'full-access'], ['off', 'read-only']]);

});

routineTest('full access is asked about before it is saved, once for a routine that did not have it', async (mountRoutine) => {
  const { root, api } = mountRoutine(withRoutines([routine({ id: 'r1' }), routine({ id: 'r2', name: '전체', tool_mode: 'read', permission_mode: 'full-access' })]));
  await edit(root);
  const select = D.one(root, 'routine-tool-mode');
  assert.equal(select.value, 'off');
  select.value = 'full-access';
  await select.fire('change');
  await submit(root);
  await flush();
  assert.deepEqual(api.commands, [], 'nothing is sent before the answer');
  assert.match(D.text(dialog(root)), /전체 접근을 켤까요\?/);
  await dialogButton(root, '취소').click();
  assert.equal(dialog(root), undefined);
  assert.deepEqual(api.commands, []);
  await submit(root);
  await dialogButton(root, '켜기').click();
  await flush();
  assert.equal(api.commands.length, 1);
  assert.equal(api.commands[0].permission_mode, 'full-access');
  // a routine that already has it is saved without the question
  await edit(root, 'r2');
  assert.equal(D.one(root, 'routine-tool-mode').value, 'full-access');
  D.one(root, 'routine-name').value = '전체 접근 유지';
  await submit(root);
  await flush();
  assert.equal(api.commands.length, 2);
  assert.deepEqual(api.commands[1], { type: 'ai_routine_update', id: 'r2', name: '전체 접근 유지' });
  assert.equal(dialog(root), undefined);

});

routineTest('a run that waits for the user is said on the row and in the history, with the way to its conversation', async (mountRoutine) => {
  const waiting = routine({ id: 'r1', tool_mode: 'read', permission_mode: 'guard', last: { status: 'waiting', at_ms: NOW - 1000, conversation_id: 'c7' },
    history: [{ status: 'waiting', at_ms: NOW - 1000, conversation_id: 'c7' }, { status: 'completed', at_ms: NOW - 9000, conversation_id: 'c6' }] });
  const other = routine({ id: 'r2', name: '보통' });
  const { root, api } = mountRoutine(withRoutines([routine(), other]));
  const first = row(root);
  const second = row(root, 'r2');
  const firstRun = D.one(first, 'routine-run');
  const secondRun = D.one(second, 'routine-run');
  await edit(root);
  const history = D.one(root, 'routine-history');
  assert.match(visibleText(history), /실행 기록이 없습니다/);
  api.push(withRoutines([routine(), other], { running: { routine_id: 'r1', conversation_id: 'c7' } }), 2);
  assert.equal(row(root), first);
  assert.match(visibleText(first), /진행 중/);
  assert.doesNotMatch(visibleText(second), /진행 중/);
  assert.equal(firstRun.disabled, true);
  assert.equal(secondRun.disabled, true);
  await firstRun.click();
  assert.deepEqual(api.commands, []);
  api.push(withRoutines([waiting, other]), 3);
  assert.equal(row(root), first);
  assert.equal(firstRun.disabled, false);
  assert.doesNotMatch(visibleText(first), /진행 중/);
  assert.ok(visibleText(first).split('\n').includes('확인 필요'));
  assert.match(visibleText(first), /마지막 결과: 확인 필요/);
  assert.doesNotMatch(visibleText(second), /확인 필요/);
  assert.match(D.text(history.children[0]), /^확인 필요.*\nc7\n/);
  assert.match(D.text(history.children[1]), /^완료.*\nc6\n/);
  await D.one(history.children[0], 'routine-history-open').click();
  await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'c7' }]);
  // Even with a newer success, an earlier run still awaiting the user is shown.
  api.push(withRoutines([{ ...waiting, last: { status: 'completed', at_ms: NOW } }, other]), 4);
  assert.match(visibleText(first), /마지막 결과: 완료/);
  assert.ok(visibleText(first).split('\n').includes('확인 필요'));
  api.push(withRoutines([routine(), other]), 5);
  assert.doesNotMatch(visibleText(first), /확인 필요/);
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a', permission_mode: 'weird' }] }).items[0].permission_mode, 'read-only');

});

// ---- the time zone of the routines (docs/CEF_R10_ROUTINES.md 4) ------------------------------------------------

const zonesReply = { ok: true, revision: 1, zones: [{ key: 'UTC', name: '(UTC+00:00) 협정 세계시' }, { key: 'Korea Standard Time', name: '(UTC+09:00) 대한민국 표준시' }],
  system: { key: 'system', name: '(UTC+09:00) 대한민국 표준시' }, selected: null };

async function mountZones(mountRoutine, reply = zonesReply, extra = {}) {
  const ai = withRoutines([routine()], extra);
  ai.agent_settings = { default_permission_mode: 'guard' };
  const view = mountRoutine(ai, (cmd) => cmd.type === 'ai_routine_timezones' ? reply : { ok: true, revision: 1 });
  return view;
}

routineTest('the routines page says the time zone and lets the user choose another', async (mountRoutine) => {
  const { root, api } = await mountZones(mountRoutine);
  assert.equal(D.one(root, 'routines-timezone').textContent, '(UTC+09:00) 서울');
  assert.equal(D.one(root, 'routines-timezone-select').hidden, true);
  await D.one(root, 'routines-timezone-change').click();
  await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_routine_timezones' }]);
  const select = D.one(root, 'routines-timezone-select');
  assert.equal(select.hidden, false);
  assert.deepEqual(select.children.map((o) => [o.value, o.textContent]), [
    ['', 'Windows의 시간대를 따름 ((UTC+09:00) 대한민국 표준시)'], ['UTC', '(UTC+00:00) 협정 세계시'], ['Korea Standard Time', '(UTC+09:00) 대한민국 표준시'],
  ]);
  assert.equal(select.value, '', 'nothing chosen: Windows is followed');
  select.value = 'UTC';
  await select.fire('change');
  await flush();
  assert.deepEqual(api.commands[1], { type: 'ai_permission_settings_set', routine_timezone: 'UTC' });
  assert.equal(D.one(root, 'routines-timezone-select').hidden, true, 'closed after the choice');
  // back to the zone of Windows
  await D.one(root, 'routines-timezone-change').click();
  await flush();
  const again = D.one(root, 'routines-timezone-select');
  again.value = '';
  await again.fire('change');
  await flush();
  assert.deepEqual(api.commands.at(-1), { type: 'ai_permission_settings_set', routine_timezone: null });

});

routineTest('a chosen zone is marked, a zone Windows does not know any more is said, and a list that fails says why', async (mountRoutine) => {
  const chosen = await mountZones(mountRoutine, { ...zonesReply, selected: 'UTC' },
    { timezone: '(UTC+00:00) 협정 세계시', timezone_key: 'UTC', timezone_follows_system: false });
  assert.equal(D.one(chosen.root, 'routines-timezone').textContent, '(UTC+00:00) 협정 세계시 (직접 고름)');
  await D.one(chosen.root, 'routines-timezone-change').click();
  await flush();
  assert.equal(D.one(chosen.root, 'routines-timezone-select').value, 'UTC');
  await D.one(chosen.root, 'routines-timezone-cancel').click();
  assert.equal(D.one(chosen.root, 'routines-timezone-select').hidden, true);
  assert.equal(D.one(chosen.root, 'routines-timezone-change').disabled, false);
  assert.equal(chosen.doc.activeElement, D.one(chosen.root, 'routines-timezone-change'));
  assert.deepEqual(chosen.api.commands, [{ type: 'ai_routine_timezones' }]);
  const missing = await mountZones(mountRoutine, zonesReply, { timezone_missing: 'Mars Standard Time' });
  assert.equal(visible(D.one(missing.root, 'routines-timezone-missing')), true);
  assert.match(D.one(missing.root, 'routines-timezone-missing').textContent, /Mars Standard Time/);
  await D.one(missing.root, 'routines-timezone-change').click();
  const missingChoice = D.one(missing.root, 'routines-timezone-select');
  assert.equal(missingChoice.value, 'Mars Standard Time');
  missingChoice.value = '';
  await missingChoice.fire('change');
  assert.deepEqual(missing.api.commands.at(-1), { type: 'ai_permission_settings_set', routine_timezone: null });
  const failed = await mountZones(mountRoutine, { ok: false, error: '목록을 읽지 못했습니다.', revision: 1 });
  await D.one(failed.root, 'routines-timezone-change').click();
  await flush();
  assert.deepEqual(alerts(failed.root).map(D.text), ['목록을 읽지 못했습니다.']);
  assert.equal(D.one(failed.root, 'routines-timezone-select').hidden, true);
  // without the new agent runtime the zone is said and nothing is offered
  const old = mountRoutine(withRoutines([routine()]));
  await edit(old.root);
  assert.equal(visible(D.one(old.root, 'routines-timezone-change')), false);
  assert.equal(visible(D.one(old.root, 'routines-timezone')), true);
  const n = V.normalizeRoutines({ items: [], timezone: 'x' });
  assert.deepEqual([n.timezone_key, n.timezone_follows_system, n.timezone_missing], ['', true, '']);

});

// ---- the home conversation of a routine (docs/CEF_R10_ROUTINES.md 6) -----------------------------------------

routineTest('a routine with a home conversation has the way to it on its row', async (mountRoutine) => {
  const view = mountRoutine(withRoutines([routine({ id: 'r1', home_conversation_id: 'h1' }), routine({ id: 'r2', name: '집 없음' })]));
  const { root, api } = view;
  assert.equal(D.byRole(root, 'routine-home-open').length, 1);
  assert.equal(D.one(root, 'routine-home-open').textContent, '대화 열기');
  await D.one(root, 'routine-home-open').click();
  await flush();
  assert.deepEqual(api.commands, [{ type: 'ai_select_conversation', id: 'h1' }]);
  assertOpenedConversation(view);
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a' }] }).items[0].home_conversation_id, '');

});

routineTest('a routine an agent made in a conversation says so on its row', (mountRoutine) => {
  const first = routine({ home_conversation_id: 'c1' });
  const other = routine({ id: 'r2', name: '직접' });
  const { root, api, doc } = mountRoutine(withRoutines([first, other]));
  const el = row(root);
  const open = D.one(el, 'routine-edit');
  open.focus();
  assert.doesNotMatch(visibleText(el), /대화에서 만듦|알림 끔/);
  api.push(withRoutines([{ ...first, origin: 'conversation', notifications: false }, other]), 2);
  assert.equal(row(root), el);
  assert.equal(D.one(el, 'routine-edit'), open);
  assert.equal(doc.activeElement, open);
  assert.match(visibleText(el), /대화에서 만듦\n알림 끔/);
  assert.doesNotMatch(visibleText(row(root, 'r2')), /대화에서 만듦|알림 끔/);
  api.push(withRoutines([first, other]), 3);
  assert.doesNotMatch(visibleText(el), /대화에서 만듦|알림 끔/);
  assert.equal(V.normalizeRoutines({ items: [{ id: 'a', origin: 'weird' }] }).items[0].origin, 'page');

});
