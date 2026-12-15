'use strict';
// A finished answer's calendar-event-draft card can be saved as a local .ics file, only on a click.
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const D = require('./fake-dom.cjs');

const DP = require(path.join(__dirname, '..', '..', 'cef-host', 'extension', 'draft-preview.js'));

const NOW = new Date(Date.UTC(2026, 10, 21, 1, 2, 3));
const ev = (data) => DP.calendarEvent(data);
const ics = (data, now = NOW) => { const r = ev(data); assert.equal(r.ok, true, r.reason); return DP.toIcs(r.event, now); };
const lines = (text) => text.split('\r\n');
const card = (data, doc = D.makeDoc()) => DP.fromFence(doc, 'calendar-event-draft', JSON.stringify(data), true);

function saveWin() {
  const saved = { urls: [], revoked: [], timers: [], blobs: [] };
  return {
    saved,
    win: {
      Blob: class extends Blob { constructor(parts, opts) { super(parts, opts); saved.blobs.push(this); } },
      URL: { createObjectURL: (b) => { saved.urls.push(b); return 'blob:naru/1'; }, revokeObjectURL: (u) => saved.revoked.push(u) },
      setTimeout: (fn, ms) => { saved.timers.push([fn, ms]); },
    },
  };
}

test('the action exists only for a closed fence; confirmation previews and other drafts stay inert', () => {
  const data = { title: '점심', start: '2026-11-21' };
  assert.equal(D.byRole(card(data), 'calendar-download').length, 1);
  assert.equal(D.byRole(DP.create(D.makeDoc(), { type: 'calendar-event-draft', data, raw: '{}' }), 'calendar-download').length, 0);
  assert.equal(D.byRole(DP.create(D.makeDoc(), { type: 'calendar-event-draft', data, raw: '{}', closed: true, actions: true }), 'calendar-actions').length, 0);
  assert.equal(DP.fromFence(D.makeDoc(), 'calendar-event-draft', JSON.stringify(data), false), null);
  const mail = DP.fromFence(D.makeDoc(), 'gmail-draft', '{"to":"a"}', true);
  assert.equal(D.byRole(mail, 'calendar-actions').length, 0);
});

test('clicking saves one UTF-8 text/calendar blob through a temporary link and nothing happens before', async () => {
  const doc = D.makeDoc();
  const { win, saved } = saveWin();
  doc.defaultView = win;
  const root = card({ title: '팀 점심', start: '2026-11-21T12:00:00+09:00', end: '2026-11-21T13:00:00+09:00' }, doc);
  assert.equal(saved.urls.length, 0);
  const links = [];
  const append = doc.body.appendChild.bind(doc.body);
  doc.body.appendChild = (n) => { links.push(n); return append(n); };
  const btn = D.one(root, 'calendar-download');
  assert.equal(btn.textContent, '캘린더 파일(.ics) 저장');
  let clicked = 0;
  const create = doc.createElement;
  doc.createElement = (tag) => { const n = create(tag); if (tag === 'a') n.click = () => { clicked += 1; }; return n; };
  await btn.click();
  assert.equal(saved.urls.length, 1);
  assert.equal(saved.urls[0].type, 'text/calendar;charset=utf-8');
  assert.equal(links.length, 1);
  assert.equal(links[0].download, '팀 점심 2026-11-21.ics');
  assert.equal(links[0].href, 'blob:naru/1');
  assert.equal(clicked, 1);
  assert.equal(doc.body.children.length, 0);
  assert.equal(saved.timers[0][1], 30000);
  saved.timers[0][0]();
  assert.deepEqual(saved.revoked, ['blob:naru/1']);
  const body = await saved.urls[0].text();
  assert.ok(body.startsWith('BEGIN:VCALENDAR\r\n') && body.endsWith('END:VCALENDAR\r\n'));
  assert.match(D.one(root, 'calendar-download-status').textContent, /다운로드를 요청했습니다/);
});

test('a missing save API is reported, not thrown', async () => {
  const doc = D.makeDoc();
  doc.defaultView = {};
  const root = card({ title: 'a', start: '2026-11-21' }, doc);
  await D.one(root, 'calendar-download').click();
  assert.match(D.one(root, 'calendar-download-status').textContent, /저장할 수 없습니다/);
});

