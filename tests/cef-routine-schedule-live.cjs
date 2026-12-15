'use strict';

// Account-free check, in the real application, of the schedules of routines (docs/CEF_R10_ROUTINES.md 4, R10-2): the
// debug bundle on a throw-away profile, fixture provider `echo`.
//   1. a routine on a day of every month and one with a rule in iCalendar text are made; the state shows their kind,
//      their rule text and a next run that fits; rules the core does not take are refused with a reason;
//   2. the routines page describes them, and its form changes the day of the monthly one;
//   3. the file is version 2 and stores every schedule as text;
//   4. a file of the earlier version is moved to the new one when the app starts: the original is kept beside it as
//      `routines.json.c9` and the routines are the same as before.
// Only DOM reads, clicks and values sent to the page and commands over CDP; never real input, never a window brought
// to the front. Report: cef-host/r10-evidence/.
//
//   node tests/cef-routine-schedule-live.cjs [--keep]
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const H = require('./helpers/cef-cdp.cjs');
const A = require('./cef-page-actions-live.cjs');

const { CheckFailure, check, until } = H;
const ENV_NAMES = ['NARU_TEST_AGENT_FIXTURE', 'NARU_AGENT_RT', 'NARU_TEST_RT_FIXTURE', 'NARU_TEST_RT_RETRY_MS',
  'NARU_TEST_RT_FIXTURE_ORIGIN', 'NARU_TEST_RT_FIXTURE_DIR', 'NARU_TEST_REPL_TIMEOUT_MS', 'NARU_TEST_CLOCK_OFFSET_MS',
  'NARU_TEST_PICK_FOLDER', 'NARU_TEST_CHAT_FIXTURE', 'NARU_AGENT_LEGACY', 'NARU_TEST_WEBFETCH_LOOPBACK'];
const EVIDENCE = 'r10-evidence';
const CUSTOM = 'FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH;BYHOUR=9;BYMINUTE=0';

const q = selector => JSON.stringify(selector);

function removeOwn(root, folder, pattern) {
  if (!fs.existsSync(folder)) return true;
  const real = fs.realpathSync(folder);
  if (path.dirname(real).toLowerCase() !== fs.realpathSync(root).toLowerCase() || !pattern.test(path.basename(real))
      || fs.lstatSync(folder).isSymbolicLink()) return false;
  fs.rmSync(real, { recursive: true, force: true });
  return !fs.existsSync(real);
}

// One run of the app on the profile: `work` gets the page and what it needs; the app is closed after it.
async function withApp(project, profile, evidence, work) {
  const port = await A.reservePort();
  const exe = fs.realpathSync(path.join(project, 'target', 'cef', 'bundle', 'naru-cef', 'naru-cef.exe'));
  const temp = path.join(project, '.tools', 'temp');
  fs.mkdirSync(temp, { recursive: true });
  const env = { ...process.env, TEMP: temp, TMP: temp };
  for (const name of ENV_NAMES) delete env[name];
  env.NARU_TEST_RT_FIXTURE = 'echo';
  env.NARU_TEST_CHAT_FIXTURE = 'echo';
  const child = H.spawnApp(exe, ['--profile=' + profile, '--naru-debug-port=' + port, '--url=chrome://newtab/'], { cwd: path.dirname(exe), stdio: 'ignore', env });
  const record = { exited: false, exitCode: null };
  child.on('exit', code => { record.exited = true; record.exitCode = code; });
  let page;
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
    const ai = async () => (await A.stateOf(page)).ai;
    await until('Provider and model', async () => { const s = await ai(); return s.workspace && s.workspace.ready && s.provider && s.model && s.routines ? s : null; }, 30_000, 300);
    await work({
      page, ai,
      command: message => A.commandOf(page, message),
      texts: selector => page.evaluate('[...document.querySelectorAll(' + q(selector) + ')].filter(e => e.getClientRects().length > 0).map(e => e.innerText.trim())'),
      shot: name => H.screenshot(page).then(png => fs.writeFileSync(path.join(evidence, name + '.png'), png)),
    });
    const errors = await page.evaluate('(window.__errors || []).slice()');
    check(errors.length === 0, 'The page raised errors: ' + JSON.stringify(errors));
  } catch (error) {
    try { if (page) fs.writeFileSync(path.join(evidence, 'routine-schedule-failure.png'), await H.screenshot(page)); } catch { /* no picture */ }
    throw error;
  } finally {
    page?.close();
    if (!record.exited) await H.browserClose(port).catch(() => {});
    try { await until('Browser exit', () => record.exited, 50_000); } catch { child.kill(); }
  }
  check(record.exitCode === 0, 'The app did not exit normally');
}