test('timed input with an offset or Z is written in UTC; no zone is refused with a reason', () => {
  const a = ics({ title: 't', start: '2026-11-21T09:30:15+09:00', end: '2026-11-21T10:30:00Z' });
  assert.ok(lines(a).includes('DTSTART:20261121T003015Z'));
  assert.ok(lines(a).includes('DTEND:20261121T103000Z'));
  assert.ok(lines(ics({ title: 't', start: '2026-11-21 23:00-0530' })).includes('DTSTART:20261122T043000Z'));
  assert.ok(!lines(ics({ title: 't', start: '2026-11-21T10:00Z' })).some((l) => l.startsWith('DTEND')));
  const floating = ev({ title: 't', start: '2026-11-21T10:00' });
  assert.equal(floating.ok, false);
  assert.match(floating.reason, /시간대/);
});

test('dates are strict real calendar dates, leap days included', () => {
  assert.equal(ev({ title: 't', start: '2028-02-29' }).ok, true);
  for (const start of ['2026-02-29', '1900-02-29', '2026-13-01', '2026-04-31', '2026-00-10', '2026-11-21T24:00:00Z',
    '2026-11-21T10:60Z', '2026-11-21T10:00:60Z', '2026-11-21T10:00+24:00', '2026/11/21', '11/21/2026', 'tomorrow', '0000-01-01', 20261121]) {
    assert.equal(ev({ title: 't', start }).ok, false, String(start));
  }
  assert.equal(ev({ title: 't', start: '2000-02-29' }).ok, true);
});

test('all-day events get an exclusive DTEND: one day by default, an end date counts as included', () => {
  const one = lines(ics({ title: 't', start: '2026-12-31' }));
  assert.ok(one.includes('DTSTART;VALUE=DATE:20261231') && one.includes('DTEND;VALUE=DATE:20270101'));
  const same = lines(ics({ title: 't', start: '2028-02-28', end: '2028-02-28' }));
  assert.ok(same.includes('DTEND;VALUE=DATE:20280229'));
  const span = lines(ics({ title: 't', start: '2028-02-28', end: '2028-02-29' }));
  assert.ok(span.includes('DTEND;VALUE=DATE:20280301'));
});

test('impossible intervals and mixed shapes are refused', () => {
  for (const data of [
    { title: 't', start: '2026-11-21', end: '2026-11-20' },
    { title: 't', start: '2026-11-21T10:00Z', end: '2026-11-21T09:00Z' },
    { title: 't', start: '2026-11-21T10:00Z', end: '2026-11-21T10:00Z' },
    { title: 't', start: '2026-11-21', end: '2026-11-21T10:00Z' },
    { title: 't', start: '2026-11-21T10:00Z', end: '2026-11-21' },
    { title: 't', start: '9999-12-31' },
    { title: 't', start: '2026-11-21T10:00Z', end: '2026-11-31T10:00Z' },
  ]) assert.equal(ev(data).ok, false, JSON.stringify(data));
});

test('a real title and start are required; the unavailable reason is shown and the draft still reads', () => {
  for (const data of [{ start: '2026-11-21' }, { title: '  ', start: '2026-11-21' }, { title: 't' }, { description: 'x' }]) {
    assert.equal(ev(data).ok, false);
  }
  const root = card({ title: '점심', start: '2026-11-21T12:00' });
  assert.equal(D.byRole(root, 'calendar-download').length, 0);
  assert.match(D.one(root, 'calendar-download-unavailable').textContent, /저장할 수 없습니다.*시간대/);
  assert.deepEqual(D.byRole(root, 'confirm-field').map((f) => f.children[1].textContent), ['점심', '2026-11-21T12:00']);
});

test('aliases already accepted by the preview are used', () => {
  const text = ics({ summary: '회의', begin: '2026-11-21T10:00Z', endTime: '2026-11-21T11:00Z', place: '서울', notes: '자료', guests: ['a', 'b'] });
  const l = lines(text);
  assert.ok(l.includes('SUMMARY:회의') && l.includes('LOCATION:서울'));
  assert.ok(l.includes('DTEND:20261121T110000Z'));
  assert.ok(l.includes('DESCRIPTION:자료\\n\\n참석자: a\\, b'));
});

test('text is escaped so a value cannot start a property; attendees stay plain text', () => {
  const text = ics({
    title: 'a;b,c\\d\r\nATTENDEE:mailto:x@example.test', start: '2026-11-21', location: 'L\nMETHOD:PUBLISH',
    description: 'x\rORGANIZER:mailto:o@example.test END:VEVENT\u0000\u0007', attendees: ['kim@example.test'],
  });
  const l = lines(text);
  assert.equal(l.filter((x) => /^(ATTENDEE|ORGANIZER|METHOD)/.test(x)).length, 0);
  assert.equal(l.filter((x) => x === 'END:VEVENT').length, 1);
  assert.ok(l.includes('SUMMARY:a\\;b\\,c\\\\d\\nATTENDEE:mailto:x@example.test'));
  assert.ok(l.includes('LOCATION:L\\nMETHOD:PUBLISH'));
  const unfolded = lines(text.replace(/\r\n /g, ''));
  assert.ok(unfolded.includes('DESCRIPTION:x\\nORGANIZER:mailto:o@example.test\\nEND:VEVENT\\n\\n참석자: kim@example.test'));
  assert.ok(!/[\u0000-\u0008\u000b\u000c\u000e-\u001f]/.test(text));
  assert.ok(!/\r(?!\n)/.test(text) && !/(^|[^\r])\n/.test(text));
});

test('lines are folded by UTF-8 octets without splitting a character and unfold to the original', () => {
  const title = '가'.repeat(100) + '😀'.repeat(30) + 'abc';
  const text = ics({ title, start: '2026-11-21' });
  const physical = lines(text);
  for (const line of physical) assert.ok(Buffer.byteLength(line, 'utf8') <= 75, line);
  assert.ok(physical.some((x) => x.startsWith(' ')));
  const unfolded = text.replace(/\r\n /g, '');
  assert.ok(unfolded.includes('SUMMARY:' + title));
  assert.ok(!unfolded.includes('�'));
});

test('UID is stable for the same event and differs for another; DTSTAMP is the given moment', () => {
  const data = { title: 't', start: '2026-11-21' };
  const a = ev(data).event.uid;
  assert.equal(a, ev({ ...data }).event.uid);
  assert.notEqual(a, ev({ title: 't2', start: '2026-11-21' }).event.uid);
  assert.match(a, /^naru-draft-[0-9a-f]{16}@naru\.local$/);
  const l = lines(ics(data));
  assert.ok(l.includes('UID:' + a) && l.includes('DTSTAMP:20261121T010203Z'));
  assert.equal(ics(data, new Date(Date.UTC(2027, 0, 1))).includes('UID:' + a), true);
});

test('the calendar has the fixed envelope and no scheduling properties', () => {
  const l = lines(ics({ title: 't', start: '2026-11-21', attendees: 'a@b.test' }));
  assert.deepEqual(l.slice(0, 5), ['BEGIN:VCALENDAR', 'VERSION:2.0', 'PRODID:-//Naru Browser//Calendar Draft//KO', 'CALSCALE:GREGORIAN', 'BEGIN:VEVENT']);
  assert.equal(l.slice(-3).join('|'), 'END:VEVENT|END:VCALENDAR|');
  assert.ok(!l.some((x) => /^(METHOD|ATTENDEE|ORGANIZER)/.test(x)));
});

test('the file name is readable and safe', () => {
  const name = (title) => ev({ title, start: '2026-11-21' }).event.fileName;
  assert.equal(name('점심: 팀/회의?'), '점심 팀 회의 2026-11-21.ics');
  assert.equal(name('CON'), '일정 2026-11-21.ics');
  assert.equal(name('...'), '일정 2026-11-21.ics');
  assert.ok(Array.from(name('가'.repeat(200))).length <= 60 + ' 2026-11-21.ics'.length);
});