async function run(project, keep) {
  const root = path.join(project, '.tools', 'smoke');
  fs.mkdirSync(root, { recursive: true });
  const profile = fs.mkdtempSync(path.join(root, 'routine-schedule-live-'));
  const evidence = path.join(project, 'cef-host', EVIDENCE);
  fs.mkdirSync(evidence, { recursive: true });
  const report = { test: 'cef-routine-schedule-live', startedAt: new Date().toISOString(), status: 'failed', checks: {}, notes: [] };
  const file = path.join(profile, 'naru', 'ai', 'routines.json');
  const kept = file + '.c9';
  let stage = 'start';
  let before;
  try {
    await withApp(project, profile, evidence, async ({ page, ai, command, texts, shot }) => {
      const item = async name => (await ai()).routines.items.find(found => found.name === name);

      // ---- 1. a day of every month, a rule in text, and what is refused ----
      stage = 'create';
      let reply = await command({ type: 'ai_routine_create', name: '월 정산', prompt: 'x', schedule: { kind: 'monthly', day: 15, time: '09:00' }, conversation: 'new', tool_mode: 'off' });
      check(reply.ok, 'Monthly: ' + JSON.stringify(reply));
      const monthly = await item('월 정산');
      check(monthly && monthly.schedule.kind === 'monthly' && monthly.schedule.day === 15 && monthly.schedule.time === '09:00', 'The monthly routine: ' + JSON.stringify(monthly));
      check(/RRULE:FREQ=MONTHLY;BYMONTHDAY=15;BYHOUR=9;BYMINUTE=0$/.test(String(monthly.rule).trim()), 'Rule of the monthly routine: ' + JSON.stringify(monthly.rule));
      const next = new Date(monthly.next_run_at_ms);
      check(next.getDate() === 15 && next.getHours() === 9 && next.getMinutes() === 0 && monthly.next_run_at_ms > Date.now() && monthly.next_run_at_ms < Date.now() + 32 * 86_400_000,
        'Next run of the monthly routine: ' + next.toString());

      reply = await command({ type: 'ai_routine_create', name: '격주 회의', prompt: 'x', schedule: { kind: 'custom', rule: CUSTOM }, conversation: 'new', tool_mode: 'off' });
      check(reply.ok, 'Custom: ' + JSON.stringify(reply));
      const custom = await item('격주 회의');
      check(custom && custom.schedule.kind === 'custom' && custom.schedule.rule.endsWith('RRULE:' + CUSTOM) && /^DTSTART:\d{8}T\d{6}\n/.test(custom.schedule.rule),
        'The custom routine: ' + JSON.stringify(custom && custom.schedule));
      check(custom.rule === custom.schedule.rule, 'The rule text of the item: ' + JSON.stringify(custom.rule));
      const meeting = new Date(custom.next_run_at_ms);
      check([1, 4].includes(meeting.getDay()) && meeting.getHours() === 9 && meeting.getMinutes() === 0 && custom.next_run_at_ms > Date.now() && custom.next_run_at_ms < Date.now() + 15 * 86_400_000,
        'Next run of the custom routine: ' + meeting.toString());
      // The kinds that were there before carry their rule text too.
      reply = await command({ type: 'ai_routine_create', name: '아침', prompt: 'x', schedule: { kind: 'daily', time: '07:30', weekdays: [1, 2, 3, 4, 5] }, conversation: 'new', tool_mode: 'off' });
      check(reply.ok, 'Daily: ' + JSON.stringify(reply));
      const daily = await item('아침');
      check(daily.schedule.kind === 'daily' && /RRULE:FREQ=DAILY;BYDAY=MO,TU,WE,TH,FR;BYHOUR=7;BYMINUTE=30$/.test(String(daily.rule).trim()), 'Rule of the daily routine: ' + JSON.stringify(daily.rule));

      const refused = {};
      for (const rule of ['FREQ=YEARLY', 'FREQ=DAILY;BYSETPOS=1', 'FREQ=DAILY;COUNT=2;UNTIL=20991231T000000', 'FREQ=WEEKLY;BYDAY=1MO', 'DTSTART;TZID=Asia/Seoul:20261119T090000\nRRULE:FREQ=DAILY', 'nonsense']) {
        reply = await command({ type: 'ai_routine_create', name: '거절', prompt: 'x', schedule: { kind: 'custom', rule }, conversation: 'new', tool_mode: 'off' });
        refused[rule] = reply.error;
        check(!reply.ok && typeof reply.error === 'string' && reply.error.length > 4, 'A rule the core does not take was accepted: ' + rule + ' -> ' + JSON.stringify(reply));
      }
      report.refused = refused;
      reply = await command({ type: 'ai_routine_create', name: '거절', prompt: 'x', schedule: { kind: 'monthly', day: 32, time: '09:00' }, conversation: 'new', tool_mode: 'off' });
      check(!reply.ok, 'Day 32 was accepted');
      check((await ai()).routines.items.length === 3, 'A refused routine was stored');
      report.checks.created = true;

      // ---- 2. the page ----
      stage = 'page';
      await page.evaluate('location.href = ' + JSON.stringify(A.CONVERSATION.replace('conversation.html', 'routines.html')) + '; null');
      await until('Routine rows', async () => (await texts('[data-role="routine-schedule"]')).length === 3, 20_000, 300);
      const lines = await texts('[data-role="routine-schedule"]');
      report.lines = lines;
      check(lines.includes('매월 15일 오전 9:00') && lines.includes('사용자 지정: ' + CUSTOM) && lines.includes('평일 오전 7:30'), 'Schedules on the page: ' + JSON.stringify(lines));
      await shot('routine-schedules');
      // The form of the monthly routine, and another day through it.
      const opened = await page.evaluate('(() => { const row = document.querySelector(\'[data-routine-id="' + monthly.id + '"]\'); const b = row && row.querySelector(\'[data-role="routine-edit"]\'); if (!b) return false; b.click(); return true; })()');
      check(opened, 'No edit button of the monthly routine');
      await until('Form of the monthly routine', async () => page.evaluate('(() => { const f = document.querySelector(\'[data-role="routine-form"]\'); return !!f && !f.hidden && document.querySelector(\'[data-role="routine-kind"]\').value === "monthly" && document.querySelector(\'[data-role="routine-day"]\').value === "15"; })()'), 10_000, 200);
      check(await page.evaluate('!document.querySelector(\'[data-role="routine-field-day"]\').hidden && document.querySelector(\'[data-role="routine-field-rule"]\').hidden'), 'Fields of the monthly kind');
      await shot('routine-form-monthly');
      await page.evaluate('(() => { const e = document.querySelector(\'[data-role="routine-day"]\'); e.value = "20"; e.dispatchEvent(new Event("input", { bubbles: true })); document.querySelector(\'[data-role="routine-save"]\').click(); })()');
      await until('Day changed', async () => { const found = await item('월 정산'); return found.schedule.day === 20 && new Date(found.next_run_at_ms).getDate() === 20; }, 10_000, 200);
      await until('The row follows', async () => (await texts('[data-role="routine-schedule"]')).includes('매월 20일 오전 9:00'), 10_000, 200);
      // The kinds of the form, as the user reads them.
      const kinds = await page.evaluate('(() => { document.querySelector(\'[data-role="routine-new"]\').click(); return [...document.querySelector(\'[data-role="routine-kind"]\').options].map(o => o.textContent).join("|"); })()');
      check(kinds === '매일|평일|매주|매월|간격|사용자 지정|한 번', 'Kinds of the form: ' + kinds);
      report.checks.page = true;

      // ---- the time zone of the routines (docs/CEF_R10_ROUTINES.md 4, R10-2b) ----
      stage = 'time zone';
      const zoneOf = async () => { const r = (await ai()).routines; return [r.timezone_follows_system, r.timezone_key, r.timezone]; };
      const system = await zoneOf();
      report.zone = system;
      check(system[0] === true && system[1] && system[2], 'The zone at first: ' + JSON.stringify(system));
      reply = await command({ type: 'ai_permission_settings_set', routine_timezone: 'Mars Standard Time' });
      check(!reply.ok && typeof reply.error === 'string' && reply.error.length > 4, 'A zone Windows does not know was accepted: ' + JSON.stringify(reply));
      const morning = await item('아침');
      check(new Date(morning.next_run_at_ms).getHours() === 7 && new Date(morning.next_run_at_ms).getMinutes() === 30, 'The daily routine in the zone of Windows: ' + new Date(morning.next_run_at_ms).toString());
      // The page: the way to another zone.
      const offered = await page.evaluate('(() => { const b = document.querySelector(\'[data-role="routines-timezone-change"]\'); if (!b || b.hidden) return false; b.click(); return true; })()');
      check(offered, 'No "시간대 바꾸기" on the routines page');
      await until('Zones listed', async () => page.evaluate('(() => { const s = document.querySelector(\'[data-role="routines-timezone-select"]\'); return !!s && !s.hidden && s.options.length > 50; })()'), 15_000, 200);
      const options = await page.evaluate('[...document.querySelector(\'[data-role="routines-timezone-select"]\').options].map(o => [o.value, o.textContent])');
      report.zones = options.length;
      check(options[0][0] === '' && options[0][1].startsWith('Windows의 시간대를 따름') && options.some(o => o[0] === 'UTC') && options.some(o => o[0] === 'Korea Standard Time'),
        'Zones on the page: ' + JSON.stringify(options.slice(0, 3)));
      await shot('routine-timezones');
      await page.evaluate('(() => { const s = document.querySelector(\'[data-role="routines-timezone-select"]\'); s.value = "UTC"; s.dispatchEvent(new Event("change", { bubbles: true })); })()');
      await until('UTC in the state', async () => { const z = await zoneOf(); return z[0] === false && z[1] === 'UTC'; }, 10_000, 200);
      // The same wall time, read in the new zone: the next run moved at once.
      await until('The daily routine moved', async () => { const d = new Date((await item('아침')).next_run_at_ms); return d.getUTCHours() === 7 && d.getUTCMinutes() === 30; }, 10_000, 200);
      await until('The page says the chosen zone', async () => (await texts('[data-role="routines-timezone"]')).join('').endsWith('(직접 고름)'), 10_000, 200);
      report.zoneChosen = (await texts('[data-role="routines-timezone"]')).join('');
      // Back to the zone of Windows.
      reply = await command({ type: 'ai_permission_settings_set', routine_timezone: null });
      check(reply.ok, 'Back to the zone of Windows: ' + JSON.stringify(reply));
      await until('The zone of Windows again', async () => { const z = await zoneOf(); return z[0] === true && z[1] === system[1]; }, 10_000, 200);
      await until('The daily routine back', async () => { const d = new Date((await item('아침')).next_run_at_ms); return d.getHours() === 7 && d.getMinutes() === 30; }, 10_000, 200);
      report.checks.timeZone = true;
      before = (await ai()).routines.items.map(found => ({ id: found.id, name: found.name, schedule: found.schedule, rule: found.rule, next: found.next_run_at_ms }));
    });

    // ---- 3. the file ----
    stage = 'file';
    const stored = JSON.parse(fs.readFileSync(file, 'utf8'));
    check(stored.version === 2 && Array.isArray(stored.routines) && stored.routines.length === 3 && stored.routines.every(r => typeof r.schedule === 'string' && r.schedule.includes('RRULE:')),
      'routines.json: ' + JSON.stringify(stored).slice(0, 500));
    check(!fs.existsSync(kept), 'A file of the earlier version appeared without a move');
    report.checks.file = true;

    // ---- 4. a file of the earlier version is moved when the app starts ----
    stage = 'move';
    const shapes = {
      '월 정산': null, // the earlier version has no monthly kind: left out of the old file
      '격주 회의': null,
      '아침': { kind: 'daily', time: '07:30', weekdays: [1, 2, 3, 4, 5] },
    };
    // The earlier version knows only its own fields: version, timezone and routines.
    const old = { version: 1, timezone: stored.timezone, routines: stored.routines.filter(r => shapes[r.name]).map(r => ({ ...r, schedule: shapes[r.name] })) };
    // An interval and a one-time routine in the old shapes as well.
    const anchor = old.routines[0];
    const far = '2099-01-02T03:04';
    old.routines.push({ ...anchor, id: anchor.id.slice(0, -4) + 'aaaa', name: '간격', schedule: { kind: 'interval', minutes: 90 } });
    old.routines.push({ ...anchor, id: anchor.id.slice(0, -4) + 'bbbb', name: '한 번', schedule: { kind: 'once', at: far }, next_run_at_ms: new Date(2099, 0, 2, 3, 4).getTime() });
    const oldBytes = JSON.stringify(old, null, 2);
    fs.writeFileSync(file, oldBytes);
    await withApp(project, profile, evidence, async ({ ai }) => {
      const items = (await ai()).routines.items;
      report.moved = items.map(found => [found.name, found.schedule, found.rule]);
      check(!(await ai()).routines.error, 'The store reports an error: ' + (await ai()).routines.error);
      check(items.length === 3, 'Routines after the move: ' + JSON.stringify(items.map(found => found.name)));
      const by = name => items.find(found => found.name === name);
      const same = before.find(found => found.name === '아침');
      check(by('아침') && by('아침').id === same.id && JSON.stringify(by('아침').schedule) === JSON.stringify(same.schedule) && by('아침').next_run_at_ms === same.next,
        'The daily routine after the move: ' + JSON.stringify(by('아침')));
      check(by('간격') && by('간격').schedule.kind === 'interval' && by('간격').schedule.minutes === 90 && /RRULE:FREQ=MINUTELY;INTERVAL=90$/.test(String(by('간격').rule).trim()),
        'The interval routine after the move: ' + JSON.stringify(by('간격')));
      check(by('한 번') && by('한 번').schedule.kind === 'once' && by('한 번').next_run_at_ms === new Date(2099, 0, 2, 3, 4).getTime() && /^DTSTART:20990102T030400\nRRULE:FREQ=DAILY;COUNT=1$/.test(String(by('한 번').rule).trim()),
        'The one-time routine after the move: ' + JSON.stringify(by('한 번')));
    });
    check(fs.existsSync(kept) && fs.readFileSync(kept, 'utf8') === oldBytes, 'The original of the earlier version was not kept as it was');
    const moved = JSON.parse(fs.readFileSync(file, 'utf8'));
    check(moved.version === 2 && moved.routines.length === 3 && moved.routines.every(r => typeof r.schedule === 'string'), 'The file after the move: ' + JSON.stringify(moved).slice(0, 400));
    report.checks.moved = true;
    report.status = 'passed';
  } catch (error) {
    report.failure = { stage, message: error instanceof CheckFailure ? error.message : 'Stage failed: ' + (error && error.stack || error) };
  } finally {
    if (report.status === 'passed' && !keep) {
      report.cleaned = removeOwn(root, profile, /^routine-schedule-live-[A-Za-z0-9]+$/);
      if (!report.cleaned) report.notes.push('The test profile could not be removed: ' + profile);
    } else report.notes.push('Profile kept: ' + profile);
  }
  return report;
}

(async () => {
  const project = path.resolve(__dirname, '..');
  const report = await run(project, process.argv.includes('--keep'));
  report.finishedAt = new Date().toISOString();
  const file = path.join(project, 'cef-host', EVIDENCE, 'routine-schedule-live-' + report.startedAt.replace(/[:.]/g, '-') + '.json');
  fs.writeFileSync(file, JSON.stringify(report, null, 2));
  console.log((report.status === 'passed' ? 'PASSED' : 'FAILED') + ' routine-schedule'
    + (report.failure ? ' [' + report.failure.stage + '] ' + report.failure.message : '') + ' -> ' + path.relative(project, file));
  process.exit(report.status === 'passed' ? 0 : 1);
})();
